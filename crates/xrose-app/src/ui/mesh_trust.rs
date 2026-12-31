//! Main-window-only approvals. The tray and task list never hold access decisions.
use super::mesh_sync::{Picker, config_picker, display_label};
use super::*;
use gpui_kit::component::{WindowExt, dialog::Dialog};
use std::collections::BTreeSet;
use xrose_core::service::{
    ToastLevel,
    mesh_trust::{PendingView, RequestKind, TrustView},
};

#[derive(Clone)]
pub(super) enum InboxTarget {
    Request(String),
    Preview(String),
}

#[derive(Clone)]
pub(super) struct InboxRow {
    target: InboxTarget,
    title: SharedString,
    caption: String,
}

pub(crate) fn inbox_count(snapshot: &UiSnapshot) -> usize {
    snapshot
        .mesh
        .trust
        .pending
        .iter()
        .filter(|p| p.remaining > 0)
        .count()
        + usize::from(snapshot.mesh.sync.review.is_some())
}

pub(super) fn remaining(lang: Language, seconds: u64) -> String {
    match lang {
        Language::Zh => format!("还剩 {seconds} 秒"),
        Language::En => format!("{seconds}s left"),
    }
}

fn pending<'a>(view: &'a TrustView, id: &str) -> Option<&'a PendingView> {
    view.pending.iter().find(|r| r.id == id && r.remaining > 0)
}

fn file_total(entries: &[(String, u64)]) -> Option<u64> {
    if entries.is_empty() {
        return None;
    }
    entries
        .iter()
        .try_fold(0u64, |total, (_, size)| total.checked_add(*size))
}

// Recheck the visible choice against the refreshed request, even if an old listener fires.
fn valid_answer(kind: &RequestKind, keys: &BTreeSet<String>, remember: bool) -> bool {
    match kind {
        RequestKind::Pair { verification } => {
            !verification.trim().is_empty() && keys.is_empty() && !remember
        }
        RequestKind::Files { entries, manual } => {
            file_total(entries).is_some() && keys.is_empty() && (!manual || !remember)
        }
        RequestKind::Choose { offers } => {
            !remember
                && keys.len() <= 1
                && keys
                    .iter()
                    .all(|key| !key.is_empty() && offers.iter().any(|o| &o.id == key))
        }
        RequestKind::Config {
            rows, publish_only, ..
        } => {
            let scope = mesh_sync::resolve_scope(rows, keys);
            !keys.is_empty()
                && scope.complete
                && &scope.keys == keys
                && (!remember || !scope.sensitive)
                && (!publish_only || remember)
        }
    }
}

fn title(lang: Language, kind: &RequestKind) -> SharedString {
    match kind {
        RequestKind::Pair { .. } => tr(lang, "核对配对信息", "Verify pairing"),
        RequestKind::Files { manual: true, .. } => tr(lang, "处理暂存文件", "Review staged files"),
        RequestKind::Files { manual: false, .. } => {
            tr(lang, "请求发送文件", "File transfer request")
        }
        RequestKind::Config {
            publish_only: true, ..
        } => tr(lang, "定向发布配置", "Publish to device"),
        RequestKind::Config { .. } => tr(lang, "请求共享配置", "Configuration request"),
        RequestKind::Choose { .. } => tr(lang, "选择要取回的配置", "Choose configuration"),
    }
}

pub(super) fn foreground(window: &Window) -> bool {
    window.is_window_active() && window.is_visible()
}

// Each dialog owns its disclosure state. Revealing one request never changes the global setting.
#[derive(Clone)]
struct LocalRequest {
    id: String,
    revealed: Entity<bool>,
}

