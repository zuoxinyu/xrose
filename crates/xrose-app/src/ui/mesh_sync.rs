//! Temporary sharing and local review. Trust requests reuse the same configuration picker.
use super::mesh_trust::{foreground, privacy_hint};
use super::*;
use gpui_kit::component::{WindowExt, checkbox::Checkbox};
use std::collections::{BTreeMap, BTreeSet};
use xrose_core::mesh::{
    MeshPeer, MeshPhase,
    sync::data::{Category, Difference, ReviewRow, ShareRow},
};
use xrose_core::service::ToastLevel;

const PAGE: usize = 12;

#[derive(Default)]
pub(super) struct Picker {
    bound: Option<String>,
    explicit: BTreeSet<String>,
    filters: BTreeSet<Category>,
    selected_only: bool,
    page: usize,
}

pub(super) struct Scope {
    pub keys: BTreeSet<String>,
    pub sensitive: bool,
    pub complete: bool,
    required: BTreeSet<String>,
}

// ShareRow dependencies are the flattened, mandatory keys produced by the service.
pub(super) fn resolve_scope(rows: &[ShareRow], explicit: &BTreeSet<String>) -> Scope {
    let required: BTreeSet<_> = rows
        .iter()
        .filter(|row| explicit.contains(&row.key))
        .flat_map(|row| row.dependencies.iter().cloned())
        .collect();
    let keys: BTreeSet<_> = explicit.union(&required).cloned().collect();
    let mut matched = BTreeSet::new();
    let mut complete = true;
    let mut sensitive = false;
    for row in rows.iter().filter(|r| keys.contains(&r.key)) {
        complete &=
            matched.insert(row.key.as_str()) && row.dependencies.iter().all(|k| keys.contains(k));
        sensitive |= row.sensitive;
    }
    Scope {
        complete: complete && matched.len() == keys.len(),
        keys,
        sensitive,
        required,
    }
}

fn missing_review_keys(rows: &[ReviewRow], selected: &BTreeSet<String>) -> BTreeSet<String> {
    let identical: BTreeSet<_> = rows
        .iter()
        .filter(|r| r.difference == Difference::Identical)
        .map(|r| r.key.as_str())
        .collect();
    rows.iter()
        .filter(|r| selected.contains(&r.key))
        .flat_map(|r| &r.dependencies)
        .filter(|key| !identical.contains(key.as_str()) && !selected.contains(*key))
        .cloned()
        .collect()
}

pub(super) fn display_label(text: &str, private: bool) -> String {
    if private {
        return "•••".into();
    }
    let clean: String = text.chars().filter(|ch| !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')).take(160).collect();
    if clean.contains("://") || clean.contains("enc:v1:") || clean.starts_with("Bearer ") {
        return "•••".into();
    }
    if clean.trim().is_empty() {
        return "—".into();
    }
    clean
}

fn public_share_advertised(open: bool, trust_version: u8) -> bool {
    open && trust_version == 0
}

fn label(lang: Language, c: Category) -> SharedString {
    match c {
        Category::Nodes => tr(lang, "节点", "Nodes"),
        Category::Subscriptions => tr(lang, "节点订阅", "Subscriptions"),
        Category::Networks => tr(lang, "组网配置", "Mesh profiles"),
        Category::Rules => tr(lang, "自定义规则", "Custom rules"),
    }
}
pub(super) fn peer_connection_badge(
    peer: &MeshPeer,
    lang: Language,
    hide_ips: bool,
    suffixes: &[&str],
) -> Option<(String, bool)> {
    match peer.connection.as_deref() {
        Some("direct") => {
            let label = match peer
                .tunnel_proto
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(proto) => format!(
                    "{} · {}",
                    tr(lang, "直连", "Direct"),
                    proto.to_ascii_uppercase()
                ),
                None => tr(lang, "直连", "Direct").to_string(),
            };
            Some((label, true))
        }
        Some("relay") => {
            let label = if let Some(region) = peer
                .relay_region
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let display = if hide_ips {
                    xrose_core::privacy::mask_magic_dns_name(region, suffixes)
                } else {
                    region.to_string()
                };
                format!("{} · {display}", tr(lang, "中继", "Relay"))
            } else if peer.tunnel_proto.as_deref() == Some("peer-relay") {
                tr(lang, "对端中继", "Peer relay").to_string()
            } else {
                tr(lang, "中继", "Relay").to_string()
            };
            Some((label, false))
        }
        _ => None,
    }
}

