//! Trust management is keyed by local device records, not discovery names or addresses.
use crate::ui::*;
use crate::ui::{
    menus::Command,
    mesh_sync::display_label,
    mesh_trust::{foreground, inbox_count, privacy_hint, remaining},
};
use gpui_kit::component::{WindowExt, button::ButtonVariant};
use xrose_core::{
    mesh::{MeshPeer, MeshPhase, peer_pref_key},
    service::mesh_trust::DeviceView,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::mesh) enum PairBadgeTone {
    Paired,
    Incomplete,
    Blocked,
}

impl PairBadgeTone {
    pub(in crate::ui::mesh) fn colors(self, p: &Palette) -> (Hsla, Hsla) {
        match self {
            Self::Paired => (p.primary, p.accent),
            Self::Incomplete => (p.warn_text, p.warning.opacity(theme::SEMANTIC_ALPHA)),
            Self::Blocked => (p.danger_text, p.danger.opacity(theme::SEMANTIC_ALPHA)),
        }
    }
}

fn classify_pair_record(record: &DeviceView) -> PairBadgeTone {
    if record.blocked {
        PairBadgeTone::Blocked
    } else if record.confirmed {
        PairBadgeTone::Paired
    } else {
        PairBadgeTone::Incomplete
    }
}

#[derive(Clone)]
enum PermissionChange {
    Reset,
    ClearAudit,
    RevokeFiles { device: String },
    SetDenied { device: String, denied: bool },
    Forget { device: String, block: bool },
    Revoke { device: String, grant: String },
}

impl AppView {
    fn network_connected(&self, profile: &str) -> bool {
        self.snapshot
            .mesh
            .networks
            .iter()
            .any(|n| n.profile_id == profile && n.phase == MeshPhase::Connected)
    }

    // A locator is only an advisory hint. The service verifies the actual peer on every connection.
    pub(super) fn mesh_pair_badge(
        &self,
        profile: &str,
        peer: &str,
    ) -> Option<(SharedString, PairBadgeTone)> {
        if peer.is_empty() {
            return None;
        }
        let record = self
            .snapshot
            .mesh
            .trust
            .devices
            .iter()
            .find(|d| d.profile == profile && d.peer == peer)?;
        let tone = classify_pair_record(record);
        let label = match tone {
            PairBadgeTone::Blocked => self.tr("已阻止", "Blocked"),
            PairBadgeTone::Paired => self.tr("有配对记录", "Pairing on file"),
            PairBadgeTone::Incomplete => self.tr("配对未完成", "Incomplete pairing"),
        };
        Some((label, tone))
    }

    pub(in crate::ui) fn can_start_mesh_trust(
        &self,
        profile: &str,
        peer: &str,
        pair: bool,
    ) -> bool {
        let trust = &self.snapshot.mesh.trust;
        if trust.error.is_some()
            || self.snapshot.busy.contains(&xrose_core::OpKind::Mesh)
            || !self.network_connected(profile)
            || !self.mesh_peer(profile, peer).is_some_and(|(_, p)| {
                p.online && p.xrose.as_ref().is_some_and(|h| h.trust_version > 0)
            })
        {
            return false;
        }
        if pair {
            !self.snapshot.busy.has_mesh_pair(profile)
        } else {
            !self.snapshot.busy.contains(&xrose_core::OpKind::MeshSync)
                && self.snapshot.mesh.sync.review.is_none()
                && trust.devices.iter().any(|d| {
                    d.profile == profile
                        && d.peer == peer
                        && !peer.is_empty()
                        && d.confirmed
                        && !d.blocked
                })
        }
    }

    pub(in crate::ui) fn start_mesh_trust(
        &mut self,
        profile: String,
        peer: String,
        pair: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !foreground(window) || !self.can_start_mesh_trust(&profile, &peer, pair) {
            return;
        }
        if pair {
            self.service.pair_mesh_device(&profile, &peer);
        } else {
            self.service.request_mesh_configuration(&profile, &peer);
        }
        self.sync(cx);
        self.open_mesh_queue(window, cx);
    }