pub(super) fn privacy_hint(
    lang: Language,
    p: &Palette,
    revealed: &Entity<bool>,
    cx: &Context<AppView>,
) -> Div {
    let visible = revealed.clone();
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap_2()
        .text_sm()
        .text_color(p.muted_fg)
        .child(tr(
            lang,
            "隐私模式已隐藏详情。仅在此对话框显示后可核对并确认。",
            "Details are hidden. Reveal them in this dialog only to review and confirm.",
        ))
        .child(
            Button::new("mesh-reveal")
                .compact()
                .label(tr(lang, "显示详情", "Reveal details"))
                .on_click(cx.listener(move |_, _, window, cx| {
                    if foreground(window) {
                        visible.update(cx, |v, _| *v = true);
                        cx.notify();
                    }
                })),
        )
}

pub(super) fn inbox_rows(
    rows: &[InboxRow],
    view: WeakEntity<AppView>,
    lang: Language,
    p: &Palette,
    cx: &App,
) -> Div {
    let mut list = div().flex().flex_col().gap_2().flex_shrink_0();
    for (index, row) in rows.iter().enumerate() {
        let target = row.target.clone();
        let view = view.clone();
        list = list.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .p_2()
                .rounded_md()
                .bg(p.row_bg())
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child(row.title.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.muted_fg)
                                .child(row.caption.clone()),
                        ),
                )
                .child(
                    icon_button(
                        ("mesh-inbox-item", index),
                        IconName::ChevronRight,
                        tr(lang, "查看详情", "View details"),
                        cx,
                    )
                    .on_click(move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            this.tasks_popover_open = false;
                            this.open_mesh_item(target.clone(), window, cx);
                        });
                    }),
                ),
        );
    }
    list
}

impl AppView {
    pub(super) fn mesh_network_label(&self, id: &str, hidden: bool) -> String {
        self.snapshot
            .mesh
            .profiles
            .iter()
            .find(|p| p.id == id)
            .map(|p| {
                format!(
                    "{} · {}",
                    display_label(&p.name, hidden),
                    p.provider.label()
                )
            })
            .unwrap_or_else(|| self.tr("网络不可用", "Network unavailable").to_string())
    }

    pub(super) fn mesh_inbox(&self) -> Vec<InboxRow> {
        let lang = self.lang();
        let mut rows: Vec<_> = self
            .snapshot
            .mesh
            .trust
            .pending
            .iter()
            .filter(|r| r.remaining > 0)
            .map(|item| {
                let network = self.mesh_network_label(&item.profile, self.hide_ips);
                InboxRow {
                    target: InboxTarget::Request(item.id.clone()),
                    title: title(lang, &item.kind),
                    caption: format!("{} · {}", remaining(lang, item.remaining), network),
                }
            })
            .collect();
        if let Some(review) = &self.snapshot.mesh.sync.review {
            rows.push(InboxRow {
                target: InboxTarget::Preview(review.id.clone()),
                title: tr(lang, "预览收到的配置", "Review received configuration"),
                caption: self.mesh_network_label(&review.profile, self.hide_ips),
            });
        }
        rows
    }

    pub(crate) fn open_mesh_requests(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_snapshot();
        if let [row] = self.mesh_inbox().as_slice() {
            self.tasks_popover_open = false;
            self.dismiss_action_menu(cx);
            self.open_mesh_item(row.target.clone(), window, cx);
        } else {
            self.open_mesh_queue(window, cx);
        }
    }