fn item_label(lang: Language, category: Category, key: &str, name: &str) -> String {
    let category = if key.starts_with("set:") {
        tr(lang, "规则集", "Rule set")
    } else if key.starts_with("group:") {
        tr(lang, "规则分组", "Rule group")
    } else {
        label(lang, category)
    };
    format!("{} · {}", category, display_label(name, false))
}

fn item_details(
    lang: Language,
    p: &Palette,
    dependencies: &[String],
    names: &BTreeMap<&str, &str>,
    references: &[String],
) -> Div {
    let mut detail = div()
        .flex()
        .flex_col()
        .gap_1()
        .text_xs()
        .text_color(p.muted_fg);
    if !dependencies.is_empty() {
        let labels = dependencies
            .iter()
            .map(|key| {
                names
                    .get(key.as_str())
                    .map(|name| display_label(name, false))
                    .unwrap_or_else(|| tr(lang, "缺少依赖", "Missing item").to_string())
            })
            .collect::<Vec<_>>()
            .join(", ");
        detail = detail.child(format!("{}: {labels}", tr(lang, "必需依赖", "Required")));
    }
    if !references.is_empty() {
        let labels = references
            .iter()
            .map(|name| display_label(name, false))
            .collect::<Vec<_>>()
            .join(", ");
        detail = detail.child(format!(
            "{}: {labels}",
            tr(lang, "包含或引用", "Includes or references")
        ));
    }
    detail
}

fn item_card(
    p: &Palette,
    checkbox: Checkbox,
    status: Option<SharedString>,
    sensitive: bool,
    lang: Language,
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .rounded_md()
        .bg(p.row_bg())
        .p_2()
        .child(
            div()
                .flex()
                .gap_2()
                .items_center()
                .child(checkbox.flex_1().min_w(px(0.)))
                .when_some(status, |d, s| {
                    d.child(div().text_xs().text_color(p.muted_fg).child(s))
                })
                .when(sensitive, |d| {
                    d.child(pill(
                        tr(lang, "含敏感信息", "Sensitive"),
                        p.warn_text,
                        p.warning.opacity(theme::SEMANTIC_ALPHA),
                    ))
                }),
        )
}

fn pager(
    picker: &Entity<Picker>,
    page: usize,
    pages: usize,
    lang: Language,
    cx: &Context<AppView>,
) -> Div {
    let mut row = div().flex().items_center().gap_2();
    for (id, label, target) in [
        (
            "sync-prev",
            tr(lang, "上一页", "Previous"),
            page.saturating_sub(1),
        ),
        (
            "sync-next",
            tr(lang, "下一页", "Next"),
            (page + 1).min(pages - 1),
        ),
    ] {
        if id == "sync-next" {
            row = row.child(format!("{} / {pages}", page + 1));
        }
        let state = picker.clone();
        row = row.child(
            Button::new(id)
                .compact()
                .label(label)
                .disabled(target == page)
                .on_click(cx.listener(move |_, _, _, cx| {
                    state.update(cx, |s, _| s.page = target);
                    cx.notify();
                })),
        );
    }
    row
}

fn item_toggle(
    picker: &Entity<Picker>,
    index: usize,
    key: String,
    text: String,
    selected: bool,
    disabled: bool,
    cx: &Context<AppView>,
) -> Checkbox {
    let state = picker.clone();
    Checkbox::new(("mesh-scope", index))
        .label(text)
        .checked(selected)
        .disabled(disabled)
        .on_change(cx.listener(move |_, on: &bool, _, cx| {
            state.update(cx, |s, _| {
                if *on {
                    s.explicit.insert(key.clone());
                } else {
                    s.explicit.remove(&key);
                }
            });
            cx.notify();
        }))
}