    pub(super) fn mesh_trust_actions(
        &self,
        profile: &str,
        peer: &MeshPeer,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !peer.online || peer.xrose.as_ref()?.trust_version == 0 {
            return None;
        }
        let id = peer.id.clone();
        let profile = profile.to_owned();
        let p = palette(cx);
        let pairing = Command::PairMeshPeer(profile.clone(), id.clone());
        let request = Command::RequestMeshConfig(profile.clone(), id.clone());
        let busy = self.snapshot.busy.has_mesh_pair(&profile);
        Some(div().flex().gap_2().items_center().flex_wrap()
            .child(div().flex_1().min_w(px(0.)).text_xs().text_color(p.muted_fg).child(self.tr(
                "请先让对方在「设备权限」中允许配对。配对后可请求配置。",
                "Ask the peer to allow pairing in Device permissions. Pair before requesting configuration.")))
            .child(Button::new(SharedString::from(format!("mesh-start-pair-{profile}-{id}"))).compact()
                .label(self.tr("配对设备…", "Pair device…")).loading(busy)
                .disabled(!self.can_start_mesh_trust(&profile, &id, true))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.run_command(pairing.clone(), false, window, cx);
                })))
            .child(Button::new(SharedString::from(format!("mesh-request-{profile}-{id}"))).compact().primary()
                .label(self.tr("请求配置…", "Request configuration…"))
                .disabled(!self.can_start_mesh_trust(&profile, &id, false))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.run_command(request.clone(), false, window, cx);
                }))))
    }

    pub(super) fn mesh_trust_status(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let count = inbox_count(&self.snapshot);
        let busy = self.mesh_trust_working();
        let damaged = self.snapshot.mesh.trust.error.is_some();
        if count == 0 && !busy && !damaged {
            return None;
        }
        Some(div().flex().items_center().flex_wrap().gap_2()
            .when(damaged, |d| d.child(div().flex_1().min_w(px(0.)).text_sm().text_color(p.danger_text).child(self.tr(
                "设备信任不可用，授权已暂停。请恢复原始数据，或重置信任后重新配对。",
                "Access is suspended. Restore the original trust data or reset trust and pair again.")))
                .child(self.change_button("mesh-reset", self.tr("重置信任…", "Reset trust…"), PermissionChange::Reset, cx)))
            .when(busy, |d| d.child(self.mesh_waiting_hint(p)))
            .when(count > 0, |d| d.child(self.requests_button(count, cx))))
    }

    fn requests_button(&self, count: usize, cx: &mut Context<Self>) -> Button {
        Button::new("mesh-pending")
            .compact()
            .label(format!(
                "{} ({count})",
                self.tr("待确认请求", "Pending requests")
            ))
            .on_click(cx.listener(|this, _, window, cx| this.open_mesh_requests(window, cx)))
    }

    pub(in crate::ui) fn open_mesh_permissions(
        &mut self,
        profile: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync(cx);
        let view = cx.entity().downgrade();
        let revealed = cx.new(|_| false);
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(view) = view.upgrade() else {
                return dialog;
            };
            view.update(cx, |this, cx| {
                let p = palette(cx);
                let body = this.mesh_permissions_body(&profile, &revealed, &p, cx);
                dialogs::settings_dialog(
                    dialog,
                    this.tr("设备权限", "Device permissions"),
                    body,
                    &p,
                    window,
                )
                .footer(dialogs::dialog_footer(
                    &p,
                    None,
                    Button::new("mesh-permissions-close")
                        .label(this.tr("关闭", "Close"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ))
            })
        });
    }

    fn mesh_permissions_body(
        &self,
        profile: &str,
        revealed: &Entity<bool>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let hidden = self.hide_ips && !*revealed.read(cx);
        let trust = &self.snapshot.mesh.trust;
        let lang = self.lang();
        let count = inbox_count(&self.snapshot);
        let seconds = trust.windows.get(profile).copied().unwrap_or_default();
        let open = seconds > 0;
        let connected = self.network_connected(profile);
        let network = profile.to_owned();
        let mut body = div().flex().flex_col().gap_3().text_sm()
            .child(div().flex().flex_wrap().gap_2().items_center()
                .child(div().flex_1().min_w(px(0.)).font_weight(FontWeight::SEMIBOLD).child(self.mesh_network_label(profile,hidden)))
                .when(count > 0, |d| d.child(self.requests_button(count, cx)))
                .child(Button::new("mesh-open-pairing").compact()
                    .label(if open { tr(lang, "停止配对", "Stop pairing") } else { tr(lang, "允许配对", "Allow pairing") })
                    .disabled(!open && (!connected || trust.error.is_some() || hidden || self.snapshot.busy.contains(&xrose_core::OpKind::Mesh)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !foreground(window) {return;}
                        this.refresh_snapshot();
                        if open || (this.network_connected(&network) && !hidden && this.snapshot.mesh.trust.error.is_none()) {
                            this.service.set_mesh_pairing_window(&network, !open);
                        }
                        this.sync(cx);
                    }))))
            .when(open, |d| d.child(div().text_color(p.warn_text).child(format!("{} · {}",tr(lang, "正在允许配对，关闭此对话框后仍有效", "Pairing stays open after this dialog closes"), remaining(lang, seconds)))))
            .child(div().text_xs().text_color(p.muted_fg).child(if connected {tr(lang,
                "请在双方准备好时开启。两分钟内对端可能获知本网络公钥。请在对方设备上选择本机并发起配对。",
                "Allow pairing only when both sides are ready. Peers may learn this network’s public key for two minutes. Start pairing from the other device.") } else { tr(lang, "连接此网络后可配对。离线时仍可管理已保存的设备权限。", "Connect to pair. Saved permissions can be managed offline.") }));
        if trust.error.is_some() {
            return body.child(div().text_color(p.danger_text).child(tr(
                lang,
                "请返回组网页恢复设备信任。",
                "Restore device trust on the Mesh page.",
            )));
        }
        if hidden {
            return body.child(privacy_hint(lang, p, revealed, cx));
        }
        if self
            .snapshot
            .busy
            .contains(&xrose_core::OpKind::MeshPermissions)
        {
            body = body.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(Spinner::new().small().color(p.primary))
                    .child(tr(lang, "正在更新权限…", "Updating permissions…")),
            );
        }
        let devices = trust.devices.iter().filter(|d| d.profile == profile);
        if devices.clone().next().is_none() {
            body = body.child(empty_hint(
                p,
                tr(
                    lang,
                    "暂无设备记录。配对后可为对方发布配置。",
                    "No saved devices. Pair to publish configuration to a device.",
                ),
            ));
        }
        for (index, device) in devices.enumerate() {
            body = body.child(self.mesh_device_row(index, device, p, cx));
        }
        body.child(div().flex().justify_end().child(self.change_button(
            "mesh-clear-audit",
            tr(lang, "清除授权记录…", "Clear access history…"),
            PermissionChange::ClearAudit,
            cx,
        )))
    }

    fn mesh_device_row(
        &self,
        index: usize,
        device: &DeviceView,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = self.lang();
        let tone = classify_pair_record(device);
        let usable = tone == PairBadgeTone::Paired;
        let status = match tone {
            PairBadgeTone::Blocked => tr(lang, "已阻止", "Blocked"),
            PairBadgeTone::Paired => tr(lang, "已配对", "Paired"),
            PairBadgeTone::Incomplete => tr(lang, "配对未完成", "Incomplete pairing"),
        };
        let (status_fg, status_bg) = tone.colors(p);
        let id = device.id.clone();
        let busy = self.snapshot.busy.has_mesh_publish(&id);
        let mut row = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(p.row_bg())
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(display_label(&device.name, false)),
                    )
                    .child(pill(status, status_fg, status_bg))
                    .when(usable && !device.deny_config, |d| {
                        d.child(
                            Button::new(("publish-mesh-to", index))
                                .compact()
                                .label(tr(lang, "发布配置…", "Publish configuration…"))
                                .loading(busy)
                                .disabled(
                                    busy || self
                                        .snapshot
                                        .busy
                                        .contains(&xrose_core::OpKind::MeshPermissions),
                                )
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if !foreground(window) {
                                        return;
                                    }
                                    this.refresh_snapshot();
                                    if this.snapshot.mesh.trust.devices.iter().any(|r| {
                                        r.id == id && r.confirmed && !r.blocked && !r.deny_config
                                    }) {
                                        this.service.prepare_mesh_publication(&id);
                                        this.sync(cx);
                                        this.open_mesh_queue(window, cx);
                                    }
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .text_sm()
                    .child(tr(lang, "允许对方访问本机", "Access to this device"))
                    .when(usable, |d| {
                        d.child(self.change_button(
                            ("mesh-config-access", index),
                            if device.deny_config {
                                tr(lang, "恢复配置请求…", "Resume requests…")
                            } else {
                                tr(lang, "拒绝配置请求…", "Deny requests…")
                            },
                            PermissionChange::SetDenied {
                                device: device.id.clone(),
                                denied: !device.deny_config,
                            },
                            cx,
                        ))
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.muted_fg)
                    .child(if device.deny_config {
                        tr(
                            lang,
                            "已拒绝配置请求。所有定向发布已暂停。",
                            "Configuration requests are denied. All publications are paused.",
                        )
                    } else if device.grants.is_empty() {
                        tr(lang, "无配置读取授权。", "No configuration read access.")
                    } else {
                        tr(
                            lang,
                            "仅可取回下列配置，撤销或版本变化后失效。",
                            "May retrieve only the items below, until revoked or changed.",
                        )
                    }),
            );
        for (i, grant) in device.grants.iter().enumerate() {
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(display_label(&grant.label, false)),
                    )
                    .child(self.change_button(
                        SharedString::from(format!("revoke-grant-{index}-{i}")),
                        tr(lang, "撤销…", "Revoke…"),
                        PermissionChange::Revoke {
                            device: device.id.clone(),
                            grant: grant.id.clone(),
                        },
                        cx,
                    )),
            );
        }
        if device.file_grant {
            let mut detail = tr(lang, "自动接收文件", "Automatic file delivery").to_string();
            if let Some((count, bytes)) = device.file_limits {
                detail.push_str(&format!(
                    " · {} {count} · {} B",
                    tr(lang, "文件数上限", "Max files"),
                    bytes
                ));
            }
            row = row.child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().min_w(px(0.)).child(detail).child(
                        div().text_xs().text_color(p.muted_fg).child(tr(
                            lang,
                            "限批准时的目录，撤销后失效。",
                            "Only for the approved directory, until revoked.",
                        )),
                    ))
                    .child(self.change_button(
                        ("revoke-files", index),
                        tr(lang, "撤销…", "Revoke…"),
                        PermissionChange::RevokeFiles {
                            device: device.id.clone(),
                        },
                        cx,
                    )),
            );
        }
        let profile = &device.profile;
        let peer = &device.peer;
        let saved = !peer.is_empty()
            && self
                .snapshot
                .mesh
                .peer_prefs
                .contains_key(&peer_pref_key(profile, peer));
        let mut prefs = div().flex().items_center().gap_2().flex_wrap().child(tr(
            lang,
            "本机连接偏好",
            "Local connection settings",
        ));
        if saved {
            for (key, label, cmd) in [
                (
                    "ssh",
                    tr(lang, "SSH 设置…", "SSH settings…"),
                    Command::MeshSshSettings(profile.clone(), peer.clone()),
                ),
                (
                    "desktop",
                    tr(lang, "桌面设置…", "Desktop settings…"),
                    Command::MeshRemoteDesktopSettings(profile.clone(), peer.clone()),
                ),
            ] {
                prefs = prefs.child(
                    Button::new(SharedString::from(format!("mesh-pref-{key}-{index}")))
                        .compact()
                        .label(label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.run_command(cmd.clone(), false, window, cx)
                        })),
                );
            }
        }
        row.child(prefs)
            .child(div().text_xs().text_color(p.muted_fg).child(tr(lang, "SSH 和远程桌面由外部服务验证，配对不授予登录权限。", "SSH and remote desktop verify access separately. Pairing does not grant sign-in rights.")))
            .child(div().flex().items_center().gap_2().justify_end()
                .when(!device.blocked, |d| d.child(self.change_button(("block-device", index), tr(lang, "阻止…", "Block…"), PermissionChange::Forget {device:device.id.clone(), block:true}, cx)))
                .child(self.change_button(("forget-device", index), if device.blocked { tr(lang, "解除阻止…", "Unblock…") } else { tr(lang, "解除配对…", "Unpair…") }, PermissionChange::Forget {device:device.id.clone(), block:false}, cx)))
    }

    fn change_button(
        &self,
        id: impl Into<ElementId>,
        label: SharedString,
        change: PermissionChange,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .compact()
            .ghost()
            .disabled(
                self.snapshot
                    .busy
                    .contains(&xrose_core::OpKind::MeshPermissions),
            )
            .label(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.confirm_trust_change(change.clone(), window, cx)
            }))
    }

    fn change_summary(&self, change: &PermissionChange) -> Option<(SharedString, SharedString)> {
        let data = &self.snapshot.mesh.trust;
        let id = match change {
            PermissionChange::Reset => return data.error.as_ref().map(|_| (self.tr("重置信任", "Reset trust"), self.tr(
                "此操作不可撤销。将清除本机所有网络的配对、授权和阻止记录。恢复原始数据可避免重置。继续后需要重新配对。",
                "This permanently removes all local pairings, grants and blocks on every network. Restore the original data instead to avoid resetting. You will need to pair again."))),
            PermissionChange::ClearAudit => return Some((self.tr("清除授权记录","Clear access history"), self.tr(
                "清除本机所有网络的授权操作记录，不改变设备权限。此操作无法撤销。",
                "Clear local access history for all networks without changing device permissions. This cannot be undone."))),
            PermissionChange::RevokeFiles {device} | PermissionChange::SetDenied {device, ..} | PermissionChange::Forget {device, ..} | PermissionChange::Revoke {device, ..} => device,
        };
        let device = data.devices.iter().find(|d| &d.id == id)?;
        let mut target = format!(
            "{} · {}",
            self.mesh_network_label(&device.profile, false),
            display_label(&device.name, false)
        );
        let (title, effect) = match change {
            PermissionChange::RevokeFiles { .. } if device.file_grant => (
                self.tr("撤销自动收件", "Revoke automatic delivery"),
                self.tr(
                    "将重新逐批询问，已保存的文件不会删除。",
                    "Ask again for each batch. Saved files will not be removed.",
                ),
            ),
            PermissionChange::SetDenied { denied, .. }
                if device.confirmed && !device.blocked && device.deny_config != *denied =>
            {
                if *denied {
                    (self.tr("拒绝配置请求","Deny requests"), self.tr("将拒绝该设备的所有配置请求，并暂停对它的定向发布。", "Deny all configuration requests from this device and pause its publications."))
                } else {
                    (self.tr("恢复配置请求","Resume requests"), self.tr("该设备可重新申请配置，并可直接取回仍有效的定向发布。", "This device can request configuration again and retrieve still-valid publications directly."))
                }
            }
            PermissionChange::Revoke { grant, .. } => {
                let item = device.grants.iter().find(|g| &g.id == grant)?;
                target.push_str(&format!(" · {}", display_label(&item.label, false)));
                (
                    self.tr("撤销发布", "Revoke publication"),
                    self.tr(
                        "对方将无法再取回此版本。",
                        "The device will lose access to this version.",
                    ),
                )
            }
            PermissionChange::Forget { block: true, .. } if !device.blocked => (
                self.tr("阻止设备", "Block device"),
                self.tr(
                    "清除该设备的配对授权，并拒绝其后续配对请求。",
                    "Clear paired access and reject future pairing attempts.",
                ),
            ),
            PermissionChange::Forget { block: false, .. } if device.blocked => (
                self.tr("解除阻止", "Unblock device"),
                self.tr(
                    "允许重新配对，不恢复原授权。",
                    "Allow pairing again without restoring previous access.",
                ),
            ),
            PermissionChange::Forget { block: false, .. } => (
                self.tr("解除配对", "Unpair device"),
                self.tr(
                    "清除该设备在本机的所有配对授权。",
                    "Remove all paired access to this device.",
                ),
            ),
            _ => return None,
        };
        let note = self.tr(
            "已取回的配置无法收回，外部会话不受影响。",
            "Retrieved data cannot be recalled. External sessions are unaffected.",
        );
        Some((title, format!("{target}\n{effect} {note}").into()))
    }

    fn confirm_trust_change(
        &mut self,
        change: PermissionChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_snapshot();
        let Some((title, description)) = self.change_summary(&change) else {
            return;
        };
        let cancel = self.tr("取消", "Cancel");
        let view = cx.entity().downgrade();
        let p = palette(cx);
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let view = view.clone();
            let change = change.clone();
            let expected = (title.clone(), description.clone());
            dialog
                .confirm()
                .centered()
                .w(px(theme::DIALOG_WIDTH))
                .bg(p.panel)
                .text_color(p.fg)
                .border_color(p.border)
                .entrance(dialogs::DIALOG_ENTRANCE)
                .title(title.clone())
                .description(description.clone())
                .ok_text(title.clone())
                .ok_variant(ButtonVariant::Danger)
                .cancel_text(cancel.clone())
                .on_ok(move |_, window, cx| {
                    if !foreground(window) {
                        return false;
                    }
                    let _ = view.update(cx, |this, cx| {
                        this.refresh_snapshot();
                        if this
                            .snapshot
                            .busy
                            .contains(&xrose_core::OpKind::MeshPermissions)
                            || this.change_summary(&change).as_ref() != Some(&expected)
                        {
                            return;
                        }
                        match &change {
                            PermissionChange::Reset => this.service.reset_mesh_trust(),
                            PermissionChange::ClearAudit => this.service.clear_mesh_trust_audit(),
                            PermissionChange::RevokeFiles { device } => {
                                this.service.revoke_mesh_file_grant(device)
                            }
                            PermissionChange::SetDenied { device, denied } => {
                                this.service.set_mesh_config_denied(device, *denied)
                            }
                            PermissionChange::Forget { device, block } => {
                                this.service.forget_mesh_device(device, *block)
                            }
                            PermissionChange::Revoke { device, grant } => {
                                this.service.revoke_mesh_publication(device, grant)
                            }
                        }
                        this.sync(cx);
                    });
                    true
                })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{PairBadgeTone, classify_pair_record};
    use xrose_core::service::mesh_trust::DeviceView;

    #[test]
    fn pair_record_tone_distinguishes_paired_incomplete_and_blocked() {
        let mut record = DeviceView {
            confirmed: true,
            ..Default::default()
        };
        assert_eq!(classify_pair_record(&record), PairBadgeTone::Paired);
        record.confirmed = false;
        assert_eq!(classify_pair_record(&record), PairBadgeTone::Incomplete);
        record.blocked = true;
        record.confirmed = true;
        assert_eq!(classify_pair_record(&record), PairBadgeTone::Blocked);
    }
}