    // Keep this list live while the asynchronous handshake or catalog lookup completes.
    pub(super) fn open_mesh_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tasks_popover_open = false;
        self.dismiss_action_menu(cx);
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(view) = view.upgrade() else {
                return dialog;
            };
            view.update(cx, |this, cx| {
                let p = palette(cx);
                let lang = this.lang();
                let rows = this.mesh_inbox();
                let busy = this.mesh_trust_working();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(busy, |d| d.child(this.mesh_waiting_hint(&p)))
                    .when(rows.is_empty() && !busy, |d| {
                        d.child(empty_hint(
                            &p,
                            tr(lang, "暂无待确认请求", "No pending requests"),
                        ))
                    })
                    .child(inbox_rows(&rows, cx.entity().downgrade(), lang, &p, cx));
                dialogs::dialog_shell(
                    dialog,
                    this.tr("待确认请求", "Pending requests"),
                    theme::DIALOG_WIDTH,
                    &p,
                )
                .child(dialogs::dialog_scroll_body(
                    "mesh-queue-body",
                    window.viewport_size().height * 0.68,
                    body,
                ))
                .footer(dialogs::dialog_footer(
                    &p,
                    None,
                    Button::new("mesh-queue-close")
                        .label(tr(lang, "关闭", "Close"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ))
            })
        });
    }

    pub(super) fn mesh_trust_working(&self) -> bool {
        self.snapshot.busy.iter().any(|key| {
            key == "mesh-sync"
                || key == "mesh-file-review"
                || key == "mesh-file-send"
                || key.starts_with("mesh-pair:")
                || key.starts_with("mesh-publish:")
        })
    }

    pub(super) fn mesh_waiting_hint(&self, p: &Palette) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .text_color(p.muted_fg)
            .child(Spinner::new().small().color(p.primary))
            .child(self.tr(
                "组网请求处理中，可稍后在后台任务中查看。",
                "Working on a mesh request. Check Background tasks for updates.",
            ))
    }

    fn open_mesh_item(&mut self, target: InboxTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.sync(cx);
        let id = match target {
            InboxTarget::Request(id) => id,
            InboxTarget::Preview(id) => {
                self.open_mesh_preview(&id, window, cx);
                return;
            }
        };
        let picker = cx.new(|_| Picker::default());
        let request = LocalRequest {
            id,
            revealed: cx.new(|_| false),
        };
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(view) = view.upgrade() else {
                return dialog;
            };
            view.update(cx, |this, cx| {
                this.mesh_request_dialog(&request, &picker, dialog, window, cx)
            })
        });
    }

    fn mesh_request_dialog(
        &self,
        request: &LocalRequest,
        picker: &Entity<Picker>,
        dialog: Dialog,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Dialog {
        let lang = self.lang();
        let p = palette(cx);
        let hidden = self.hide_ips && !*request.revealed.read(cx);
        let Some(req) = pending(&self.snapshot.mesh.trust, &request.id) else {
            return dialogs::dialog_shell(
                dialog,
                tr(lang, "请求已结束", "Request ended"),
                theme::DIALOG_WIDTH,
                &p,
            )
            .child(div().text_sm().text_color(p.muted_fg).child(tr(
                lang,
                "请求已处理、取消或过期。",
                "This request was handled, canceled or expired.",
            )))
            .footer(dialogs::dialog_footer(
                &p,
                None,
                Button::new("mesh-request-ended")
                    .label(tr(lang, "关闭", "Close"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            ));
        };
        let wide = matches!(&req.kind, RequestKind::Config { .. });
        let name = match &req.kind {
            RequestKind::Files { manual: true, .. } => {
                tr(lang, "原生传输 · 来源未核验", "Native · Unverified source").to_string()
            }
            RequestKind::Pair { .. } if req.name == "待核对设备" => {
                tr(lang, "待核对设备", "Unverified device").to_string()
            }
            _ => display_label(&req.name, hidden),
        };
        let mut body = div().flex().flex_col().gap_3().text_sm().child(
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(div().flex_1().min_w(px(0.)).child(format!(
                    "{} · {name}",
                    self.mesh_network_label(&req.profile, hidden)
                )))
                .child(pill(
                    remaining(lang, req.remaining),
                    p.warn_text,
                    p.warning.opacity(theme::SEMANTIC_ALPHA),
                )),
        );
        let mut actions = div()
            .flex()
            .items_center()
            .flex_wrap()
            .justify_end()
            .gap_2();
        let cancel = matches!(
            &req.kind,
            RequestKind::Choose { .. }
                | RequestKind::Config {
                    publish_only: true,
                    ..
                }
        );
        let id = request.clone();
        let decline = id.clone();
        actions = actions.child(
            Button::new("mesh-request-decline")
                .label(
                    if matches!(&req.kind, RequestKind::Files { manual: true, .. }) {
                        tr(lang, "忽略", "Ignore")
                    } else if cancel {
                        tr(lang, "取消", "Cancel")
                    } else {
                        tr(lang, "拒绝", "Decline")
                    },
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.answer_request(&decline, false, BTreeSet::new(), false, window, cx)
                })),
        );
        if hidden {
            body = body.child(privacy_hint(lang, &p, &request.revealed, cx));
        } else if self.snapshot.mesh.trust.error.is_some() {
            body = body.child(div().text_color(p.danger_text).child(tr(
                lang,
                "设备信任不可用，请前往组网页恢复。",
                "Device trust unavailable. Restore it in Mesh.",
            )));
        } else {
            match &req.kind {
                RequestKind::Files { entries, manual } => {
                    let total = file_total(entries);
                    let available =
                        xrose_core::mesh::inbox::controlled_available() && total.is_some();
                    let count = entries.len();
                    let total_text = total
                        .map(|size| format!("{} ({size} B)", xrose_core::util::format_bytes(size)))
                        .unwrap_or_else(|| "—".to_owned());
                    body = body.child(div().font_weight(FontWeight::MEDIUM).child(format!("{} {count} · {total_text}",tr(lang,"文件数","Files"))))
                        .child(div().text_xs().text_color(p.warn_text).child(if *manual {
                            tr(lang, "原生传输已写入暂存区。来源未经核验，请确认是否保存。忽略不会删除文件。", "Native files are already staged. The sender is unverified. Ignoring does not delete these files.")
                        } else {
                            tr(lang, "来自已配对设备。只核对文件清单，不代表已检查文件内容。", "From a paired device. Approval covers the manifest, not the contents.")
                        }));
                    if let Some(dir) = self
                        .snapshot
                        .mesh
                        .networks
                        .iter()
                        .find(|n| n.profile_id == req.profile)
                        .and_then(|n| n.taildrop_dir.as_deref())
                    {
                        body = body.child(div().text_xs().text_color(p.muted_fg).child(format!(
                            "{}: {}",
                            tr(lang, "保存到", "Save to"),
                            display_label(dir, false)
                        )));
                    }
                    for (name, size) in entries {
                        body = body.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .rounded_md()
                                .bg(p.row_bg())
                                .p_2()
                                .child(
                                    div()
                                        .min_w(px(0.))
                                        .flex_1()
                                        .whitespace_normal()
                                        .child(display_label(name, false)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.muted_fg)
                                        .child(format!("{size} B")),
                                ),
                        );
                    }
                    if !available {
                        body = body.child(div().text_color(p.warn_text).child(tr(
                            lang,
                            "此批次暂不可处理，请检查文件传输支持。",
                            "This batch is unavailable. Check file-transfer support.",
                        )));
                    } else if *manual {
                        let delete = id.clone();
                        actions = actions.child(
                            Button::new("mesh-staged-delete")
                                .label(tr(lang, "删除…", "Delete…"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.confirm_staged_delete(delete.clone(), count, window, cx)
                                })),
                        );
                    } else {
                        body = body.child(div().text_xs().text_color(p.muted_fg).child(tr(lang,
                            "记住后，仅在当前目录自动接收此设备的文件。每批文件数和总字节数均不得超过本次，直至撤销。",
                            "Remember to accept future batches from this device in this directory until revoked. Both the file count and total bytes are limited to this batch.")));
                        let remember = id.clone();
                        actions = actions.child(
                            Button::new("mesh-files-remember")
                                .label(tr(lang, "允许并记住", "Remember limits"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.answer_request(
                                        &remember,
                                        true,
                                        BTreeSet::new(),
                                        true,
                                        window,
                                        cx,
                                    )
                                })),
                        );
                    }
                    if available {
                        actions = actions.child(
                            Button::new("mesh-files-accept")
                                .primary()
                                .label(if *manual {
                                    tr(lang, "保存文件", "Save files")
                                } else {
                                    tr(lang, "仅本次允许", "Allow once")
                                })
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.answer_request(
                                        &id,
                                        true,
                                        BTreeSet::new(),
                                        false,
                                        window,
                                        cx,
                                    )
                                })),
                        );
                    }
                }
                RequestKind::Pair { verification } => {
                    body = body.child(tr(lang, "设备名称尚未核验。请当面或通过独立可信渠道逐组核对两台设备显示的校验值。", "The device name is unverified. Compare every group on both screens in person or over a separate trusted channel."))
                        .child(div().rounded_md().bg(p.row_bg()).p_3().text_color(p.primary).font_weight(FontWeight::SEMIBOLD)
                            .font_family(cx.theme().mono_font_family.clone()).child(verification.clone()))
                        .child(div().text_xs().text_color(p.muted_fg).child(tr(lang, "双方都要确认。配对不授予访问权限，重新配对会清除原授权。", "Both sides must confirm. Pairing grants no access. Pairing again clears previous grants.")));
                    actions = actions.child(
                        Button::new("mesh-request-verify")
                            .primary()
                            .disabled(verification.trim().is_empty())
                            .label(tr(lang, "确认一致", "Values match"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.answer_request(&id, true, BTreeSet::new(), false, window, cx)
                            })),
                    );
                }
                RequestKind::Choose { offers } => {
                    body = body.child(tr(lang, "从已配对设备取回配置。收到后需在本机预览并确认合并。", "Retrieve from this paired device. Review and confirm locally before merging."));
                    for (index, offer) in offers.iter().enumerate() {
                        let key = offer.id.clone();
                        let fetch = id.clone();
                        body = body.child(
                            div()
                                .p_2()
                                .bg(p.row_bg())
                                .rounded_md()
                                .flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .child(display_label(&offer.label, false)),
                                )
                                .child(
                                    Button::new(("mesh-fetch-offer", index))
                                        .compact()
                                        .label(tr(lang, "取回预览", "Retrieve"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.answer_request(
                                                &fetch,
                                                true,
                                                BTreeSet::from([key.clone()]),
                                                false,
                                                window,
                                                cx,
                                            )
                                        })),
                                ),
                        );
                    }
                    actions = actions.child(
                        Button::new("mesh-request-fresh")
                            .primary()
                            .label(tr(lang, "申请其他配置", "Request other items"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.answer_request(&id, true, BTreeSet::new(), false, window, cx)
                            })),
                    );
                }
                RequestKind::Config {
                    rows,
                    publish_only,
                    source_label,
                } => {
                    let (list, scope) = config_picker(picker, rows, lang, &p, false, cx);
                    body = body.child(div().text_sm().child(format!("{} · {}",tr(lang, "本机来源配置档", "Local source profile"), display_label(source_label, false))))
                        .child(tr(lang, "仅允许该已配对设备取回勾选项和必需依赖。记住的范围仅限当前版本，内容变化后需重新批准，可在设备权限中撤销。", "Only this paired device can retrieve the selected items and required dependencies. Remembered access is limited to this version. Changes require approval. Revoke in Device permissions."))
                        .child(list);
                    let count = scope.keys.len();
                    let usable = scope.complete && count > 0;
                    if scope.sensitive {
                        body = body.child(div().text_color(p.warn_text).child(tr(lang, "所选范围含凭据或私密数据，仅可共享一次，不能定向发布。", "The selection includes credentials or private data. It can only be shared once, not published.")));
                    } else {
                        let keys = scope.keys.clone();
                        let remember = id.clone();
                        actions = actions.child(
                            Button::new("mesh-request-remember")
                                .disabled(!usable)
                                .when(*publish_only, |b| b.primary())
                                .label(format!(
                                    "{} ({count})",
                                    if *publish_only {
                                        tr(lang, "发布所选", "Publish")
                                    } else {
                                        tr(lang, "允许并记住", "Allow and remember")
                                    }
                                ))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.answer_request(
                                        &remember,
                                        true,
                                        keys.clone(),
                                        true,
                                        window,
                                        cx,
                                    )
                                })),
                        );
                    }
                    if !publish_only {
                        actions = actions.child(
                            Button::new("mesh-request-once")
                                .primary()
                                .disabled(!usable)
                                .label(format!(
                                    "{} ({count})",
                                    tr(lang, "仅本次允许", "Allow once")
                                ))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.answer_request(
                                        &id,
                                        true,
                                        scope.keys.clone(),
                                        false,
                                        window,
                                        cx,
                                    )
                                })),
                        );
                    }
                }
            }
        }
        dialogs::dialog_shell(
            dialog,
            title(lang, &req.kind),
            if wide {
                theme::DIALOG_WIDE
            } else {
                theme::DIALOG_WIDTH
            },
            &p,
        )
        .overlay_closable(false)
        .child(dialogs::dialog_scroll_body(
            "mesh-request-body",
            window.viewport_size().height * 0.68,
            body,
        ))
        .footer(dialogs::dialog_footer(&p, None, actions))
    }

    fn confirm_staged_delete(
        &mut self,
        request: LocalRequest,
        count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lang = self.lang();
        let p = palette(cx);
        let view = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |dialog,_,_| {
            let view = view.clone();
            let id = request.id.clone();
            let revealed = request.revealed.clone();
            dialog.confirm().centered().w(px(theme::DIALOG_WIDTH)).bg(p.panel).text_color(p.fg).border_color(p.border)
                .entrance(dialogs::DIALOG_ENTRANCE).title(tr(lang,"删除暂存文件","Delete staged files"))
                .description(format!("{}: {count}. {}",tr(lang,"文件数","Files"),tr(lang,"删除此批暂存文件后无法恢复。","Deleting this batch cannot be undone.")))
                .ok_text(tr(lang,"删除文件","Delete files")).ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                .cancel_text(tr(lang,"取消","Cancel")).on_ok(move |_,window,cx| {
                    if !foreground(window) {return false;}
                    let _ = view.update(cx, |this,cx| {
                        this.refresh_snapshot();
                        if (!this.hide_ips || *revealed.read(cx)) && xrose_core::mesh::inbox::controlled_available() && pending(&this.snapshot.mesh.trust,&id).is_some_and(|r| matches!(&r.kind, RequestKind::Files {entries, manual:true} if entries.len()==count)) {
                            this.service.answer_mesh_trust(&id,true,BTreeSet::from(["delete".to_owned()]),false);
                        }
                        this.sync(cx);
                    });
                    true
                })
        });
    }

    fn answer_request(
        &mut self,
        request: &LocalRequest,
        allow: bool,
        keys: BTreeSet<String>,
        remember: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !foreground(window) {
            return;
        }
        self.refresh_snapshot();
        let trust = &self.snapshot.mesh.trust;
        let id = &request.id;
        let actionable = pending(trust, id).is_some_and(|req| {
            !allow
                || ((!self.hide_ips || *request.revealed.read(cx))
                    && trust.error.is_none()
                    && valid_answer(&req.kind, &keys, remember))
        });
        if !actionable {
            self.service.toast(
                ToastLevel::Warning,
                self.tr(
                    "无法确认，请重新查看请求。",
                    "Unable to confirm. Review the request again.",
                ),
            );
        } else {
            self.service.answer_mesh_trust(id, allow, keys, remember);
        }
        self.sync(cx);
        window.close_dialog(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{file_total, mesh_sync, pending, remaining, title, valid_answer};
    use std::collections::BTreeSet;
    use xrose_core::service::mesh_trust::{PendingView, RequestKind, TrustView};
    use xrose_core::settings::Language;
    use xrose_core::{
        mesh::sync::data::{Category, ShareRow},
        service::mesh_trust::PublicationView,
    };

    #[test]
    fn stale_requests_are_not_actionable_and_titles_do_not_contain_details() {
        let mut trust = TrustView::default();
        let kind = RequestKind::Pair {
            verification: "example comparison".into(),
        };
        trust.pending.push(PendingView {
            id: "fixture".into(),
            profile: "network".into(),
            name: "Example".into(),
            remaining: 1,
            kind,
        });
        let req = pending(&trust, "fixture").unwrap();
        assert_eq!(title(Language::En, &req.kind).to_string(), "Verify pairing");
        assert!(valid_answer(&req.kind, &BTreeSet::new(), false));
        assert!(!valid_answer(&req.kind, &BTreeSet::new(), true));
        assert!(pending(&trust, "old").is_none());
        trust.pending[0].remaining = 0;
        assert!(pending(&trust, "fixture").is_none());
        assert_eq!(remaining(Language::Zh, 1), "还剩 1 秒");
        assert_eq!(remaining(Language::En, 1), "1s left");
    }

    #[test]
    fn approvals_include_dependencies_and_sensitive_ones_cannot_be_remembered() {
        let mut rows = vec![
            ShareRow {
                key: "node:chain".into(),
                category: Category::Nodes,
                name: "Chain".into(),
                sensitive: false,
                dependencies: vec!["node:hop".into()],
                references: vec![],
            },
            ShareRow {
                key: "node:hop".into(),
                category: Category::Nodes,
                name: "Hop".into(),
                sensitive: true,
                dependencies: vec![],
                references: vec![],
            },
        ];
        let explicit = BTreeSet::from(["node:chain".into()]);
        let resolved = mesh_sync::resolve_scope(&rows, &explicit);
        assert!(resolved.complete && resolved.sensitive);
        assert_eq!(resolved.keys.len(), 2);
        assert!(!mesh_sync::resolve_scope(&rows[..1], &explicit).complete);
        assert!(
            mesh_sync::resolve_scope(&rows, &BTreeSet::new())
                .keys
                .is_empty()
        );
        let ask = RequestKind::Config {
            rows: rows.clone(),
            publish_only: false,
            source_label: "Example".into(),
        };
        assert!(!valid_answer(&ask, &explicit, false));
        assert!(valid_answer(&ask, &resolved.keys, false));
        assert!(!valid_answer(&ask, &resolved.keys, true));
        rows[1].sensitive = false;
        let publish = RequestKind::Config {
            rows,
            publish_only: true,
            source_label: "Example".into(),
        };
        assert!(!valid_answer(&publish, &resolved.keys, false));
        assert!(valid_answer(&publish, &resolved.keys, true));
        assert!(!valid_answer(&publish, &BTreeSet::new(), true));
    }

    #[test]
    fn a_publication_must_be_one_of_the_current_offers() {
        let ask = RequestKind::Choose {
            offers: vec![PublicationView {
                id: "one".into(),
                label: "Example".into(),
            }],
        };
        assert!(valid_answer(&ask, &BTreeSet::new(), false));
        assert!(valid_answer(&ask, &BTreeSet::from(["one".into()]), false));
        assert!(!valid_answer(
            &ask,
            &BTreeSet::from(["other".into()]),
            false
        ));
        assert!(!valid_answer(
            &ask,
            &BTreeSet::from(["one".into(), "other".into()]),
            false
        ));
    }

    #[test]
    fn staged_files_need_explicit_delivery_and_never_create_grants() {
        let files = vec![("example.txt".into(), 7), ("second.txt".into(), 9)];
        assert_eq!(file_total(&files), Some(16));
        assert!(file_total(&[]).is_none());
        assert!(file_total(&[("a".into(), u64::MAX), ("b".into(), 1)]).is_none());
        let manual = RequestKind::Files {
            entries: files.clone(),
            manual: true,
        };
        assert!(!valid_answer(&manual, &BTreeSet::new(), true));
        assert!(valid_answer(&manual, &BTreeSet::new(), false));
        let transfer = RequestKind::Files {
            entries: files,
            manual: false,
        };
        assert!(valid_answer(&transfer, &BTreeSet::new(), true));
        assert!(!valid_answer(
            &transfer,
            &BTreeSet::from(["delete".into()]),
            false
        ));
    }
}