pub(super) fn config_picker(
    picker: &Entity<Picker>,
    rows: &[ShareRow],
    lang: Language,
    p: &Palette,
    busy: bool,
    cx: &Context<AppView>,
) -> (Div, Scope) {
    let ui = picker.read(cx);
    let scope = resolve_scope(rows, &ui.explicit);
    let mut filters = div().flex().flex_wrap().items_center().gap_2();
    for (i, c) in Category::ALL.into_iter().enumerate() {
        let count = rows.iter().filter(|r| r.category == c).count();
        if count == 0 {
            continue;
        }
        let state = picker.clone();
        let on = ui.filters.contains(&c);
        filters = filters.child(
            toggle_chip(
                ("mesh-filter", i),
                format!("{} ({count})", label(lang, c)),
                on,
                p,
                cx,
            )
            .disabled(busy)
            .on_click(cx.listener(move |_, _, _, cx| {
                state.update(cx, |s, _| {
                    if on {
                        s.filters.remove(&c);
                    } else {
                        s.filters.insert(c);
                    }
                    s.page = 0;
                    s.selected_only = false;
                });
                cx.notify();
            })),
        );
    }
    let state = picker.clone();
    filters = filters.child(
        toggle_chip(
            "mesh-selected-only",
            format!(
                "{} ({})",
                tr(lang, "仅看已选", "Selected"),
                scope.keys.len()
            ),
            ui.selected_only,
            p,
            cx,
        )
        .disabled(busy)
        .on_click(cx.listener(move |_, _, _, cx| {
            state.update(cx, |s, _| {
                s.selected_only = !s.selected_only;
                s.filters.clear();
                s.page = 0;
            });
            cx.notify();
        })),
    );
    let visible: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            if ui.selected_only {
                scope.keys.contains(&r.key)
            } else {
                ui.filters.is_empty()
                    || ui.filters.contains(&r.category)
                    || scope.required.contains(&r.key)
            }
        })
        .collect();
    let pages = visible.len().div_ceil(PAGE).max(1);
    let page = ui.page.min(pages - 1);
    let names: BTreeMap<_, _> = rows
        .iter()
        .map(|r| (r.key.as_str(), r.name.as_str()))
        .collect();
    let mut panel = div().flex().flex_col().gap_2().child(filters)
        .child(div().text_xs().text_color(p.muted_fg).child(tr(lang, "筛选不改变选择。必需依赖会自动勾选，并随所选项目一并共享。", "Filters keep your selection. Required dependencies are selected and shared with their items.")))
        .when(!scope.complete, |d| d.child(div().text_sm().text_color(p.danger_text).child(tr(lang, "所选项目缺少依赖，请调整选择。", "A dependency is missing. Change the selection."))))
        .when(visible.is_empty(), |d| d.child(empty_hint(p, tr(lang, "当前没有可显示的项目", "No items to display"))));
    for &(index, row) in visible.iter().skip(page * PAGE).take(PAGE) {
        let required = scope.required.contains(&row.key);
        let checked = scope.keys.contains(&row.key);
        let status = if required {
            Some(tr(lang, "必需依赖", "Required"))
        } else if checked {
            Some(tr(lang, "已选择", "Selected"))
        } else {
            None
        };
        let checkbox = item_toggle(
            picker,
            index,
            row.key.clone(),
            item_label(lang, row.category, &row.key, &row.name),
            checked,
            busy || required,
            cx,
        );
        panel = panel.child(item_card(p, checkbox, status, row.sensitive, lang).when(
            !row.dependencies.is_empty() || !row.references.is_empty(),
            |d| {
                d.child(item_details(
                    lang,
                    p,
                    &row.dependencies,
                    &names,
                    &row.references,
                ))
            },
        ));
    }
    let state = picker.clone();
    panel = panel.child(
        div()
            .flex()
            .flex_wrap()
            .justify_between()
            .items_center()
            .gap_2()
            .child(
                Button::new("mesh-clear-scope")
                    .compact()
                    .ghost()
                    .disabled(busy || ui.explicit.is_empty())
                    .label(tr(lang, "清空所选", "Clear selection"))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        state.update(cx, |s, _| *s = Picker::default());
                        cx.notify();
                    })),
            )
            .when(pages > 1, |d| d.child(pager(picker, page, pages, lang, cx))),
    );
    (panel, scope)
}

struct Receipt {
    profile: String,
    peer: String,
    name: String,
    code: Option<Entity<InputState>>,
    requested: bool,
    bound: Option<String>,
}

