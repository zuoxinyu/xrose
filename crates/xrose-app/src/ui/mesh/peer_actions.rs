//! Peer-level SSH launch, Taildrop file picker, and TailRemote remote desktop controls.

use gpui_base::Disableable;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants};
use gpui_kit::component::input::InputState;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    Anchor, AppContext, ClipboardItem, Context, Entity, FontWeight, ParentElement,
    PathPromptOptions, SharedString, Styled, Window, div, px,
};
use xrose_core::mesh::MeshProvider;
use xrose_core::privacy::mask_magic_dns_name;
use xrose_core::service::mesh_trust::DeviceView;
use xrose_core::service::{MeshLaunchTarget, ToastLevel};
use xrose_core::settings::Language;
use xrose_core::system::terminal::{effective_port, validate_ssh_user};
use xrose_core::tailremote::{TailRemoteStatus, host_address, mask_url_for_display};

use crate::i18n::tr;
use crate::ui::AppView;
use crate::ui::dialogs::{dialog_footer, dialog_scroll_body, dialog_shell};
use crate::ui::mesh_trust::foreground;
use crate::ui::theme::{CONTROL_HEIGHT, DIALOG_WIDTH, Palette, SEMANTIC_ALPHA, palette};
use crate::ui::widgets::{FieldWidth, dialog_field_with_desc, divider, pill};

const TAILREMOTE_POPOVER_WIDTH: f32 = 340.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaildropPath {
    Controlled,
    Native,
}

#[derive(Clone, Copy)]
struct TaildropSelection {
    generation: u64,
    path: TaildropPath,
}

impl TaildropSelection {
    fn checked_path(self, current: Option<u64>) -> Option<TaildropPath> {
        (current == Some(self.generation)).then_some(self.path)
    }
}

fn file_target_changed(lang: Language) -> String {
    tr(
        lang,
        "组网或目标设备已变化，请重新选择设备和文件",
        "The network or device changed. Select the device and files again.",
    )
    .to_string()
}

// A pairing hint selects a request flow, never authorizes a transfer. The
// selected flow is fixed before the picker opens, including on failure.
fn taildrop_path(
    available: bool,
    devices: &[DeviceView],
    profile: &str,
    peer: &str,
) -> TaildropPath {
    if available
        && !peer.is_empty()
        && devices
            .iter()
            .any(|d| d.profile == profile && d.peer == peer && d.confirmed && !d.blocked)
    {
        TaildropPath::Controlled
    } else {
        TaildropPath::Native
    }
}

pub(crate) struct SshConnectDialogState {
    profile_id: String,
    peer_id: String,
    peer_name: String,
    target: Option<MeshLaunchTarget>,
    revealed: bool,
    user: Entity<InputState>,
    port: Entity<InputState>,
    remember: bool,
    error: Option<String>,
}

pub(crate) struct RemoteDesktopDialogState {
    profile_id: String,
    peer_id: String,
    peer_name: String,
    target: Option<MeshLaunchTarget>,
    revealed: bool,
    url: Option<Entity<InputState>>,
    error: Option<String>,
}

fn peer_label(name: &str) -> String {
    name.chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}')
        })
        .take(80)
        .collect()
}

impl AppView {
    fn preference_peer_name(&self, profile: &str, peer: &str) -> String {
        self.mesh_peer(profile, peer)
            .map(|(_, p)| peer_label(&p.name))
            .or_else(|| {
                self.snapshot
                    .mesh
                    .trust
                    .devices
                    .iter()
                    .find(|d| !peer.is_empty() && d.profile == profile && d.peer == peer)
                    .map(|d| peer_label(&d.name))
            })
            .unwrap_or_else(|| self.tr("已保存的设备", "Saved device").to_string())
    }