impl AppView {
    pub(super) fn open_mesh_share_dialog(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .snapshot
            .mesh
            .networks
            .iter()
            .any(|n| n.profile_id == id && n.phase == xrose_core::mesh::MeshPhase::Connected)
        {
            return;
        }
        let picker = cx.new(|_| Picker::default());
        let revealed = cx.new(|_| false);
        if self.snapshot.mesh.sync.sharing_profile.as_ref() != Some(&id) {
            self.service.prepare_mesh_share(id.clone());
        }
        self.sync(cx);
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(view) = view.upgrade() else {
                return dialog;
            };
            view.update(cx, |this, cx| {
                let p = palette(cx);
                let busy = this.snapshot.busy.contains(&xrose_core::OpKind::MeshShare);
                let connected = this.snapshot.mesh.networks.iter().any(|n| {
                    n.profile_id == id && n.phase == xrose_core::mesh::MeshPhase::Connected
                });
                let (body, footer_actions) = if connected {
                    this.share_controls(&id, &picker, &revealed, &p, cx)
                } else {
                    (
                        div().text_sm().text_color(p.muted_fg).child(this.tr(
                            "网络已断开。重新连接后可共享配置。",
                            "Reconnect this network to share configuration.",
                        )),
                        Some(
                            div().flex().justify_end().gap_2().child(
                                Button::new("mesh-share-disconnected-close")
                                    .label(this.tr("关闭", "Close"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            ),
                        ),
                    )
                };
                let service = this.service.clone();
                let profile = id.clone();
                super::dialogs::settings_dialog(
                    dialog,
                    this.tr("临时共享码", "Temporary sharing code"),
                    body,
                    &p,
                    window,
                )
                .overlay_closable(false)
                .when_some(footer_actions, |d, actions| {
                    d.footer(super::dialogs::dialog_footer(&p, None, actions))
                })
                .on_cancel(move |_, _, _| !busy)
                .on_close(move |_, _, _| service.close_mesh_share(&profile))
            })
        });
    }