    fn review_external_target(
        &self,
        peer: &str,
        target: Option<&MeshLaunchTarget>,
        hidden: bool,
        desktop: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let p = palette(cx);
        let row = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2p5()
            .rounded_md()
            .bg(p.row_bg());
        if hidden {
            return row.child(
                Button::new("mesh-review-reveal")
                    .compact()
                    .label(self.tr(
                        "仅在此处显示设备和连接参数",
                        "Show device and parameters here",
                    ))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if desktop {
                            if let Some(state) = &mut this.remote_desktop_dialog {
                                state.revealed = true;
                            }
                        } else if let Some(state) = &mut this.ssh_dialog {
                            state.revealed = true;
                        }
                        cx.notify();
                    })),
            );
        }
        let row = row.child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.fg)
                .whitespace_normal()
                .child(peer.to_owned()),
        );
        let Some(target) = target else {
            return row;
        };
        row.child(
            div()
                .text_xs()
                .text_color(p.muted_fg)
                .whitespace_normal()
                .child(peer_label(target.network())),
        )
        .child(
            div()
                .text_sm()
                .text_color(p.fg)
                .whitespace_normal()
                .font_family(cx.theme().mono_font_family.clone())
                .child(target.destination().to_owned()),
        )
        .when_some(target.bridge(), |d, addr| {
            d.child(
                div()
                    .text_xs()
                    .text_color(p.muted_fg)
                    .whitespace_normal()
                    .child(format!(
                        "{} {addr}",
                        self.tr("经本机 HTTP 桥接至", "Via local HTTP bridge to")
                    )),
            )
        })
    }

    pub(crate) fn prompt_send_taildrop_files(
        &mut self,
        profile_id: String,
        peer_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !foreground(window) {
            return;
        }
        let Some((MeshProvider::Tailscale, peer)) = self
            .mesh_peer(&profile_id, &peer_id)
            .filter(|(_, p)| p.online && p.can_receive_files)
        else {
            self.service.toast(
                ToastLevel::Warning,
                self.tr(
                    "此设备当前无法接收 Taildrop 文件",
                    "This device cannot receive Taildrop files right now",
                )
                .to_string(),
            );
            return;
        };
        let Some(generation) = self.service.mesh_file_generation(&profile_id, &peer_id) else {
            self.service
                .toast(ToastLevel::Warning, file_target_changed(self.lang()));
            return;
        };
        let path = taildrop_path(
            xrose_core::mesh::inbox::controlled_available(),
            &self.snapshot.mesh.trust.devices,
            &profile_id,
            &peer_id,
        );
        let selection = TaildropSelection { generation, path };
        if path == TaildropPath::Controlled {
            self.pick_taildrop_files(profile_id, peer_id, selection, cx);
            return;
        }
        let label = peer_label(&peer.name);
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let Some(view) = view.upgrade() else { return dialog; };
            view.update(cx, |this, cx| {
                let p = palette(cx);
                let lang = this.lang();
                let profile = profile_id.clone();
                let peer = peer_id.clone();
                let display = if this.hide_ips {
                    mask_magic_dns_name(&label, &this.snapshot.mesh.magic_dns_suffixes())
                } else { label.clone() };
                let note = tr(
                    lang,
                    "确认选择文件后将直接发送。传输前不会请求对方在 Xrose 中批准。",
                    "Files are sent when you confirm the selection. Xrose will not ask the recipient for approval before transfer.",
                );
                let actions = div().flex().gap_2()
                    .child(Button::new("native-taildrop-cancel")
                        .label(tr(lang, "取消", "Cancel"))
                        .on_click(|_, window, cx| { window.close_dialog(cx); }))
                    .child(Button::new("native-taildrop-pick").primary()
                        .label(tr(lang, "选择文件…", "Choose files…"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !foreground(window) { return; }
                            window.close_dialog(cx);
                            this.pick_taildrop_files(profile.clone(), peer.clone(), selection, cx);
                        })));
                dialog_shell(dialog, tr(lang, "原生 Taildrop 发送", "Native Taildrop transfer"), DIALOG_WIDTH, &p)
                    .child(div().flex().flex_col().gap_2()
                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(display))
                        .child(div().text_sm().text_color(p.muted_fg).whitespace_normal().child(note)))
                    .footer(dialog_footer(&p, None, actions))
            })
        });
    }

    fn pick_taildrop_files(
        &mut self,
        profile_id: String,
        peer_id: String,
        selection: TaildropSelection,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let current = self.service.mesh_file_generation(&profile_id, &peer_id);
        let Some(path) = selection.checked_path(current) else {
            self.service
                .toast(ToastLevel::Warning, file_target_changed(lang));
            return;
        };
        let prompt_title = match path {
            TaildropPath::Controlled => self.tr("选择并请求发送", "Select and request transfer"),
            TaildropPath::Native => self.tr("选择并发送", "Select and send"),
        };
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(prompt_title),
        });
        let service = self.service.clone();
        let picker_error = self.tr(
            "无法打开文件选择器，请重试",
            "Could not open the file picker. Please retry.",
        );
        cx.spawn(async move |_, _| match prompt.await {
            Ok(Ok(Some(paths))) if !paths.is_empty() => {
                let current = service.mesh_file_generation(&profile_id, &peer_id);
                match selection.checked_path(current) {
                    Some(TaildropPath::Controlled) => {
                        service.mesh_send_taildrop(&profile_id, &peer_id, paths)
                    }
                    Some(TaildropPath::Native) => {
                        service.mesh_send_native_taildrop(&profile_id, &peer_id, paths)
                    }
                    None => service.toast(ToastLevel::Warning, file_target_changed(lang)),
                }
            }
            Ok(Ok(_)) => {}
            _ => service.toast(ToastLevel::Error, picker_error.to_string()),
        })
        .detach();
    }

    pub(crate) fn trigger_peer_ssh(
        &mut self,
        profile_id: String,
        peer_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_ssh_connect_dialog(profile_id, peer_id, true, window, cx);
    }

    pub(crate) fn open_ssh_connect_dialog(
        &mut self,
        profile_id: String,
        peer_id: String,
        connect_immediately: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = if connect_immediately {
            match self.service.mesh_ssh_target(&profile_id, &peer_id) {
                Ok(target) => Some(target),
                Err(err) => {
                    self.service.toast(ToastLevel::Error, err.to_string());
                    return;
                }
            }
        } else {
            None
        };
        let peer_name = target
            .as_ref()
            .map(|t| peer_label(t.peer_name()))
            .unwrap_or_else(|| self.preference_peer_name(&profile_id, &peer_id));
        let prefs = self.service.mesh_peer_prefill(&profile_id, &peer_id);
        let user_placeholder = self.tr("留空使用 SSH 默认用户", "Blank uses SSH defaults");
        let user_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(user_placeholder);
            if !prefs.ssh_user.is_empty() {
                input.set_value(prefs.ssh_user.clone(), window, cx);
            }
            input
        });
        let port_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("22");
            input.set_value(effective_port(prefs.ssh_port).to_string(), window, cx);
            input
        });

        self.ssh_dialog = Some(SshConnectDialogState {
            profile_id,
            peer_id,
            peer_name,
            target,
            revealed: false,
            user: user_input,
            port: port_input,
            remember: false,
            error: None,
        });

        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(view) = view.upgrade() else {
                return dialog;
            };
            view.update(cx, |this, cx| {
                let p = palette(cx);
                let lang = this.lang();
                let Some(state) = this.ssh_dialog.as_ref() else {
                    return dialog;
                };
                let connect_immediately = state.target.is_some();
                let title = if connect_immediately {
                    tr(lang, "打开 SSH 终端？", "Open an SSH terminal?")
                } else {
                    tr(lang, "SSH 连接设置", "SSH connection settings")
                };
                let hidden = this.hide_ips && !state.revealed;
                let tailscale_ssh = state.target.as_ref().is_some_and(|t| t.tailscale_ssh());
                let review = this.review_external_target(&state.peer_name, state.target.as_ref(), hidden, false, cx);
                let hint = if !connect_immediately {
                    tr(
                        lang,
                        "仅预填启动参数。清空用户名并恢复端口 22 可清除偏好。",
                        "Prefill only. Clear the user and restore port 22 to remove this preference.",
                    )
                } else if tailscale_ssh {
                    tr(
                        lang,
                        "检测到 Tailscale SSH，登录仍受网络和 SSH 策略限制。如终端提示验证，请按提示在浏览器中完成。",
                        "Tailscale SSH detected. Network and SSH policies still apply. If prompted, complete verification in your browser.",
                    )
                } else {
                    tr(
                        lang,
                        "请在系统终端中核对主机密钥并登录。如终端提示验证，请按提示在浏览器中完成。",
                        "Check the host key and sign in through the terminal. If prompted, complete verification in your browser.",
                    )
                };
                let remember = state.remember;
                let user_entity = state.user.clone();
                let port_entity = state.port.clone();
                let error = state.error.clone();

                let body = div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .pb_1()
                    .child(review)
                    .child(div().text_xs().text_color(p.muted_fg).whitespace_normal().child(hint))
                    .when(!hidden, |d| {
                        d.child(dialog_field_with_desc(
                            &p,
                            tr(lang, "SSH 用户名（可选）", "SSH username (optional)"),
                            tr(lang, "留空使用 SSH 客户端的默认用户。", "Leave blank to use the SSH client default."),
                            &user_entity,
                            FieldWidth::Full,
                        ))
                        .child(dialog_field_with_desc(
                            &p,
                            tr(lang, "端口", "Port"),
                            tr(lang, "默认 SSH 端口为 22。", "Default SSH port is 22."),
                            &port_entity,
                            FieldWidth::Compact,
                        ))
                    })
                    .when(!hidden && connect_immediately, |d| {
                        let toggle_view = cx.entity().downgrade();
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap_0p5()
                                        .flex_1()
                                        .child(
                                            div().text_sm().text_color(p.fg).child(tr(
                                                lang,
                                                "记住此设备设置",
                                                "Remember for this peer",
                                            )),
                                        )
                                        .child(
                                            div().text_xs().text_color(p.muted_fg).child(tr(
                                                lang,
                                                "仅预填用户名和端口，每次打开前仍需确认。",
                                                "Prefill the user and port. Confirm each launch.",
                                            )),
                                        ),
                                )
                                .child(Switch::new("ssh-remember-toggle").checked(remember).on_click(
                                    move |checked, _, cx| {
                                        let _ = toggle_view.update(cx, |this, cx| {
                                            if let Some(s) = &mut this.ssh_dialog {
                                                s.remember = *checked;
                                                cx.notify();
                                            }
                                        });
                                    },
                                )),
                        )
                    });

                let close_view = cx.entity().downgrade();
                let cancel_view = cx.entity().downgrade();
                let submit_view = cx.entity().downgrade();

                dialog_shell(dialog, title, DIALOG_WIDTH, &p)
                    .on_close(move |_, _, cx| {
                        let _ = close_view.update(cx, |this, _| {
                            this.ssh_dialog = None;
                        });
                    })
                    .child(dialog_scroll_body("mesh-ssh-review", window.viewport_size().height * 0.6, body))
                    .footer(dialog_footer(
                        &p,
                        error,
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("ssh-dialog-cancel")
                                    .label(tr(lang, "取消", "Cancel"))
                                    .on_click(move |_, window, cx| {
                                        let _ = cancel_view.update(cx, |this, cx| {
                                            this.ssh_dialog = None;
                                            window.close_dialog(cx);
                                        });
                                    }),
                            )
                            .child(
                                Button::new("ssh-dialog-submit")
                                    .primary()
                                    .disabled(hidden || (connect_immediately && this.snapshot.busy.contains(&xrose_core::OpKind::MeshSsh)))
                                    .label(if connect_immediately {
                                        tr(lang, "打开终端", "Open terminal")
                                    } else {
                                        tr(lang, "保存", "Save")
                                    })
                                    .on_click(move |_, window, cx| {
                                        let _ = submit_view.update(cx, |this, cx| {
                                            this.submit_ssh_dialog(window, cx);
                                        });
                                    }),
                            ),
                    ))
            })
        });
        cx.notify();
    }

    fn submit_ssh_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !foreground(window) {
            return;
        }
        let port_err = self
            .tr(
                "SSH 端口必须是 1 到 65535 之间的整数",
                "SSH port must be 1..65535",
            )
            .to_string();
        let Some(state) = self.ssh_dialog.as_mut() else {
            return;
        };
        let raw_user = state.user.read(cx).value().to_string();
        let validated_user = match validate_ssh_user(&raw_user) {
            Ok(user) => user.unwrap_or_default(),
            Err(err) => {
                state.error = Some(err.to_string());
                cx.notify();
                return;
            }
        };
        let port_raw = state.port.read(cx).value().trim().to_owned();
        let port = if port_raw.is_empty() {
            22
        } else {
            match port_raw.parse::<u16>().ok().filter(|&p| p > 0) {
                Some(p) => p,
                None => {
                    state.error = Some(port_err);
                    cx.notify();
                    return;
                }
            }
        };

        if self.hide_ips && !state.revealed {
            return;
        }
        if let Some(target) = state.target.take() {
            self.service
                .mesh_connect_ssh(target, validated_user, port, state.remember);
        } else if let Err(err) = self.service.save_mesh_ssh_prefs(
            &state.profile_id,
            &state.peer_id,
            &validated_user,
            port,
        ) {
            state.error = Some(err.to_string());
            cx.notify();
            return;
        }
        self.ssh_dialog = None;
        self.refresh_snapshot();
        window.close_dialog(cx);
        cx.notify();
    }

    pub(crate) fn trigger_peer_desktop(
        &mut self,
        profile_id: String,
        peer_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = match self.service.mesh_desktop_target(&profile_id, &peer_id) {
            Ok(target) => target,
            Err(err) => {
                self.service.toast(ToastLevel::Error, err.to_string());
                return;
            }
        };
        self.remote_desktop_dialog = Some(RemoteDesktopDialogState {
            profile_id,
            peer_id,
            peer_name: peer_label(target.peer_name()),
            target: Some(target),
            revealed: false,
            url: None,
            error: None,
        });
        self.show_desktop_dialog(window, cx);
    }

    pub(crate) fn open_remote_desktop_dialog(
        &mut self,
        profile_id: String,
        peer_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = self
            .service
            .mesh_peer_prefill(&profile_id, &peer_id)
            .tailremote_url;
        let peer_name = self.preference_peer_name(&profile_id, &peer_id);
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("https://");
            if !saved.is_empty() {
                input.set_value(saved, window, cx);
            }
            input
        });
        self.remote_desktop_dialog = Some(RemoteDesktopDialogState {
            profile_id,
            peer_id,
            peer_name,
            target: None,
            revealed: false,
            url: Some(input),
            error: None,
        });
        self.show_desktop_dialog(window, cx);
    }

    fn show_desktop_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(view) = view.upgrade() else {
                return dialog;
            };
            view.update(cx, |this, cx| {
                let p = palette(cx);
                let lang = this.lang();
                let Some(state) = this.remote_desktop_dialog.as_ref() else {
                    return dialog;
                };
                let hidden = this.hide_ips && !state.revealed;
                let launch = state.target.is_some();
                let title = if launch {
                    tr(lang, "打开远程桌面？", "Open remote desktop?")
                } else {
                    tr(lang, "远程桌面地址设置", "Remote desktop settings")
                };
                let mut body = div().flex().flex_col().gap_3().pb_1()
                    .child(this.review_external_target(&state.peer_name, state.target.as_ref(), hidden, true, cx));
                if let Some(target) = &state.target {
                    let note = tr(
                        lang,
                        "请核对站点和端口。登录由 TailRemote 验证，配对不授予桌面控制权限。",
                        "Check the site and port. TailRemote verifies sign-in. Pairing does not grant desktop control.",
                    );
                    body = body.child(div().text_sm().text_color(p.muted_fg).whitespace_normal().child(note));
                    if target.bridge().is_some() {
                        let direct = tr(
                            lang,
                            "直连访问令牌请在对端 TailRemote 面板中查看，按原生页面提示输入。",
                            "For direct access, check the remote TailRemote panel and enter the token on its sign-in page if requested.",
                        );
                        body = body.child(div().text_xs().text_color(p.muted_fg).whitespace_normal().child(direct));
                    }
                } else if !hidden && let Some(input) = &state.url {
                    let hint = tr(
                        lang,
                        "仅填写该设备的 HTTP 或 HTTPS 站点和端口，留空恢复默认。旧版含登录信息的地址已停用，请重新设置。",
                        "Enter only this device’s HTTP or HTTPS site and port. Leave blank to reset. Replace any old links that contained sign-in details.",
                    );
                    body = body.child(dialog_field_with_desc(&p,tr(lang, "自定义站点（可选）", "Custom site (optional)"), hint, input, FieldWidth::Full));
                }
                let actions = div().flex().items_center().gap_2()
                    .when(!launch && !hidden, |d| {
                        d.child(Button::new("remote-desktop-reset").ghost()
                            .label(tr(lang, "恢复默认", "Reset default"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(input) = this.remote_desktop_dialog.as_ref().and_then(|s| s.url.as_ref()) {
                                    input.update(cx, |i, cx| i.set_value("", window, cx));
                                }
                            })))
                    })
                    .child(Button::new("remote-desktop-cancel")
                        .label(tr(lang, "取消", "Cancel"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.remote_desktop_dialog = None;
                            window.close_dialog(cx);
                        })))
                    .child(Button::new("remote-desktop-save").primary()
                        .disabled(hidden || (launch && this.snapshot.busy.contains(&xrose_core::OpKind::MeshDesktop)))
                        .label(if launch { tr(lang, "打开浏览器", "Open browser") } else { tr(lang, "保存", "Save") })
                        .on_click(cx.listener(|this, _, window, cx| this.submit_remote_desktop_dialog(window, cx))));
                let close_view = cx.entity().downgrade();
                dialog_shell(dialog, title, DIALOG_WIDTH, &p)
                    .on_close(move |_, _, cx| {
                        let _ = close_view.update(cx, |this, _| this.remote_desktop_dialog = None);
                    })
                    .child(dialog_scroll_body("mesh-desktop-review", window.viewport_size().height * 0.6, body))
                    .footer(dialog_footer(&p, state.error.clone(), actions))
            })
        });
        cx.notify();
    }

    fn submit_remote_desktop_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !foreground(window) {
            return;
        }
        let Some(state) = self.remote_desktop_dialog.as_mut() else {
            return;
        };
        if self.hide_ips && !state.revealed {
            return;
        }
        if let Some(target) = state.target.take() {
            self.service.mesh_open_remote_desktop(target);
        } else if let Some(input) = &state.url {
            let custom_url = input.read(cx).value().to_string();
            if let Err(err) =
                self.service
                    .save_mesh_desktop_prefs(&state.profile_id, &state.peer_id, &custom_url)
            {
                state.error = Some(err.to_string());
                cx.notify();
                return;
            }
        }
        self.remote_desktop_dialog = None;
        self.refresh_snapshot();
        window.close_dialog(cx);
        cx.notify();
    }

    pub(crate) fn mesh_tailremote_header_popover(&self, cx: &mut Context<Self>) -> Option<Popover> {
        let status = &self.snapshot.mesh.tailremote;
        if !status.host_supported && !status.installed {
            return None;
        }
        let p = palette(cx);
        let lang = self.lang();
        let busy = self.snapshot.busy.contains(&xrose_core::OpKind::TailRemote);
        let open = self.mesh_tailremote_popover_open;

        let status_color = if status.running {
            p.ok_text
        } else if status.installed {
            p.fg
        } else {
            p.muted_fg
        };

        let trigger = Button::new("mesh-tailremote-trigger")
            .compact()
            .h(px(CONTROL_HEIGHT))
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(if status.running {
                        p.accent
                    } else {
                        p.header_control_bg()
                    })
                    .foreground(if status.running {
                        p.primary
                    } else {
                        status_color
                    })
                    .hover(p.header_control_hover())
                    .active(p.neutral_active()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .when(busy, |d| d.child(Spinner::new().small().color(p.primary)))
                    .when(!busy, |d| {
                        d.child(Icon::new(IconName::Monitor).size(px(14.)))
                    })
                    .child(tr(lang, "远程桌面", "Remote Desktop"))
                    .child(Icon::new(IconName::ChevronDown).size(px(13.)).opacity(0.75)),
            );

        let status_clone = status.clone();
        let hide_ips = self.hide_ips;
        let mesh_ips: Vec<String> = self
            .snapshot
            .mesh
            .networks
            .iter()
            .filter(|n| n.phase == xrose_core::mesh::MeshPhase::Connected)
            .flat_map(|n| n.addresses.iter())
            .filter_map(|addr| addr.split('/').next())
            .filter(|ip| !ip.is_empty())
            .map(str::to_owned)
            .collect();
        let view = cx.entity().downgrade();

        Some(
            Popover::new("mesh-tailremote-popover")
                .anchor(Anchor::TopRight)
                .bg(p.panel)
                .text_color(p.fg)
                .border_color(p.border)
                .open(open)
                .trigger(trigger)
                .on_open_change(cx.listener(|this, next_open, _, cx| {
                    this.mesh_tailremote_popover_open = *next_open;
                    if *next_open {
                        this.service.refresh_tailremote();
                    }
                    cx.notify();
                }))
                .content(move |_, _, cx| {
                    Self::tailremote_popover_content(
                        &status_clone,
                        busy,
                        lang,
                        hide_ips,
                        &mesh_ips,
                        view.clone(),
                        &palette(cx),
                    )
                }),
        )
    }

    fn tailremote_popover_content(
        status: &TailRemoteStatus,
        busy: bool,
        lang: Language,
        hide_ips: bool,
        mesh_ips: &[String],
        view: gpui_kit::WeakEntity<Self>,
        p: &Palette,
    ) -> gpui_kit::Div {
        let direct_only = status.running && status.url.is_none() && status.direct_enabled;
        let (badge_label, badge_fg, badge_bg) = if direct_only {
            (tr(lang, "直连模式", "LAN / VPN"), p.muted_fg, p.row_bg())
        } else if status.running {
            (
                tr(lang, "运行中", "Running"),
                p.ok_text,
                p.success.opacity(SEMANTIC_ALPHA),
            )
        } else if status.installed {
            (tr(lang, "已停止", "Stopped"), p.muted_fg, p.row_bg())
        } else {
            (tr(lang, "未安装", "Not installed"), p.muted_fg, p.row_bg())
        };
        let active_url = host_address(status, mesh_ips);

        let view_refresh = view.clone();
        let view_toggle = view.clone();
        let view_panel = view.clone();
        let view_install = view.clone();
        let view_copy = view;

        div()
            .w(px(TAILREMOTE_POPOVER_WIDTH))
            .flex()
            .flex_col()
            .gap_2p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.fg)
                                    .child("TailRemote"),
                            )
                            .when_some(status.version.as_deref(), |d, ver| {
                                d.child(div().text_xs().text_color(p.muted_fg).child(format!("v{ver}")))
                            }),
                    )
                    .child(pill(badge_label, badge_fg, badge_bg)),
            )
            .child(divider(p))
            .child(
                div()
                    .text_xs()
                    .text_color(p.muted_fg)
                    .whitespace_normal()
                    .child(if !status.installed {
                        tr(
                            lang,
                            "可选远程桌面主机组件，按需从 GitHub Release 下载并独立运行，供同组网设备通过浏览器访问本机桌面。",
                            "Optional remote desktop host component downloaded on demand from GitHub Release and viewed in a browser.",
                        )
                        .to_string()
                    } else if status.needs_permission {
                        tr(
                            lang,
                            "系统辅助功能或屏幕录制权限未授权，请打开 TailRemote 控制面板完成授权。",
                            "Screen recording or accessibility permission required; open TailRemote panel to grant access.",
                        )
                        .to_string()
                    } else if status.running && status.direct_enabled {
                        tr(
                            lang,
                            "复制的地址不含凭据。直连访问令牌请在 TailRemote 面板中查看。若面板未显示，请直接打开 TailRemote 应用。",
                            "Copied addresses contain no credentials. Check the TailRemote panel for the direct access token. If the panel does not appear, open the TailRemote app.",
                        ).to_string()
                    } else if status.running {
                        tr(
                            lang,
                            "访问由 TailRemote 验证。如需 LAN / VPN 直连，请在 TailRemote 面板中启用。",
                            "TailRemote verifies access. Enable LAN / VPN direct access in the TailRemote panel if needed.",
                        ).to_string()
                    } else {
                        tr(
                            lang,
                            "启动主机后，访问仍由 TailRemote 验证。请在原生应用中管理直连与授权。",
                            "TailRemote verifies access after startup. Manage direct access and permissions in the native app.",
                        ).to_string()
                    }),
            )
            .when_some(active_url, |d, origin| {
                let url_text = mask_url_for_display(&origin, hide_ips);
                let toast_msg = tr(lang, "已复制无凭据地址", "Address copied without credentials");
                let copy_label = tr(lang, "仅复制主机地址", "Copy host address only");
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .p_2()
                        .rounded_md()
                        .bg(p.row_bg())
                        .child(
                            div()
                                .text_xs()
                                .font_family(SharedString::from("monospace"))
                                .text_color(p.fg)
                                .truncate()
                                .flex_1()
                                .child(url_text),
                        )
                        .child(
                            Button::new("tailremote-copy-url")
                                .compact()
                                .small()
                                .ghost()
                                .icon(IconName::Copy)
                                .accessibility_label(copy_label.clone())
                                .tooltip(copy_label)
                                .on_click(move |_,_,cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(origin.clone()));
                                    let _ = view_copy.update(cx, |this, _| {
                                        this.service.toast(ToastLevel::Success, toast_msg.to_string());
                                    });
                                }),
                        ),
                )
            })
            .when_some(status.error.as_deref(), |d, err| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(p.danger_text)
                        .whitespace_normal()
                        .child(err.to_owned()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .when(!status.installed && status.download_supported, |d| {
                        d.child(
                            Button::new("tailremote-popover-install")
                                .compact()
                                .h(px(CONTROL_HEIGHT))
                                .primary()
                                .disabled(busy)
                                .label(tr(lang, "下载并安装", "Install"))
                                .on_click(move |_, _, cx| {
                                    let _ = view_install.update(cx, |this, cx| {
                                        this.service.install_tailremote();
                                        this.mesh_tailremote_popover_open = false;
                                        cx.notify();
                                    });
                                }),
                        )
                    })
                    .when(status.installed, |d| {
                        let running = status.running;
                        d.child(
                            Button::new("tailremote-popover-panel")
                                .compact()
                                .h(px(CONTROL_HEIGHT))
                                .disabled(busy)
                                .label(tr(lang, "打开面板", "Open panel"))
                                .on_click(move |_, _, cx| {
                                    let _ = view_panel.update(cx, |this, _| {
                                        this.service.open_tailremote_panel();
                                    });
                                }),
                        )
                        .child(
                            Button::new("tailremote-popover-toggle")
                                .compact()
                                .h(px(CONTROL_HEIGHT))
                                .when(!running, |b| b.primary())
                                .disabled(busy)
                                .label(if running {
                                    tr(lang, "停止主机", "Stop host")
                                } else {
                                    tr(lang, "启动主机", "Start host")
                                })
                                .on_click(move |_, _, cx| {
                                    let _ = view_toggle.update(cx, |this, _| {
                                        if running {
                                            this.service.stop_tailremote();
                                        } else {
                                            this.service.start_tailremote();
                                        }
                                    });
                                }),
                        )
                    })
                    .child(
                        Button::new("tailremote-popover-refresh")
                            .compact()
                            .h(px(CONTROL_HEIGHT))
                            .ghost()
                            .icon(IconName::RefreshCw)
                            .accessibility_label(tr(lang, "刷新状态", "Refresh status"))
                            .tooltip(tr(lang, "刷新状态", "Refresh status"))
                            .disabled(busy)
                            .on_click(move |_, _, cx| {
                                let _ = view_refresh.update(cx, |this, _| {
                                    this.service.refresh_tailremote();
                                });
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{TaildropPath, TaildropSelection, taildrop_path};
    use xrose_core::service::mesh_trust::DeviceView;
    use xrose_core::tailremote::{TailRemoteStatus, host_address, mask_url_for_display};

    #[test]
    fn both_file_pickers_reject_missing_or_replaced_sessions_without_fallback() {
        for path in [TaildropPath::Controlled, TaildropPath::Native] {
            let selection = TaildropSelection {
                generation: 1,
                path,
            };
            assert_eq!(selection.checked_path(Some(1)), Some(path));
            assert_eq!(selection.checked_path(Some(2)), None);
            assert_eq!(selection.checked_path(None), None);
        }
    }

    #[test]
    fn controlled_selection_requires_support_and_a_matching_confirmed_record() {
        let mut devices = [DeviceView {
            id: "record".into(),
            profile: "net".into(),
            peer: "peer".into(),
            locator: Vec::new(),
            name: "demo".into(),
            blocked: false,
            confirmed: true,
            deny_config: false,
            file_grant: false,
            file_limits: None,
            grants: Vec::new(),
        }];
        assert_eq!(
            taildrop_path(false, &devices, "net", "peer"),
            TaildropPath::Native
        );
        assert_eq!(
            taildrop_path(true, &devices, "net", "peer"),
            TaildropPath::Controlled
        );
        assert_eq!(
            taildrop_path(true, &devices, "other", "peer"),
            TaildropPath::Native
        );
        assert_eq!(
            taildrop_path(true, &devices, "net", "other"),
            TaildropPath::Native
        );
        devices[0].blocked = true;
        assert_eq!(
            taildrop_path(true, &devices, "net", "peer"),
            TaildropPath::Native
        );
        devices[0].blocked = false;
        devices[0].confirmed = false;
        assert_eq!(
            taildrop_path(true, &devices, "net", "peer"),
            TaildropPath::Native
        );
    }

    #[test]
    fn clipboard_uses_only_the_rebuilt_origin_and_matches_whole_addresses() {
        let mut status = TailRemoteStatus {
            running: true,
            direct_enabled: true,
            url: Some("https://demo.example/fixture-marker".into()),
            direct_url: Some("http://fixture-marker@demo.example".into()),
            direct_urls: vec![
                "http://192.0.2.10:7444".into(),
                "http://192.0.2.1:7444/".into(),
            ],
            ..Default::default()
        };
        let site = host_address(&status, &["192.0.2.1".into()]).unwrap();
        assert_eq!(site, "http://192.0.2.1:7444");
        assert_eq!(mask_url_for_display(&site, true), "http://•••:7444");
        status.direct_urls = vec!["http://demo.example:7444/?token=fixture-marker".into()];
        assert!(host_address(&status, &[]).is_none());
        assert_eq!(mask_url_for_display(&status.direct_urls[0], false), "•••");
        status.url = Some("https://demo.example:7443".into());
        status.running = false;
        assert!(host_address(&status, &[]).is_none());
    }
}