    fn share_controls(
        &mut self,
        id: &str,
        picker: &Entity<Picker>,
        revealed: &Entity<bool>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> (Div, Option<Div>) {
        let lang = self.lang();
        let busy = self.snapshot.busy.contains(&xrose_core::OpKind::MeshShare);
        let sharing = self.snapshot.mesh.sync.sharing_profile.as_deref() == Some(id);
        let mut panel = div().flex().flex_col().gap_2().pb_1();
        if sharing {
            let profile = id.to_string();
            let stop = profile.clone();
            let message = tr(
                lang,
                "持码者在十分钟有效期内可重复取回所选内容，不会自动配对。关闭窗口不会停止共享。",
                "Anyone with the code can retrieve these items repeatedly for up to ten minutes. Closing this dialog does not stop sharing. No pairing is created.",
            );
            panel = panel.child(div().text_sm().child(message));
            let actions = div()
                .flex()
                .items_center()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("mesh-revoke")
                        .label(tr(lang, "停止共享", "Stop sharing"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.service.stop_mesh_share(&stop);
                            this.sync(cx);
                            window.close_dialog(cx);
                        })),
                )
                .child(
                    Button::new("mesh-close-share-active")
                        .label(tr(lang, "关闭", "Close"))
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("mesh-copy-code")
                        .primary()
                        .label(tr(lang, "复制共享码", "Copy sharing code"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !foreground(window) {
                                return;
                            }
                            if let Some(code) = this.service.mesh_share_code(&profile) {
                                cx.write_to_clipboard(ClipboardItem::new_string(code));
                                this.service.toast(
                                    xrose_core::service::ToastLevel::Success,
                                    this.tr("已复制共享码", "Sharing code copied"),
                                );
                            }
                        })),
                );
            (panel, Some(actions))
        } else {
            let Some(catalog) = self
                .snapshot
                .mesh
                .sync
                .catalog
                .as_ref()
                .filter(|v| v.profile == id)
                .cloned()
            else {
                if busy {
                    return (
                        panel.child(div().text_sm().text_color(p.muted_fg).child(tr(
                            lang,
                            "正在读取共享项目…",
                            "Loading items to share…",
                        ))),
                        None,
                    );
                }
                let profile = id.to_string();
                let close = profile.clone();
                let state = picker.clone();
                let actions = div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("mesh-close-share-empty")
                            .label(tr(lang, "取消", "Cancel"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.service.close_mesh_share(&close);
                                window.close_dialog(cx);
                            })),
                    )
                    .child(
                        Button::new("mesh-reload-share")
                            .primary()
                            .label(tr(lang, "重新读取共享项目", "Reload items to share"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                state.update(cx, |s, _| *s = Picker::default());
                                this.service.prepare_mesh_share(profile.clone());
                                cx.notify();
                            })),
                    );
                return (panel, Some(actions));
            };
            if self.hide_ips && !*revealed.read(cx) {
                return (panel.child(privacy_hint(lang, p, revealed, cx)), None);
            }
            let revealed = revealed.clone();
            let (list, scope) = config_picker(picker, &catalog.rows, lang, p, busy, cx);
            panel = panel.child(div().text_sm().text_color(p.warn_text).child(tr(lang,
                "持码者可在十分钟内重复取回所选内容，包括节点凭据、订阅地址或组网密钥。使用临时共享码不会配对或创建长期授权。",
                "Anyone with the code may retrieve these items repeatedly for ten minutes, including credentials, subscription URLs or mesh keys. This does not pair devices or grant lasting access.")))
                .child(list);
            let profile = id.to_owned();
            let count = scope.keys.len();
            let actions = div()
                .flex()
                .gap_2()
                .items_center()
                .justify_end()
                .child(
                    Button::new("mesh-cancel-share")
                        .label(tr(lang, "取消", "Cancel"))
                        .disabled(busy)
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .child(
                    Button::new("mesh-create-code")
                        .primary()
                        .loading(busy)
                        .disabled(busy || !scope.complete || count == 0)
                        .label(format!(
                            "{} ({count})",
                            tr(lang, "生成共享码", "Create sharing code")
                        ))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if !foreground(window) || (this.hide_ips && !*revealed.read(cx)) {
                                return;
                            }
                            this.service.offer_mesh_data(
                                profile.clone(),
                                catalog.id.clone(),
                                scope.keys.clone(),
                            );
                            this.sync(cx);
                        })),
                );
            (panel, Some(actions))
        }
    }

    pub(super) fn open_mesh_receive_dialog(
        &mut self,
        profile: String,
        peer: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_snapshot();
        if self.snapshot.mesh.sync.review.is_some()
            || self.snapshot.busy.contains(&xrose_core::OpKind::MeshSync)
        {
            self.service.toast(
                ToastLevel::Info,
                self.tr(
                    "请先在后台任务中处理当前配置请求或预览。",
                    "Finish the current request or preview in Background tasks first.",
                ),
            );
            self.open_mesh_queue(window, cx);
            return;
        }
        let code = cx.new(|cx| InputState::new(window, cx).masked(true));
        self.show_receipt(
            Receipt {
                profile,
                peer,
                name,
                code: Some(code),
                requested: false,
                bound: None,
            },
            window,
            cx,
        );
    }

    pub(super) fn open_mesh_preview(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self
            .snapshot
            .mesh
            .sync
            .review
            .as_ref()
            .filter(|r| r.id == id)
        else {
            self.service.toast(
                ToastLevel::Warning,
                self.tr(
                    "预览已失效，请重新接收。",
                    "Preview expired. Receive again.",
                ),
            );
            return;
        };
        let name = self
            .mesh_peer(&review.profile, &review.peer)
            .map(|(_, peer)| peer.name.clone())
            .unwrap_or_default();
        let state = Receipt {
            profile: review.profile.clone(),
            peer: review.peer.clone(),
            name,
            code: None,
            requested: true,
            bound: Some(id.to_owned()),
        };
        self.show_receipt(state, window, cx);
    }

    fn show_receipt(&mut self, receipt: Receipt, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|_| receipt);
        let revealed = cx.new(|_| false);
        let picker = cx.new(|_| Picker::default());
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let Some(view) = view.upgrade() else {
                return dialog;
            };
            view.update(cx, |this, cx| {
                let p = palette(cx);
                let lang = this.lang();
                let busy = this.snapshot.busy.contains(&xrose_core::OpKind::MeshSync);
                let close = Button::new("mesh-close-receipt")
                    .disabled(busy)
                    .label(tr(lang, "关闭", "Close"))
                    .on_click(|_, window, cx| window.close_dialog(cx));
                let receipt = state.read(cx);
                let active = this.snapshot.mesh.sync.review.as_ref().filter(|r| {
                    receipt.requested
                        && receipt.profile == r.profile
                        && receipt.peer == r.peer
                        && receipt.bound.as_ref().is_none_or(|bound| bound == &r.id)
                });
                let hidden = this.hide_ips && !*revealed.read(cx);
                let name = display_label(&receipt.name, hidden);
                let mut panel = div().flex().flex_col().gap_2().child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(format!(
                            "{} · {name}",
                            this.mesh_network_label(&receipt.profile, hidden)
                        )),
                );
                let title = if receipt.code.is_some() {
                    tr(lang, "接收临时共享", "Receive temporary share")
                } else {
                    tr(lang, "合并预览", "Merge preview")
                };
                let actions;
                if hidden {
                    panel = panel.child(privacy_hint(lang, &p, &revealed, cx));
                    actions = div().child(close);
                } else if let Some(review) = active {
                    if picker.read(cx).bound.as_ref() != Some(&review.id) {
                        state.update(cx, |s, _| s.bound = Some(review.id.clone()));
                        picker.update(cx, |s, _| {
                            s.bound = Some(review.id.clone());
                            s.explicit = review
                                .rows
                                .iter()
                                .filter(|r| r.difference == Difference::New)
                                .map(|r| r.key.clone())
                                .collect();
                            s.page = 0;
                        });
                    }
                    let (card, buttons) =
                        this.sync_review(&picker, &review.id, &review.rows, busy, &p, cx);
                    panel = panel.child(card);
                    actions = buttons;
                } else if receipt.bound.is_none()
                    && let Some(code) = &receipt.code
                {
                    let (card, buttons) = this.receive_controls(&state, code, busy, &p, cx);
                    panel = panel.child(card);
                    actions = buttons;
                } else {
                    panel = panel.child(div().text_sm().text_color(p.muted_fg).child(tr(
                        lang,
                        "本次预览已结束。",
                        "This preview has ended.",
                    )));
                    actions = div().child(close);
                }
                let state = state.clone();
                let view = cx.entity().downgrade();
                dialogs::settings_dialog(dialog, title, panel, &p, window)
                    .overlay_closable(false)
                    .footer(dialogs::dialog_footer(&p, None, actions))
                    .on_cancel(move |_, _, _| !busy)
                    .on_close(move |_, window, cx| {
                        let _ = view.update(cx, |this, cx| {
                            let state = state.read(cx);
                            if !hidden && let Some(id) = &state.bound {
                                this.service.cancel_mesh_review(id);
                            }
                            if let Some(code) = state.code.clone() {
                                code.update(cx, |v, cx| v.set_value("", window, cx));
                            }
                            this.sync(cx);
                        });
                    })
            })
        });
    }

    fn legacy_peer(&self, profile: &str, peer: &str) -> Option<bool> {
        let network = self
            .snapshot
            .mesh
            .networks
            .iter()
            .find(|n| n.profile_id == profile && n.phase == MeshPhase::Connected)?;
        let hello = network
            .peers
            .iter()
            .find(|p| p.id == peer && p.online)?
            .xrose
            .as_ref()?;
        Some(public_share_advertised(
            hello.open_share,
            hello.trust_version,
        ))
    }

    fn receive_controls(
        &self,
        state: &Entity<Receipt>,
        code: &Entity<InputState>,
        busy: bool,
        p: &Palette,
        cx: &Context<Self>,
    ) -> (Div, Div) {
        let lang = self.lang();
        let receipt = state.read(cx);
        let available = self.legacy_peer(&receipt.profile, &receipt.peer);
        let public = available == Some(true);
        let body = div().flex().flex_col().gap_2()
            .child(dialog_field_with_desc(p, tr(lang, "共享码", "Sharing code"),
                tr(lang, "输入对方提供的有效临时共享码。此操作不会配对。", "Enter the sender’s temporary code. This does not pair devices."),
                code, FieldWidth::Medium))
            .when(public, |d| d.child(div().text_sm().text_color(p.warn_text).child(tr(lang,
                "旧版设备正在公开共享，设备身份未经核验。仅在信任来源时选择接收公开共享。",
                "This older device advertises a public share. Its identity is unverified. Receive the public share only if you trust the source."))))
            .when(available.is_none(), |d| d.child(div().text_sm().text_color(p.warn_text).child(tr(lang,
                "设备当前不可用，请确认网络已连接且对端在线。",
                "Device unavailable. Check the network and the peer’s connection."))));
        let by_code = state.clone();
        let open = state.clone();
        let actions = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .justify_end()
            .child(
                Button::new("mesh-cancel-temp")
                    .label(tr(lang, "取消", "Cancel"))
                    .disabled(busy)
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .when(public, |d| {
                d.child(
                    Button::new("mesh-open-share-receive")
                        .disabled(busy)
                        .label(tr(
                            lang,
                            "接收未核验的公开共享",
                            "Receive unverified public share",
                        ))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.fetch_temporary(&open, true, window, cx)
                        })),
                )
            })
            .child(
                Button::new("mesh-code-receive")
                    .primary()
                    .loading(busy)
                    .disabled(busy || available.is_none())
                    .label(tr(lang, "凭码接收并预览", "Preview with code"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.fetch_temporary(&by_code, false, window, cx)
                    })),
            );
        (body, actions)
    }

    fn fetch_temporary(
        &mut self,
        state: &Entity<Receipt>,
        public: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !foreground(window) {
            return;
        }
        self.refresh_snapshot();
        if self.snapshot.mesh.sync.review.is_some()
            || self.snapshot.busy.contains(&xrose_core::OpKind::MeshSync)
        {
            return;
        }
        let receipt = state.read(cx);
        let profile = receipt.profile.clone();
        let peer = receipt.peer.clone();
        let Some(code) = receipt.code.clone() else {
            return;
        };
        let available = self.legacy_peer(&profile, &peer);
        if public && available == Some(true) {
            self.service.receive_open_mesh_data(profile, peer);
        } else if !public && available.is_some() {
            let value = code.read(cx).value().to_string();
            if value.trim().is_empty() {
                self.service.toast(
                    ToastLevel::Warning,
                    self.tr("请输入共享码。", "Enter a sharing code."),
                );
                self.sync(cx);
                return;
            }
            self.service.receive_mesh_data(profile, peer, value);
        } else {
            self.service.toast(
                ToastLevel::Warning,
                self.tr(
                    "共享状态已变化，请重新核对。",
                    "Sharing changed. Check again.",
                ),
            );
            self.sync(cx);
            return;
        }
        state.update(cx, |s, _| s.requested = true);
        code.update(cx, |v, cx| v.set_value("", window, cx));
        self.sync(cx);
    }

    fn sync_review(
        &self,
        picker: &Entity<Picker>,
        id: &str,
        rows: &[ReviewRow],
        busy: bool,
        p: &Palette,
        cx: &Context<Self>,
    ) -> (Div, Div) {
        let lang = self.lang();
        let ui = picker.read(cx);
        let missing = missing_review_keys(rows, &ui.explicit);
        let target = self
            .snapshot
            .profiles
            .iter()
            .find(|profile| self.snapshot.active_profile.as_ref() == Some(&profile.id))
            .map(|profile| display_label(&profile.name, false))
            .unwrap_or_else(|| "—".into());
        let mut card = div().flex().flex_col().gap_2().child(section_title(p,format!("{} · {target}",tr(lang,"本机目标配置档","Local destination profile")),
            tr(lang,"仅预选新增项目。勾选冲突项将覆盖本机内容，已相同的依赖无需勾选。",
                "Only new items are preselected. Selecting a conflict replaces local data. Identical dependencies need no action.")));
        let pages = rows.len().div_ceil(PAGE).max(1);
        let page = ui.page.min(pages - 1);
        let names: BTreeMap<_, _> = rows
            .iter()
            .map(|r| (r.key.as_str(), r.name.as_str()))
            .collect();
        for (index, row) in rows.iter().enumerate().skip(page * PAGE).take(PAGE) {
            let status = match row.difference {
                Difference::New => tr(lang, "新增", "New"),
                Difference::Conflict => tr(lang, "冲突 · 覆盖本机", "Conflict · Replace local"),
                Difference::Identical => tr(lang, "相同", "Identical"),
            };
            let checkbox = item_toggle(
                picker,
                index,
                row.key.clone(),
                item_label(lang, row.category, &row.key, &row.name),
                ui.explicit.contains(&row.key),
                busy || row.difference == Difference::Identical,
                cx,
            );
            card = card.child(
                item_card(p, checkbox, Some(status), row.sensitive, lang)
                    .when(missing.contains(&row.key), |d| {
                        d.child(div().text_xs().text_color(p.warn_text).child(tr(
                            lang,
                            "所选项目需要此依赖",
                            "Required by the selection",
                        )))
                    })
                    .when(
                        !row.dependencies.is_empty() || !row.references.is_empty(),
                        |d| {
                            d.child(item_details(
                                lang,
                                p,
                                &row.dependencies,
                                &names,
                                &row.references,
                            ))
                        },
                    ),
            );
        }
        if pages > 1 {
            card = card.child(pager(picker, page, pages, lang, cx));
        }
        if !missing.is_empty() {
            card = card.child(div().text_sm().text_color(p.warn_text).child(tr(lang,
                "所选项目缺少依赖，请勾选对应项或取消选择依赖它的项目。冲突不会自动覆盖。",
                "Select the required items or deselect their dependents. Conflicts are never replaced automatically.")));
        }
        let keys = ui.explicit.clone();
        let id = id.to_owned();
        let cancel_id = id.clone();
        let actions = div()
            .flex()
            .gap_2()
            .justify_end()
            .items_center()
            .child(
                Button::new("mesh-cancel-preview")
                    .disabled(busy)
                    .label(tr(lang, "取消", "Cancel"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.service.cancel_mesh_review(&cancel_id);
                        this.sync(cx);
                        window.close_dialog(cx);
                    })),
            )
            .child(
                Button::new("mesh-merge")
                    .primary()
                    .loading(busy)
                    .disabled(busy || keys.is_empty() || !missing.is_empty())
                    .label(format!(
                        "{} ({})",
                        tr(lang, "合并所选项目", "Merge selected"),
                        keys.len()
                    ))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if !foreground(window) {
                            return;
                        }
                        this.refresh_snapshot();
                        if this.snapshot.mesh.sync.review.as_ref().is_some_and(|r| {
                            r.id == id && missing_review_keys(&r.rows, &keys).is_empty()
                        }) {
                            this.service.merge_mesh_data(id.clone(), keys.clone());
                        }
                        this.sync(cx);
                    })),
            );
        (card, actions)
    }
}

#[cfg(test)]
mod tests {
    use super::{display_label, missing_review_keys, public_share_advertised};
    use std::collections::BTreeSet;
    use xrose_core::mesh::sync::data::{Category, Difference, ReviewRow};

    #[test]
    fn conflicts_never_become_implicit_merge_choices() {
        let mut rows = vec![
            ReviewRow {
                key: "rule:example".into(),
                category: Category::Rules,
                name: "Example".into(),
                difference: Difference::New,
                sensitive: false,
                dependencies: vec!["set:sample".into()],
                references: vec![],
            },
            ReviewRow {
                key: "set:sample".into(),
                category: Category::Rules,
                name: "Sample".into(),
                difference: Difference::Conflict,
                sensitive: false,
                dependencies: vec![],
                references: vec![],
            },
        ];
        let selected = BTreeSet::from(["rule:example".into()]);
        assert_eq!(
            missing_review_keys(&rows, &selected),
            BTreeSet::from(["set:sample".into()])
        );
        let both = BTreeSet::from(["rule:example".into(), "set:sample".into()]);
        assert!(missing_review_keys(&rows, &both).is_empty());
        rows[1].difference = Difference::Identical;
        assert!(missing_review_keys(&rows, &selected).is_empty());
        assert!(!missing_review_keys(&rows[..1], &selected).is_empty());
    }

    #[test]
    fn unverified_public_receipt_requires_an_older_explicit_advertisement() {
        assert!(!public_share_advertised(false, 0));
        assert!(!public_share_advertised(false, 1));
        assert!(!public_share_advertised(true, 1));
        assert!(public_share_advertised(true, 0));
    }

    #[test]
    fn labels_are_bounded_single_line_and_private_when_masked() {
        assert_eq!(display_label("Example", true), "•••");
        assert_eq!(display_label("A\u{202e}B\nC", false), "ABC");
        assert_eq!(display_label("Example://placeholder", false), "•••");
        assert_eq!(display_label(&"a".repeat(200), false).chars().count(), 160);
    }
}
