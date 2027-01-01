use gpui_base::Selectable;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonRounded, ButtonVariants};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme, Icon, Sizable, WindowExt};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use xrose_core::model::{
    DomainStrategy, Matchers, Network, RouteAction, RouteActionKind, RoutePreset, RouteRule,
};

use super::menus::{self, MenuTarget};
use super::route_drag::{self, RouteDrag};
use super::theme::palette;
use super::widgets::*;
use super::{AppView, MatcherCategory, MatcherKind};
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu};
use gpui_kit::component::tooltip::Tooltip;

impl AppView {
    pub(super) fn open_rule_set_source_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.lang();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://rules.example/{tag}.srs")
                .default_value(self.snapshot.model.routing.custom_rule_set_template.clone())
        });
        let error = cx.new(|_| None::<String>);
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let p = palette(cx);
            let tr = |zh, en| super::tr(lang, zh, en);
            let form = div().flex().flex_col().gap_2().pb_1().child(
                dialog_field_with_desc(
                    &p,
                    tr("规则源地址", "Source URL or dir"),
                    tr(
                        "目录下按 {tag}.srs 下载。模板可使用 {tag}（geoip-cn）、{kind}（geoip）和 {name}（cn）。单独指定地址的规则集保留原来源。",
                        "A directory serves {tag}.srs. Templates accept {tag} (geoip-cn), {kind} (geoip), and {name} (cn). Individually configured URLs are kept.",
                    ),
                    &input,
                    FieldWidth::Full,
                ),
            );
            let dialog_error = error.read(cx).clone();
            let (input, error, view) = (input.clone(), error.clone(), view.clone());
            let focus = input.read(cx).focus_handle(cx);
            super::dialogs::settings_dialog(
                dialog,
                tr("自定义规则源", "Custom rule set source"),
                form,
                &p,
                window,
            )
            .overlay_closable(false)
            .footer(super::dialogs::dialog_footer(
                &p,
                dialog_error,
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("rule-set-source-cancel")
                            .label(tr("取消", "Cancel"))
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    )
                    .child(
                        Button::new("rule-set-source-save")
                            .primary()
                            .label(tr("保存并使用", "Save and use"))
                            .on_click(move |_, w, cx| {
                                focus.dispatch_action(
                                    &gpui_kit::component::dialog::Confirm { secondary: false },
                                    w,
                                    cx,
                                );
                            }),
                    ),
            ))
            .on_ok(move |_, _, cx| {
                view.update(cx, |this, cx| {
                    let value = input.read(cx).value();
                    let result = xrose_core::model::route::rule_set_source_template(&value)
                        .map_err(|_| {
                            this.tr(
                                "请输入有效的 HTTP(S) 目录地址或模板。变量仅可用于路径，地址不能包含认证信息、查询参数或片段。",
                                "Enter a valid HTTP(S) directory or template. Use placeholders only in the path and omit credentials, query strings, and fragments.",
                            )
                            .to_string()
                        })
                        .and_then(|template| {
                            this.service
                                .set_rule_set_source(
                                    xrose_core::model::RuleSetSource::Custom,
                                    Some(&template),
                                )
                                .map_err(|e| e.to_string())
                        });
                    match result {
                        Ok(()) => {
                            this.sync(cx);
                            true
                        }
                        Err(e) => {
                            error.update(cx, |error, cx| {
                                *error = Some(e);
                                cx.notify();
                            });
                            cx.notify();
                            false
                        }
                    }
                })
                .unwrap_or(false)
            })
        });
    }

    pub(super) fn open_rule_group_dialog(
        &self,
        group_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group) = self
            .snapshot
            .model
            .routing
            .rule_groups
            .iter()
            .find(|group| group.id == group_id)
        else {
            return;
        };
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(self.tr("分组名称", "Group name"))
                .default_value(group.name.clone())
        });
        let error = cx.new(|_| None::<SharedString>);
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _window, cx| {
            let Some(view) = view.upgrade() else {
                return dialog;
            };
            view.update(cx, |this, cx| {
                let p = palette(cx);
                let input = name.clone();
                let input_focus = name.read(cx).focus_handle(cx);
                let failure = error.clone();
                let editing_id = group_id.clone();
                let save_view = cx.entity().downgrade();
                let dialog_error = error.read(cx).as_ref().map(ToString::to_string);
                super::dialogs::dialog_shell(
                    dialog,
                    this.tr("重命名分组", "Rename group"),
                    super::theme::DIALOG_WIDTH,
                    &p,
                )
                .overlay_closable(false)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .pb_1()
                        .child(
                            div()
                                .text_sm()
                                .text_color(p.muted_fg)
                                .child(this.tr("分组名称", "Group name")),
                        )
                        .child(Input::new(&name)),
                )
                .footer(super::dialogs::dialog_footer(
                    &p,
                    dialog_error,
                    div()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("cancel-rule-group")
                                .label(this.tr("取消", "Cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("save-rule-group")
                                .primary()
                                .label(this.tr("保存", "Save"))
                                .on_click(move |_, window, cx| {
                                    input_focus.dispatch_action(
                                        &gpui_kit::component::dialog::Confirm { secondary: false },
                                        window,
                                        cx,
                                    );
                                }),
                        ),
                ))
                .on_ok(move |_, _, cx| {
                    save_view
                        .update(cx, |this, cx| {
                            let value = input.read(cx).value().to_string();
                            let Ok(trimmed) = non_empty_group_name(&value, this.lang()) else {
                                let message = this.tr("请填写分组名称", "Enter a group name");
                                failure.update(cx, |error, cx| {
                                    *error = Some(message);
                                    cx.notify();
                                });
                                cx.notify();
                                return false;
                            };
                            match this.service.save_rule_group(Some(&editing_id), trimmed) {
                                Ok(_) => {
                                    this.route_drag_epoch += 1;
                                    this.sync(cx);
                                    true
                                }
                                Err(err) => {
                                    failure.update(cx, |error, cx| {
                                        *error = Some(SharedString::from(err.to_string()));
                                        cx.notify();
                                    });
                                    cx.notify();
                                    false
                                }
                            }
                        })
                        .unwrap_or(false)
                })
            })
        });
    }

    pub(super) fn open_inline_rule_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rule_group_inline_open = true;
        self.rule_group_inline_error = None;
        self.rule_group_name_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.rule_group_name_input
            .focus_handle(cx)
            .focus(window, cx);
        cx.notify();
    }

    pub(super) fn cancel_inline_rule_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.rule_group_inline_open = false;
        self.rule_group_inline_error = None;
        self.rule_group_name_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        cx.notify();
    }

    pub(super) fn submit_inline_rule_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.rule_group_name_input.read(cx).value().to_string();
        let trimmed = match non_empty_group_name(&value, self.lang()) {
            Ok(trimmed) => trimmed,
            Err(message) => {
                self.rule_group_inline_error = Some(message);
                self.rule_group_name_input
                    .focus_handle(cx)
                    .focus(window, cx);
                cx.notify();
                return;
            }
        };
        match self.service.save_rule_group(None, trimmed) {
            Ok(id) => {
                self.rule_group_inline_open = false;
                self.rule_group_inline_error = None;
                self.rule_group_name_input.update(cx, |input, cx| {
                    input.set_value("", window, cx);
                });
                self.route_drag_epoch += 1;
                self.rule_show_all = false;
                self.rule_group_id = Some(id);
                self.sync(cx);
            }
            Err(err) => {
                self.rule_group_inline_error = Some(SharedString::from(err.to_string()));
                self.rule_group_name_input
                    .focus_handle(cx)
                    .focus(window, cx);
                cx.notify();
            }
        }
    }

    pub(crate) fn page_routing(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        let lang = self.lang();
        let model = self.snapshot.model.clone();
        let rule_sets = self.snapshot.rule_sets();
        let rule_set_updates: std::collections::BTreeMap<_, _> = self
            .snapshot
            .rule_set_updates
            .iter()
            .map(|update| (update.tag.as_str(), update))
            .collect();

        let mut body = div()
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .child(self.route_strategy_card(&model, &p, lang, cx))
            .child(self.route_rules_card(&model, &p, lang, window, cx))
            .child(self.route_rule_sets_card(&rule_sets, &rule_set_updates, &p, cx));

        if let Some(validation) = &self.snapshot.validation {
            if !validation.ok || !self.snapshot.compiled_warnings.is_empty() {
                body = body.child(
                    card(&p)
                        .border_color(if validation.ok { p.warning } else { p.danger })
                        .child(section_title(
                            &p,
                            self.tr("编译与校验", "Compile & validation"),
                            validation.summary(),
                        ))
                        .children(validation.issues.iter().map(|issue| {
                            div()
                                .text_xs()
                                .text_color(p.danger)
                                .child(match issue.line {
                                    Some(line) => format!(
                                        "{} {line}{}{}",
                                        self.tr("第", "Line"),
                                        self.tr(" 行：", ": "),
                                        issue.message
                                    ),
                                    None => issue.message.clone(),
                                })
                        }))
                        .children(self.snapshot.compiled_warnings.iter().map(|warning| {
                            div().text_xs().text_color(p.warning).child(warning.clone())
                        })),
                );
            }
        }

        body
    }

    pub(crate) fn allows_rule_drop(&self, group: Option<&str>, cx: &gpui_kit::App) -> bool {
        if !self.rule_search.read(cx).value().trim().is_empty() {
            return false;
        }
        let groups = &self.snapshot.model.routing.rule_groups;
        if groups.is_empty() {
            return group.is_none();
        }
        if self.rule_show_all {
            return true;
        }
        let selected_id = groups
            .iter()
            .find(|g| Some(&g.id) == self.rule_group_id.as_ref())
            .map(|g| g.id.as_str());
        selected_id == group
    }

    fn route_strategy_card(
        &self,
        model: &xrose_core::model::AppModel,
        p: &super::theme::Palette,
        lang: xrose_core::settings::Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let routing = &model.routing;
        card(p)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(section_title(
                        p,
                        self.tr("路由模板", "Routing presets"),
                        self.tr(
                            "选择预设分流模式，或配置自定义分流规则",
                            "Select a routing preset or configure custom rules",
                        ),
                    )),
            )
            .when(model.work_mode == xrose_core::model::WorkMode::Mesh, |card| {
                card.child(div().text_sm().text_color(p.muted_fg).child(self.tr(
                    "组网模式下，本地代理分流已暂停。规则会保留，切回代理模式后生效。",
                    "Local proxy routing is paused in Mesh mode. Saved rules apply when you return to Proxy mode.",
                )))
            })
            .child(
                ChoiceGroup::new(
                    "route-preset",
                    RoutePreset::all()
                        .iter()
                        .map(|preset| self.route_preset_label(*preset))
                        .collect(),
                    RoutePreset::all()
                        .iter()
                        .position(|preset| *preset == routing.preset)
                        .unwrap_or(0),
                )
                .cards()
                .full_width()
                .tooltips(
                    RoutePreset::all()
                        .iter()
                        .map(|preset| route_preset_description(*preset, lang))
                        .collect(),
                )
                .on_change(cx.listener(|this, index, _, cx| {
                    this.service.set_route_preset(RoutePreset::all()[*index]);
                    this.sync(cx);
                })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.muted_fg)
                            .child(self.tr("域名策略", "Domain strategy")),
                    )
                    .child(
                        ChoiceGroup::new(
                            "domain-strategy",
                            vec![
                                self.tr("保持域名", "Keep domain"),
                                self.tr("优先 IPv4", "Prefer IPv4"),
                                self.tr("仅 IPv4", "IPv4 only"),
                                self.tr("优先 IPv6", "Prefer IPv6"),
                                self.tr("未匹配时解析", "Resolve if unmatched"),
                            ],
                            [
                                DomainStrategy::AsIs,
                                DomainStrategy::PreferIpv4,
                                DomainStrategy::Ipv4Only,
                                DomainStrategy::PreferIpv6,
                                DomainStrategy::IpIfNonMatch,
                            ]
                            .iter()
                            .position(|v| *v == routing.domain_strategy)
                            .unwrap_or(0),
                        )
                        .small()
                        .no_wrap()
                        .on_change(cx.listener(|this, index, _, cx| {
                            this.service.set_domain_strategy(
                                [
                                    DomainStrategy::AsIs,
                                    DomainStrategy::PreferIpv4,
                                    DomainStrategy::Ipv4Only,
                                    DomainStrategy::PreferIpv6,
                                    DomainStrategy::IpIfNonMatch,
                                ][*index],
                            );
                            this.sync(cx);
                        })),
                    ),
            )
    }

    fn route_rules_card(
        &self,
        model: &xrose_core::model::AppModel,
        p: &super::theme::Palette,
        lang: xrose_core::settings::Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let routing = &model.routing;
        let showing_all = self.rule_show_all;
        let selected_group = if showing_all {
            None
        } else {
            routing
                .rule_groups
                .iter()
                .find(|g| Some(&g.id) == self.rule_group_id.as_ref())
        };
        let enabled_rules = routing
            .rule_groups
            .iter()
            .filter(|g| g.enabled)
            .flat_map(|g| &g.rules)
            .filter(|r| r.enabled)
            .count()
            + routing.rules.iter().filter(|r| r.enabled).count();
        let search_query = self.rule_search.read(cx).value().to_string();
        let is_searching = !search_query.trim().is_empty();
        let rules_menu_busy = self
            .snapshot
            .busy
            .iter()
            .any(|b| b == "route-file" || b == "validate");
        let target_group_id = selected_group.map(|g| g.id.clone());

        struct RuleRowEntry<'a> {
            rule: &'a RouteRule,
            group: Option<(&'a str, &'a str, bool)>,
        }
        let mut entries: Vec<RuleRowEntry<'_>> = if showing_all {
            routing
                .rule_groups
                .iter()
                .flat_map(|group| {
                    group.rules.iter().map(move |rule| RuleRowEntry {
                        rule,
                        group: Some((group.id.as_str(), group.name.as_str(), group.enabled)),
                    })
                })
                .chain(
                    routing
                        .rules
                        .iter()
                        .map(|rule| RuleRowEntry { rule, group: None }),
                )
                .collect()
        } else if let Some(group) = selected_group {
            group
                .rules
                .iter()
                .map(|rule| RuleRowEntry {
                    rule,
                    group: Some((group.id.as_str(), group.name.as_str(), group.enabled)),
                })
                .collect()
        } else {
            routing
                .rules
                .iter()
                .map(|rule| RuleRowEntry { rule, group: None })
                .collect()
        };
        if is_searching {
            entries.retain(|entry| {
                let outbound_label = self.rule_outbound_display(model, &entry.rule.action);
                rule_matches_search(
                    entry.rule,
                    &search_query,
                    entry.group.map(|(_, name, _)| name),
                    outbound_label.as_deref(),
                )
            });
        }

        let rule_form_sample =
            self.expand_motion
                .sample("routing-rule-form", self.show_rule_form, window, cx);
        let mut section = card(p)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .flex_wrap()
                            .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.fg)
                                            .child(self.tr("路由规则", "Rules")),
                                    )
                                    .child(pill(
                                        format!(
                                            "{enabled_rules} {}",
                                            self.tr("条生效", "active")
                                        ),
                                        p.primary,
                                        p.accent,
                                    )),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(p.muted_fg)
                                    .child(self.tr(
                                        "按分组顺序匹配，再匹配未分组与预设规则，命中即停",
                                        "Groups are checked in order, then ungrouped and preset rules. The first match wins.",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .flex_wrap()
                            .ml_auto()
                            .gap_2()
                            .child(
                                more_button(
                                    "route-rules-actions",
                                    self.tr("更多操作", "More actions"),
                                    cx,
                                )
                                .loading(rules_menu_busy)
                                .dropdown_menu(menus::builder(
                                    cx.entity().downgrade(),
                                    MenuTarget::RoutingRules,
                                )),
                            )
                            .child(
                                Button::new("toggle-rule-form")
                                    .compact()
                                    .h(px(super::theme::CONTROL_HEIGHT))
                                    .when(!self.show_rule_form, |b| b.primary())
                                    .icon(if self.show_rule_form {
                                        IconName::X
                                    } else {
                                        IconName::Plus
                                    })
                                    .label(if self.show_rule_form {
                                        self.tr("收起面板", "Collapse")
                                    } else {
                                        self.tr("添加规则", "Add rule")
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if this.show_rule_form {
                                            this.show_rule_form = false;
                                            this.reset_rule_composer(window, cx);
                                        } else {
                                            this.reset_rule_composer(window, cx);
                                            this.show_rule_form = true;
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
                    .child(
                        div()
                            .pt_3()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(self.route_group_tabs(
                                routing,
                                showing_all,
                                selected_group.map(|g| g.id.as_str()),
                                p,
                                cx,
                            ))
                            .child(
                                div()
                                    .w(px(196.))
                                    .max_w_full()
                                    .child(
                                        Input::new(&self.rule_search)
                                            .small()
                                            .h(px(32.))
                                            .bg(p.bg)
                                            .border_color(p.border)
                                            .text_xs()
                                            .cleanable(true)
                                            .prefix(
                                                Icon::new(IconName::Search)
                                                    .size(px(13.))
                                                    .text_color(p.muted_fg),
                                            ),
                                    ),
                            ),
                    )
                    .when_some(
                        self.rule_group_inline_open
                            .then_some(self.rule_group_inline_error.clone())
                            .flatten(),
                        |d, message| {
                            d.child(
                                div()
                                    .pt_3()
                                    .text_xs()
                                    .text_color(p.danger_text)
                                    .child(message),
                            )
                        },
                    )
                    .when_some(self.snapshot.route_import.clone(), |d, (id, report)| {
                        d.child(div().pt_3().child(self.route_import_review(id, &report, cx)))
                    })
                    .when(rule_form_sample.mounted, |d| {
                        d.child(rule_form_sample.wrap(
                            "routing-rule-form-reveal",
                            div().pt_3().w_full().child(self.route_rule_composer(
                                model,
                                target_group_id.clone(),
                                p,
                                lang,
                                cx,
                            )),
                        ))
                    }),
            );

        if entries.is_empty() {
            let empty_msg = if is_searching {
                self.tr("没有匹配的规则", "No rules match your filter")
            } else if selected_group.is_some() {
                self.tr("此分组暂无规则", "No rules in this group")
            } else {
                self.tr("当前模板没有额外规则", "No extra rules in this preset")
            };
            section = section.child(empty_hint(p, empty_msg));
        } else {
            for entry in entries {
                section = section.child(self.route_rule_row(
                    model,
                    entry.rule,
                    entry.group,
                    showing_all,
                    !is_searching,
                    p,
                    cx,
                ));
            }
        }

        section
    }

    fn inline_rule_group_editor(
        &self,
        p: &super::theme::Palette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let input_border = if self.rule_group_inline_error.is_some() {
            p.danger
        } else {
            p.primary
        };
        div()
            .id("inline-rule-group")
            .flex()
            .items_center()
            .gap_0p5()
            .h(px(26.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key.as_str() == "escape" {
                    this.cancel_inline_rule_group(window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                div().w(px(140.)).h(px(26.)).child(
                    Input::new(&self.rule_group_name_input)
                        .small()
                        .h(px(26.))
                        .bg(p.panel)
                        .rounded(px(3.))
                        .border_color(input_border)
                        .text_xs()
                        .focus_bordered(false),
                ),
            )
            .child(
                icon_button(
                    "save-inline-rule-group",
                    IconName::Check,
                    self.tr("保存分组", "Save group"),
                    cx,
                )
                .w(px(24.))
                .h(px(24.))
                .rounded(ButtonRounded::Size(px(3.)))
                .custom(icon_button_style(p, true, cx))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.submit_inline_rule_group(window, cx);
                })),
            )
            .child(
                icon_button(
                    "cancel-inline-rule-group",
                    IconName::X,
                    self.tr("取消", "Cancel"),
                    cx,
                )
                .w(px(24.))
                .h(px(24.))
                .rounded(ButtonRounded::Size(px(3.)))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.cancel_inline_rule_group(window, cx);
                })),
            )
            .into_any_element()
    }

    fn route_group_tabs(
        &self,
        routing: &xrose_core::model::RoutingConfig,
        showing_all: bool,
        selected_group_id: Option<&str>,
        p: &super::theme::Palette,
        cx: &mut Context<Self>,
    ) -> SlidingTabTrack {
        let total_rules: usize = routing
            .rule_groups
            .iter()
            .map(|g| g.rules.len())
            .sum::<usize>()
            + routing.rules.len();
        let transparent = cx.theme().transparent;
        let tab_style = |active: bool, cx: &gpui_kit::App| {
            gpui_kit::component::button::ButtonCustomVariant::new(cx)
                .color(transparent)
                .foreground(if active { p.primary } else { p.muted_fg })
                .hover(if active {
                    transparent
                } else {
                    p.neutral_hover()
                })
                .active(if active {
                    transparent
                } else {
                    p.neutral_active()
                })
                .shadow(false)
        };
        let ungrouped_active = !showing_all && selected_group_id.is_none();

        let slots = route_group_tab_slots(routing.rule_groups.len(), self.rule_group_inline_open);
        let mut items: Vec<gpui_kit::AnyElement> = Vec::with_capacity(slots.len());
        let mut selected_item = None;

        for slot in slots {
            match slot {
                RouteGroupTabSlot::All => {
                    if showing_all {
                        selected_item = Some(items.len());
                    }
                    let all_variant = tab_style(showing_all, cx);
                    items.push(
                        Button::new("all-rules")
                            .role(Role::Tab)
                            .compact()
                            .h(px(26.))
                            .rounded(ButtonRounded::Size(px(3.)))
                            .custom(all_variant)
                            .selected(showing_all)
                            .when(showing_all, |b| b.font_weight(FontWeight::MEDIUM))
                            .border_1()
                            .border_color(transparent)
                            .label(format!("{} · {total_rules}", self.tr("全部", "All")))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.route_drag_epoch += 1;
                                this.rule_show_all = true;
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
                RouteGroupTabSlot::Divider => {
                    items.push(
                        div()
                            .w(px(1.))
                            .h(px(14.))
                            .mx_1()
                            .flex_shrink_0()
                            .bg(p.border)
                            .into_any_element(),
                    );
                }
                RouteGroupTabSlot::Custom(index) => {
                    let group = &routing.rule_groups[index];
                    let id = group.id.clone();
                    let name = group.name.clone();
                    let active = !showing_all && selected_group_id == Some(id.as_str());
                    if active {
                        selected_item = Some(items.len());
                    }
                    let menu_target = MenuTarget::Group(id.clone());
                    let tab_label = if group.enabled {
                        format!("{name} · {}", group.rules.len())
                    } else {
                        format!(
                            "{name} ({}) · {}",
                            self.tr("停用", "Off"),
                            group.rules.len()
                        )
                    };
                    let hover = p.neutral_hover();
                    let select_variant = gpui_kit::component::button::ButtonCustomVariant::new(cx)
                        .color(transparent)
                        .foreground(if active { p.primary } else { p.muted_fg })
                        .hover(transparent)
                        .active(transparent)
                        .shadow(false);
                    let tab = div()
                        .id(SharedString::from(format!("group-tab-{id}")))
                        .role(Role::Tab)
                        .flex()
                        .items_center()
                        .h(px(26.))
                        .pr_0p5()
                        .rounded(px(3.))
                        .border_1()
                        .border_color(transparent)
                        .when(!active, |d| d.hover(move |s| s.bg(hover)))
                        .when(!group.enabled && !active, |d| {
                            d.opacity(super::theme::DISABLED_OPACITY)
                        })
                        .child(route_drag::handle(
                            RouteDrag {
                                id: id.clone(),
                                name,
                                group: None,
                                groups: true,
                                epoch: self.route_drag_epoch,
                            },
                            cx.entity().downgrade(),
                        ))
                        .child(
                            Button::new(SharedString::from(format!("select-{id}")))
                                .compact()
                                .h(px(24.))
                                .custom(select_variant)
                                .when(active, |b| b.font_weight(FontWeight::MEDIUM))
                                .label(tab_label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.route_drag_epoch += 1;
                                    this.rule_show_all = false;
                                    this.rule_group_id = Some(id.clone());
                                    this.sync(cx);
                                })),
                        )
                        .child(
                            more_button(
                                SharedString::from(format!("group-menu-{}", group.id)),
                                self.tr("分组操作", "Group actions"),
                                cx,
                            )
                            .h(px(22.))
                            .w(px(22.))
                            .dropdown_menu(menus::builder(
                                cx.entity().downgrade(),
                                menu_target.clone(),
                            )),
                        );
                    items.push(
                        route_drag::target(tab, group.id.clone(), None, true, self, cx)
                            .context_menu(menus::builder(cx.entity().downgrade(), menu_target))
                            .into_any_element(),
                    );
                }
                RouteGroupTabSlot::InlineInput => {
                    items.push(self.inline_rule_group_editor(p, cx));
                }
                RouteGroupTabSlot::Ungrouped => {
                    if ungrouped_active {
                        selected_item = Some(items.len());
                    }
                    let ungrouped_variant = tab_style(ungrouped_active, cx);
                    items.push(
                        Button::new("ungrouped-rules")
                            .role(Role::Tab)
                            .compact()
                            .h(px(26.))
                            .rounded(ButtonRounded::Size(px(3.)))
                            .custom(ungrouped_variant)
                            .selected(ungrouped_active)
                            .when(ungrouped_active, |b| b.font_weight(FontWeight::MEDIUM))
                            .border_1()
                            .border_color(transparent)
                            .label(format!(
                                "{} · {}",
                                self.tr("未分组 / 预设", "Ungrouped / preset"),
                                routing.rules.len()
                            ))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.route_drag_epoch += 1;
                                this.rule_show_all = false;
                                this.rule_group_id = None;
                                this.sync(cx);
                            }))
                            .into_any_element(),
                    );
                }
                RouteGroupTabSlot::AddButton => {
                    items.push(
                        icon_button(
                            "create-rule-group",
                            IconName::Plus,
                            self.tr(
                                "添加分组：新分组排在已有自定义分组之后、「未分组 / 预设」之前，按分组顺序优先匹配",
                                "Add group: appended after custom groups and before ungrouped / preset rules; matched in group order",
                            ),
                            cx,
                        )
                        .w(px(26.))
                        .h(px(26.))
                        .rounded(ButtonRounded::Size(px(3.)))
                        .accessibility_label(self.tr("添加分组", "Add group"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_inline_rule_group(window, cx);
                        }))
                        .into_any_element(),
                    );
                }
            }
        }

        SlidingTabTrack::new("route-group-tabs", selected_item).children(items)
    }

    fn sync_active_matcher_to_draft(&mut self, cx: &gpui_kit::App) {
        if self.matcher_kind == MatcherKind::Network {
            return;
        }
        let raw = self.rule_value.read(cx).value().to_string();
        let values: Vec<String> = raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self.matcher_kind
            .write_to(&mut self.rule_draft_matchers, values);
    }

    fn switch_matcher_kind(
        &mut self,
        next: MatcherKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_active_matcher_to_draft(cx);
        self.matcher_kind = next;
        let placeholder = next.placeholder(self.lang());
        let text = if next == MatcherKind::Network {
            String::new()
        } else {
            next.read_from(&self.rule_draft_matchers)
        };
        self.rule_value.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
            input.set_value(text, window, cx);
        });
    }

    pub(super) fn mesh_exit_options(
        &self,
    ) -> Vec<(xrose_core::model::MeshExitTarget, String, bool)> {
        let suffixes = self.snapshot.mesh.magic_dns_suffixes();
        let mut options = Vec::new();
        for (profile, peer, address) in self.snapshot.mesh.exits() {
            let raw_name = if peer.name.is_empty() {
                profile.name.clone()
            } else {
                peer.name.clone()
            };
            let visible_name = if self.hide_ips {
                xrose_core::privacy::mask_magic_dns_name(&raw_name, &suffixes)
            } else {
                raw_name.clone()
            };
            let target = xrose_core::model::MeshExitTarget {
                profile_id: profile.id.clone(),
                peer_id: peer.id.clone(),
                provider: profile.provider,
                name: raw_name,
                address: address.to_string(),
                gateway_id: format!("mesh-exit-{}", profile.id),
            };
            let label = format!(
                "{visible_name} · {} · {}",
                profile.provider.label(),
                profile.name
            );
            options.push((target, label, peer.online));
        }
        for profile in &self.snapshot.mesh.profiles {
            if profile.advertise_exit_node || profile.exit_node.trim().is_empty() {
                continue;
            }
            if options.iter().any(|(target, _, _)| {
                target.profile_id == profile.id && target.address == profile.exit_node
            }) {
                continue;
            }
            let addr_label = if self.hide_ips {
                profile
                    .exit_node
                    .parse::<std::net::IpAddr>()
                    .map(xrose_core::privacy::mask_ip)
                    .unwrap_or_else(|_| "•••".into())
            } else {
                profile.exit_node.clone()
            };
            let target = xrose_core::model::MeshExitTarget {
                profile_id: profile.id.clone(),
                peer_id: String::new(),
                provider: profile.provider,
                name: format!("{} · {}", profile.name, profile.exit_node),
                address: profile.exit_node.clone(),
                gateway_id: format!("mesh-exit-{}", profile.id),
            };
            let label = format!(
                "{} · {} ({addr_label})",
                profile.name,
                profile.provider.label()
            );
            options.push((target, label, false));
        }
        options.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
        options
    }

    pub(super) fn default_mesh_exit(&self) -> Option<xrose_core::model::MeshExitTarget> {
        self.mesh_exit_options()
            .into_iter()
            .next()
            .map(|(target, _, _)| target)
    }

    pub(super) fn mesh_exit_dropdown_label(
        &self,
        selected: Option<&xrose_core::model::MeshExitTarget>,
    ) -> SharedString {
        let Some(target) = selected else {
            return self.tr("选择组网出口", "Select mesh exit");
        };
        let suffixes = self.snapshot.mesh.magic_dns_suffixes();
        let name = if self.hide_ips {
            xrose_core::privacy::mask_server_in_label(
                &target.name,
                &target.address,
                "•••",
                &suffixes,
            )
        } else {
            target.name.clone()
        };
        if let Some(profile) = self
            .snapshot
            .mesh
            .profiles
            .iter()
            .find(|p| p.id == target.profile_id)
        {
            if name.starts_with(&profile.name) {
                name.into()
            } else {
                format!("{name} · {}", profile.name).into()
            }
        } else {
            name.into()
        }
    }

    pub(super) fn reset_rule_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_rule = None;
        self.rule_draft_matchers = Matchers::default();
        self.matcher_kind = MatcherKind::Suffix;
        self.rule_action = RouteActionKind::Proxy;
        self.rule_outbound_group = None;
        self.rule_mesh_exit = None;
        let placeholder = self.matcher_kind.placeholder(self.lang());
        self.rule_name
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.rule_value.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
            input.set_value("", window, cx);
        });
    }

    pub(super) fn open_rule_editor(
        &mut self,
        rule_id: &str,
        group_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rule = match &group_id {
            Some(gid) => self
                .snapshot
                .model
                .routing
                .rule_groups
                .iter()
                .find(|g| &g.id == gid)
                .and_then(|g| g.rules.iter().find(|r| r.id == rule_id)),
            None => self
                .snapshot
                .model
                .routing
                .rules
                .iter()
                .find(|r| r.id == rule_id),
        }
        .cloned();
        let Some(rule) = rule else {
            return;
        };
        let primary = MatcherKind::primary_for(&rule.matchers);
        self.editing_rule = Some((rule.id.clone(), group_id));
        self.rule_draft_matchers = rule.matchers.clone();
        self.matcher_kind = primary;
        self.rule_action = rule.action.kind;
        self.rule_outbound_group = rule.action.group.clone();
        self.rule_mesh_exit = rule.action.mesh_exit.clone();
        let placeholder = primary.placeholder(self.lang());
        let initial_value = if primary == MatcherKind::Network {
            String::new()
        } else {
            primary.read_from(&self.rule_draft_matchers)
        };
        self.rule_name
            .update(cx, |input, cx| input.set_value(rule.name, window, cx));
        self.rule_value.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
            input.set_value(initial_value, window, cx);
        });
        self.show_rule_form = true;
        cx.notify();
    }

    fn route_rule_composer(
        &self,
        model: &xrose_core::model::AppModel,
        target_group_id: Option<String>,
        p: &super::theme::Palette,
        lang: xrose_core::settings::Language,
        cx: &mut Context<Self>,
    ) -> Div {
        let categories = MatcherCategory::all();
        let active_cat = self.matcher_kind.category();
        let cat_kinds = active_cat.kinds();
        let network_choices = [
            None,
            Some(Network::Tcp),
            Some(Network::Udp),
            Some(Network::TcpUdp),
        ];
        let other_active: Vec<MatcherKind> = MatcherKind::all()
            .into_iter()
            .filter(|k| *k != self.matcher_kind && k.has_value(&self.rule_draft_matchers))
            .collect();
        let action_kinds = [
            RouteActionKind::Proxy,
            RouteActionKind::Mesh,
            RouteActionKind::Direct,
            RouteActionKind::Block,
        ];
        let mono = cx.theme().mono_font_family.clone();
        let outbound_label = match &self.rule_outbound_group {
            Some(id) => model
                .group(id)
                .map(|group| self.outbound_group_label(group))
                .unwrap_or_else(|| self.tr("请重新选择", "Select again")),
            None => self.tr("默认出站组", "Default outbound group"),
        };
        let mesh_exit_label = self.mesh_exit_dropdown_label(self.rule_mesh_exit.as_ref());
        let has_mesh_exits = !self.mesh_exit_options().is_empty();
        let field_label = |text: SharedString| inline_field_label(p, text);

        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .rounded_md()
            .bg(p.row_bg())
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(field_label(self.tr("规则名称", "Name")))
                    .child(
                        div()
                            .w(px(280.))
                            .max_w_full()
                            .child(Input::new(&self.rule_name)),
                    )
                    .when(self.editing_rule.is_some(), |d| {
                        d.child(pill(
                            self.tr("编辑规则", "Editing rule"),
                            p.primary,
                            p.accent,
                        ))
                    }),
            )
            .child(
                div().flex().w_full().child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .w_full()
                        .max_w_full()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(field_label(self.tr("匹配维度", "Category")))
                                .child(
                                    ChoiceGroup::new(
                                        "rule-matcher-category",
                                        categories.iter().map(|cat| cat.label(lang)).collect(),
                                        categories.iter().position(|cat| *cat == active_cat),
                                    )
                                    .small()
                                    .on_change(cx.listener(
                                        move |this, index: &usize, window, cx| {
                                            this.sync_active_matcher_to_draft(cx);
                                            let cat = categories[*index];
                                            let next = cat
                                                .kinds()
                                                .iter()
                                                .copied()
                                                .find(|k| k.has_value(&this.rule_draft_matchers))
                                                .unwrap_or(cat.kinds()[0]);
                                            this.switch_matcher_kind(next, window, cx);
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(field_label(self.tr("细分子类", "Matcher")))
                                .child(
                                    ChoiceGroup::new(
                                        ("rule-matcher-kind", active_cat as usize),
                                        cat_kinds.iter().map(|kind| kind.label(lang)).collect(),
                                        cat_kinds
                                            .iter()
                                            .position(|kind| *kind == self.matcher_kind),
                                    )
                                    .small()
                                    .on_change(cx.listener(
                                        move |this, index: &usize, window, cx| {
                                            if let Some(&next) = cat_kinds.get(*index) {
                                                this.switch_matcher_kind(next, window, cx);
                                                cx.notify();
                                            }
                                        },
                                    )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .w_full()
                                .child(field_label(self.tr("匹配内容", "Pattern")))
                                .child(if self.matcher_kind == MatcherKind::Network {
                                    ChoiceGroup::new(
                                        "rule-network-choice",
                                        vec![
                                            self.tr("不限", "Any"),
                                            "TCP".into(),
                                            "UDP".into(),
                                            "TCP + UDP".into(),
                                        ],
                                        network_choices
                                            .iter()
                                            .position(|n| *n == self.rule_draft_matchers.network),
                                    )
                                    .small()
                                    .on_change(cx.listener(move |this, index: &usize, _, cx| {
                                        if let Some(&net) = network_choices.get(*index) {
                                            this.rule_draft_matchers.network = net;
                                            cx.notify();
                                        }
                                    }))
                                    .into_any_element()
                                } else {
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .child(
                                            Input::new(&self.rule_value).prefix(
                                                div()
                                                    .pr_2()
                                                    .border_r_1()
                                                    .border_color(p.border)
                                                    .text_xs()
                                                    .font_family(mono)
                                                    .text_color(p.muted_fg)
                                                    .child(self.matcher_kind.prefix()),
                                            ),
                                        )
                                        .into_any_element()
                                }),
                        )
                        .when(!other_active.is_empty(), |d| {
                            let summary = other_active
                                .iter()
                                .map(|k| k.label(lang).to_string())
                                .collect::<Vec<_>>()
                                .join("、");
                            let notice = if lang == xrose_core::settings::Language::Zh {
                                format!(
                                    "已保留其他 {} 个匹配条件（{}）",
                                    other_active.len(),
                                    summary
                                )
                            } else {
                                format!(
                                    "Keeping {} other condition(s): {}",
                                    other_active.len(),
                                    summary
                                )
                            };
                            let clear_targets = other_active.clone();
                            d.child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(super::theme::INLINE_LABEL_WIDTH))
                                            .flex_shrink_0(),
                                    )
                                    .child(div().text_xs().text_color(p.muted_fg).child(notice))
                                    .child(
                                        Button::new("clear-other-matchers")
                                            .compact()
                                            .ghost()
                                            .h(px(24.))
                                            .label(
                                                self.tr("清空其他条件", "Clear other conditions"),
                                            )
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                for kind in &clear_targets {
                                                    kind.write_to(
                                                        &mut this.rule_draft_matchers,
                                                        Vec::new(),
                                                    );
                                                }
                                                cx.notify();
                                            })),
                                    ),
                            )
                        }),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .pt_3()
                    .border_t_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(field_label(self.tr("执行动作", "Action")))
                            .child(
                                ChoiceGroup::new(
                                    "rule-action",
                                    vec![
                                        self.tr("代理", "Proxy"),
                                        self.tr("组网", "Mesh"),
                                        self.tr("直连", "Direct"),
                                        self.tr("阻止", "Block"),
                                    ],
                                    action_kinds
                                        .iter()
                                        .position(|kind| *kind == self.rule_action),
                                )
                                .small()
                                .on_change(cx.listener(
                                    move |this, index, _, cx| {
                                        this.rule_action = action_kinds[*index];
                                        if this.rule_action == RouteActionKind::Mesh
                                            && this.rule_mesh_exit.is_none()
                                        {
                                            this.rule_mesh_exit = this.default_mesh_exit();
                                        }
                                        cx.notify();
                                    },
                                )),
                            )
                            .when(self.rule_action == RouteActionKind::Proxy, |d| {
                                d.child(
                                    Button::new("rule-outbound-group")
                                        .compact()
                                        .h(px(super::theme::CONTROL_HEIGHT))
                                        .tooltip(outbound_label.clone())
                                        .child(prefixed_dropdown_content(
                                            self.tr("出站目标", "Outbound"),
                                            outbound_label.clone(),
                                            p,
                                        ))
                                        .dropdown_menu(menus::builder(
                                            cx.entity().downgrade(),
                                            MenuTarget::RuleOutbound,
                                        )),
                                )
                            })
                            .when(self.rule_action == RouteActionKind::Mesh, |d| {
                                d.child(
                                    Button::new("rule-mesh-exit")
                                        .compact()
                                        .h(px(super::theme::CONTROL_HEIGHT))
                                        .tooltip(mesh_exit_label.clone())
                                        .child(prefixed_dropdown_content(
                                            self.tr("组网出口", "Mesh exit"),
                                            mesh_exit_label.clone(),
                                            p,
                                        ))
                                        .dropdown_menu(menus::builder(
                                            cx.entity().downgrade(),
                                            MenuTarget::RuleMeshExit,
                                        )),
                                )
                                .when(!has_mesh_exits, |d| {
                                    d.child(div().text_xs().text_color(p.muted_fg).child(self.tr(
                                        "请先在「组网」页连接含出口设备的网络",
                                        "Connect a mesh with an exit node first",
                                    )))
                                })
                            })
                            .when(
                                matches!(
                                    self.rule_action,
                                    RouteActionKind::Direct | RouteActionKind::Block
                                ),
                                |d| {
                                    d.child(div().text_xs().text_color(p.muted_fg).child(
                                        match self.rule_action {
                                            RouteActionKind::Direct => self.tr(
                                                "不经代理，直接由本地网络发出",
                                                "Send directly without proxy",
                                            ),
                                            RouteActionKind::Block => self.tr(
                                                "直接拒绝或丢弃匹配连接",
                                                "Reject or drop matching connections",
                                            ),
                                            RouteActionKind::Proxy | RouteActionKind::Mesh => {
                                                unreachable!()
                                            }
                                        },
                                    ))
                                },
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                Button::new("cancel-rule-form")
                                    .compact()
                                    .ghost()
                                    .h(px(super::theme::CONTROL_HEIGHT))
                                    .label(self.tr("取消", "Cancel"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.show_rule_form = false;
                                        this.reset_rule_composer(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("save-rule")
                                    .compact()
                                    .h(px(super::theme::CONTROL_HEIGHT))
                                    .primary()
                                    .label(self.tr("保存规则", "Save rule"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.sync_active_matcher_to_draft(cx);
                                        if this.rule_draft_matchers.is_empty() {
                                            this.service.toast(
                                                xrose_core::service::ToastLevel::Warning,
                                                this.tr("请填写匹配值", "Enter a match value")
                                                    .to_string(),
                                            );
                                            return;
                                        }
                                        if !this.rule_draft_matchers.rule_sets.is_empty() {
                                            let known = this.snapshot.rule_sets();
                                            if this
                                                .rule_draft_matchers
                                                .rule_sets
                                                .iter()
                                                .any(|v| !known.iter().any(|s| &s.tag == v))
                                            {
                                                this.service.toast(
                                                    xrose_core::service::ToastLevel::Warning,
                                                    this.tr(
                                                        "请填写已列出的规则集标签",
                                                        "Enter a listed rule set tag",
                                                    )
                                                    .to_string(),
                                                );
                                                return;
                                            }
                                        }
                                        if this.rule_action == RouteActionKind::Mesh
                                            && this.rule_mesh_exit.is_none()
                                        {
                                            this.service.toast(
                                                xrose_core::service::ToastLevel::Warning,
                                                this.tr("请选择组网出口", "Select a mesh exit")
                                                    .to_string(),
                                            );
                                            return;
                                        }
                                        let name = this.rule_name.read(cx).value().to_string();
                                        let mut rule = RouteRule::new(
                                            if name.trim().is_empty() {
                                                this.tr("自定义规则", "Custom rule").to_string()
                                            } else {
                                                name
                                            },
                                            this.rule_draft_matchers.clone(),
                                            RouteAction {
                                                kind: this.rule_action,
                                                group: if this.rule_action == RouteActionKind::Proxy
                                                {
                                                    this.rule_outbound_group.clone()
                                                } else {
                                                    None
                                                },
                                                mesh_exit: if this.rule_action
                                                    == RouteActionKind::Mesh
                                                {
                                                    this.rule_mesh_exit.clone()
                                                } else {
                                                    None
                                                },
                                            },
                                        );
                                        let destination_group = if let Some((edit_id, edit_group)) =
                                            this.editing_rule.clone()
                                        {
                                            rule.id = edit_id.clone();
                                            let existing_enabled = match &edit_group {
                                                Some(gid) => this
                                                    .snapshot
                                                    .model
                                                    .routing
                                                    .rule_groups
                                                    .iter()
                                                    .find(|g| &g.id == gid)
                                                    .and_then(|g| {
                                                        g.rules.iter().find(|r| r.id == edit_id)
                                                    })
                                                    .map(|r| r.enabled),
                                                None => this
                                                    .snapshot
                                                    .model
                                                    .routing
                                                    .rules
                                                    .iter()
                                                    .find(|r| r.id == edit_id)
                                                    .map(|r| r.enabled),
                                            };
                                            if let Some(enabled) = existing_enabled {
                                                rule.enabled = enabled;
                                            }
                                            edit_group
                                        } else {
                                            target_group_id.clone()
                                        };
                                        if let Err(error) = this.service.upsert_rule_in_group(
                                            rule,
                                            destination_group.as_deref(),
                                        ) {
                                            this.service.toast(
                                                xrose_core::service::ToastLevel::Error,
                                                error.to_string(),
                                            );
                                            this.sync(cx);
                                            return;
                                        }
                                        this.reset_rule_composer(window, cx);
                                        this.show_rule_form = false;
                                        this.sync(cx);
                                    })),
                            ),
                    ),
            )
    }

    fn rule_outbound_display(
        &self,
        model: &xrose_core::model::AppModel,
        action: &RouteAction,
    ) -> Option<String> {
        match action.kind {
            RouteActionKind::Proxy => action
                .group
                .as_ref()
                .and_then(|id| model.group(id))
                .or_else(|| model.default_group_id().and_then(|id| model.group(&id)))
                .filter(|group| group.name != "代理" && !group.name.eq_ignore_ascii_case("proxy"))
                .map(|group| group.name.clone()),
            RouteActionKind::Mesh => action.mesh_exit.as_ref().map(|target| {
                let suffixes = self.snapshot.mesh.magic_dns_suffixes();
                if self.hide_ips {
                    xrose_core::privacy::mask_server_in_label(
                        &target.name,
                        &target.address,
                        "•••",
                        &suffixes,
                    )
                } else {
                    target.name.clone()
                }
            }),
            RouteActionKind::Direct | RouteActionKind::Block => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn route_rule_row(
        &self,
        model: &xrose_core::model::AppModel,
        rule: &RouteRule,
        group: Option<(&str, &str, bool)>,
        showing_all: bool,
        allow_reorder: bool,
        p: &super::theme::Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = rule.id.clone();
        let toggle_id = id.clone();
        let group_id = group.map(|(gid, _, _)| gid.to_string());
        let group_disabled = group.is_some_and(|(_, _, enabled)| !enabled);
        let menu_target = MenuTarget::Rule(id.clone(), group_id.clone());
        let summary = rule.matchers.summary().replace(',', ", ");
        let mono = cx.theme().mono_font_family.clone();
        let hover_bg = p.row_hover();
        let (fg, bg) = match rule.action.kind {
            RouteActionKind::Proxy => (p.primary, p.accent),
            RouteActionKind::Mesh => (p.info, p.info.opacity(super::theme::SEMANTIC_ALPHA)),
            RouteActionKind::Direct => (p.muted_fg, p.panel_alt),
            RouteActionKind::Block => (
                p.danger_text,
                p.danger.opacity(super::theme::SEMANTIC_ALPHA),
            ),
        };
        let action_label = match rule.action.kind {
            RouteActionKind::Direct => self.tr("直连", "Direct").to_string(),
            RouteActionKind::Block => self.tr("阻止", "Block").to_string(),
            RouteActionKind::Mesh => {
                let label = self.tr("组网", "Mesh");
                self.rule_outbound_display(model, &rule.action)
                    .filter(|name| !name.is_empty())
                    .map(|name| format!("{label} → {name}"))
                    .unwrap_or_else(|| label.to_string())
            }
            RouteActionKind::Proxy => {
                let label = self.tr("代理", "Proxy");
                self.rule_outbound_display(model, &rule.action)
                    .map(|name| format!("{label} → {name}"))
                    .unwrap_or_else(|| label.to_string())
            }
        };

        let row = div()
            .id(SharedString::from(format!("rule-{id}")))
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .w_full()
            .min_w(px(0.))
            .rounded_md()
            .bg(p.row_bg())
            .hover(move |s| s.bg(hover_bg))
            .when(allow_reorder, |d| {
                d.child(route_drag::handle(
                    RouteDrag {
                        id: id.clone(),
                        name: rule.name.clone(),
                        group: group_id.clone(),
                        groups: false,
                        epoch: self.route_drag_epoch,
                    },
                    cx.entity().downgrade(),
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .flex_1()
                    .min_w(px(0.))
                    .when(!rule.enabled || group_disabled, |d| {
                        d.opacity(super::theme::DISABLED_OPACITY)
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.fg)
                                    .truncate()
                                    .child(rule.name.clone()),
                            )
                            .when_some(
                                showing_all.then_some(group).flatten(),
                                |d, (_, group_name, _)| {
                                    d.child(pill(group_name.to_string(), p.muted_fg, p.panel_alt))
                                },
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("rule-summary-{id}")))
                            .text_xs()
                            .font_family(mono)
                            .text_color(p.muted_fg)
                            .truncate()
                            .child(summary.clone())
                            .tooltip(move |window, cx| {
                                Tooltip::new(summary.clone()).build(window, cx)
                            }),
                    ),
            )
            .child(pill(action_label, fg, bg))
            .child(
                more_button(
                    SharedString::from(format!("rule-menu-{id}")),
                    self.tr("规则操作", "Rule actions"),
                    cx,
                )
                .dropdown_menu(menus::builder(cx.entity().downgrade(), menu_target.clone())),
            )
            .child(
                toggle(
                    SharedString::from(format!("rule-enabled-{id}")),
                    "",
                    rule.enabled,
                )
                .accessibility_label(self.tr("启用规则", "Enable rule"))
                .tooltip(self.tr("启用此规则参与匹配", "Include this rule in matching"))
                .on_change(cx.listener(move |this, checked, _, cx| {
                    this.service.set_rule_enabled(&toggle_id, *checked);
                    this.sync(cx);
                })),
            );

        if allow_reorder {
            route_drag::target(row, id, group_id, false, self, cx)
                .context_menu(menus::builder(cx.entity().downgrade(), menu_target))
        } else {
            row.context_menu(menus::builder(cx.entity().downgrade(), menu_target))
        }
    }

    fn route_rule_sets_card(
        &self,
        rule_sets: &[xrose_core::model::RuleSet],
        rule_set_updates: &std::collections::BTreeMap<&str, &xrose_core::updates::RuleSetUpdate>,
        p: &super::theme::Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        card(p)
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(section_title(
                        p,
                        self.tr("规则集 / Geo 数据", "Rule sets / Geo data"),
                        self.tr(
                            "可在任意路由模式下更新内置模板、路由规则和 DNS 引用的规则集",
                            "Update rule sets for built-in presets, routing rules and DNS in any routing mode",
                        ),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .child(
                                more_button(
                                    "rule-set-sources",
                                    self.tr("切换规则源", "Change rule set source"),
                                    cx,
                                )
                                .dropdown_menu(menus::builder(
                                    cx.entity().downgrade(),
                                    MenuTarget::RuleSetSources,
                                )),
                            )
                            .child(
                                Button::new("sync-rulesets")
                                    .compact()
                                    .h(px(super::theme::CONTROL_HEIGHT))
                                    .label(self.tr("更新全部规则集", "Update all rule sets"))
                                    .loading(self.snapshot.busy.iter().any(|b| b == "rulesets"))
                                    .on_click(cx.listener(|this, _, _, _| {
                                        this.service.sync_rule_sets()
                                    })),
                            ),
                    ),
            )
            .children(rule_sets.iter().map(|set| {
                self.rule_set_row(set, rule_set_updates.get(set.tag.as_str()).copied(), p)
            }))
    }

    fn rule_set_row(
        &self,
        set: &xrose_core::model::RuleSet,
        update: Option<&xrose_core::updates::RuleSetUpdate>,
        p: &super::theme::Palette,
    ) -> Div {
        let timestamp = update
            .and_then(|u| u.updated_at)
            .and_then(|ts| chrono::DateTime::from_timestamp(ts, 0))
            .map(|dt| {
                dt.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            });
        let last_updated = match timestamp {
            Some(time) => format!("{} {time}", self.tr("最后更新", "Last updated")),
            None => self.tr("尚未更新", "Never updated").to_string(),
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded_md()
            .bg(p.row_bg())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(p.fg)
                            .truncate()
                            .child(set.tag.clone()),
                    )
                    .child(pill(set.format.as_str(), p.muted_fg, p.panel_alt)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(p.muted_fg)
                    .truncate()
                    .child(set.url.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .text_xs()
                    .child(div().text_color(p.muted_fg).child(last_updated))
                    .when_some(update, |row, update| {
                        let (label, color) = match update.status.as_str() {
                            "updated" => (
                                format!(
                                    "{} · {}",
                                    self.tr("已更新", "Updated"),
                                    xrose_core::util::format_bytes(update.bytes)
                                ),
                                p.ok_text,
                            ),
                            "not-modified" => {
                                (self.tr("已是最新", "Up to date").to_string(), p.muted_fg)
                            }
                            "failed" => (
                                format!(
                                    "{} · {}",
                                    self.tr("更新失败", "Update failed"),
                                    update.error.as_deref().unwrap_or_default()
                                ),
                                p.danger_text,
                            ),
                            _ => return row,
                        };
                        row.child(div().text_color(color).child(label))
                    }),
            )
    }
}

fn route_preset_description(
    preset: xrose_core::model::RoutePreset,
    lang: xrose_core::settings::Language,
) -> SharedString {
    use xrose_core::model::RoutePreset;
    let (zh, en) = match preset {
        RoutePreset::BypassMainland => (
            "拦截广告、直连中国大陆域名与 IP，境外网站默认代理",
            "Block ads, direct China Mainland domains & IPs, proxy foreign traffic",
        ),
        RoutePreset::GfwList => (
            "局域网与大陆直连，代理 GFWList 网站、拦截广告，其余流量直连",
            "Direct LAN and mainland traffic; proxy GFWList sites, block ads, and direct other traffic",
        ),
        RoutePreset::Global => (
            "局域网直连，其余流量按默认代理出站转发",
            "Direct LAN traffic; proxy all other traffic via the default outbound",
        ),
        RoutePreset::ProxyApps => (
            "局域网直连，仅代理指定应用，其余流量直连",
            "Direct LAN traffic; proxy specified apps and direct all other traffic",
        ),
        RoutePreset::Custom => (
            "保留自定义规则与分组，以局域网直连规则为起点配置分流",
            "Keep custom rules and groups; start from LAN direct rules",
        ),
    };
    crate::i18n::tr(lang, zh, en)
}

fn rule_matches_search(
    rule: &xrose_core::model::RouteRule,
    query: &str,
    group_name: Option<&str>,
    outbound_label: Option<&str>,
) -> bool {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return true;
    }
    let summary = rule.matchers.summary().to_lowercase();
    let action_terms = match rule.action.kind {
        xrose_core::model::RouteActionKind::Proxy => "proxy 代理",
        xrose_core::model::RouteActionKind::Mesh => "mesh 组网",
        xrose_core::model::RouteActionKind::Direct => "direct 直连",
        xrose_core::model::RouteActionKind::Block => "block 阻止",
    };
    rule.name.to_lowercase().contains(&q)
        || summary.contains(&q)
        || group_name.is_some_and(|name| name.to_lowercase().contains(&q))
        || outbound_label.is_some_and(|name| name.to_lowercase().contains(&q))
        || action_terms.contains(&q)
}

fn non_empty_group_name<'a>(
    value: &'a str,
    lang: xrose_core::settings::Language,
) -> Result<&'a str, SharedString> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        Err(crate::i18n::tr(
            lang,
            "请填写分组名称",
            "Enter a group name",
        ))
    } else {
        Ok(trimmed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RouteGroupTabSlot {
    All,
    Divider,
    Custom(usize),
    InlineInput,
    Ungrouped,
    AddButton,
}

fn route_group_tab_slots(group_count: usize, inline_open: bool) -> Vec<RouteGroupTabSlot> {
    let mut slots = Vec::with_capacity(group_count + 5);
    slots.push(RouteGroupTabSlot::All);
    slots.push(RouteGroupTabSlot::Divider);
    for index in 0..group_count {
        slots.push(RouteGroupTabSlot::Custom(index));
    }
    if inline_open {
        slots.push(RouteGroupTabSlot::InlineInput);
    }
    if group_count > 0 || inline_open {
        slots.push(RouteGroupTabSlot::Divider);
    }
    slots.push(RouteGroupTabSlot::Ungrouped);
    if !inline_open {
        slots.push(RouteGroupTabSlot::Divider);
        slots.push(RouteGroupTabSlot::AddButton);
    }
    slots
}

#[cfg(test)]
mod tests {
    use super::{
        MatcherCategory, MatcherKind, RouteGroupTabSlot, non_empty_group_name,
        route_group_tab_slots, route_preset_description, rule_matches_search,
    };
    use xrose_core::model::{Matchers, Network, RouteAction, RoutePreset, RouteRule};
    use xrose_core::settings::Language;

    #[test]
    fn group_name_validation_trims_and_rejects_blank() {
        assert!(non_empty_group_name("   ", Language::Zh).is_err());
        assert!(non_empty_group_name("", Language::En).is_err());
        assert_eq!(
            non_empty_group_name("  Streaming  ", Language::Zh),
            Ok("Streaming")
        );
    }

    #[test]
    fn group_tab_slots_place_inline_input_before_ungrouped_and_add_button_at_end() {
        assert_eq!(
            route_group_tab_slots(0, false),
            vec![
                RouteGroupTabSlot::All,
                RouteGroupTabSlot::Divider,
                RouteGroupTabSlot::Ungrouped,
                RouteGroupTabSlot::Divider,
                RouteGroupTabSlot::AddButton,
            ]
        );
        assert_eq!(
            route_group_tab_slots(2, false),
            vec![
                RouteGroupTabSlot::All,
                RouteGroupTabSlot::Divider,
                RouteGroupTabSlot::Custom(0),
                RouteGroupTabSlot::Custom(1),
                RouteGroupTabSlot::Divider,
                RouteGroupTabSlot::Ungrouped,
                RouteGroupTabSlot::Divider,
                RouteGroupTabSlot::AddButton,
            ]
        );
        assert_eq!(
            route_group_tab_slots(0, true),
            vec![
                RouteGroupTabSlot::All,
                RouteGroupTabSlot::Divider,
                RouteGroupTabSlot::InlineInput,
                RouteGroupTabSlot::Divider,
                RouteGroupTabSlot::Ungrouped,
            ]
        );
        assert_eq!(
            route_group_tab_slots(2, true),
            vec![
                RouteGroupTabSlot::All,
                RouteGroupTabSlot::Divider,
                RouteGroupTabSlot::Custom(0),
                RouteGroupTabSlot::Custom(1),
                RouteGroupTabSlot::InlineInput,
                RouteGroupTabSlot::Divider,
                RouteGroupTabSlot::Ungrouped,
            ]
        );
    }

    #[test]
    fn matcher_kind_prefixes_and_placeholders_cover_all_variants() {
        for kind in MatcherKind::all() {
            assert!(kind.prefix().ends_with(':'));
            for lang in [Language::Zh, Language::En] {
                assert!(!kind.label(lang).is_empty());
                assert!(!kind.placeholder(lang).is_empty());
            }
        }
    }

    #[test]
    fn matcher_categories_partition_all_sixteen_kinds() {
        let mut seen = Vec::new();
        for cat in MatcherCategory::all() {
            assert!(!cat.label(Language::Zh).is_empty());
            assert!(!cat.label(Language::En).is_empty());
            for &kind in cat.kinds() {
                assert_eq!(kind.category(), cat);
                assert!(!seen.contains(&kind), "duplicate kind {kind:?}");
                seen.push(kind);
            }
        }
        assert_eq!(seen.len(), MatcherKind::all().len());
        for kind in MatcherKind::all() {
            assert!(seen.contains(&kind));
        }
    }

    #[test]
    fn matcher_kind_roundtrips_all_dimensions_and_preserves_siblings() {
        let mut m = Matchers::default();
        assert_eq!(MatcherKind::primary_for(&m), MatcherKind::Suffix);

        for kind in MatcherKind::all() {
            let mut single = Matchers::default();
            let sample = match kind {
                MatcherKind::Network => vec!["udp".into()],
                MatcherKind::Port | MatcherKind::SourcePort => {
                    vec!["443".into(), "8000-8080".into()]
                }
                _ => vec!["alpha".into(), "beta".into()],
            };
            kind.write_to(&mut single, sample.clone());
            assert!(kind.has_value(&single));
            assert_eq!(MatcherKind::primary_for(&single), kind);
            assert_eq!(kind.read_from(&single), sample.join(", "));
            kind.write_to(&mut single, Vec::new());
            assert!(!kind.has_value(&single));
        }

        // Preserve unrelated matchers when editing a single dimension.
        m.domain_suffixes = vec!["example.com".into()];
        m.network = Some(Network::Tcp);
        m.inbound_tags = vec!["mixed-in".into()];
        MatcherKind::Process.write_to(&mut m, vec!["curl".into()]);
        assert_eq!(m.domain_suffixes, vec!["example.com"]);
        assert_eq!(m.network, Some(Network::Tcp));
        assert_eq!(m.inbound_tags, vec!["mixed-in"]);
        assert_eq!(m.process_names, vec!["curl"]);
    }

    #[test]
    fn preset_descriptions_are_non_empty_for_all_presets() {
        for preset in RoutePreset::all() {
            for lang in [Language::Zh, Language::En] {
                assert!(!route_preset_description(preset, lang).is_empty());
            }
        }
    }

    #[test]
    fn rule_search_matches_name_matcher_summary_group_and_action() {
        let mut matchers = Matchers::default();
        matchers.domain_suffixes = vec!["openai.com".into()];
        let rule = RouteRule::new("AI 访问", matchers, RouteAction::proxy_via("g-us"));

        assert!(rule_matches_search(
            &rule,
            "",
            Some("自定义"),
            Some("美国代理")
        ));
        assert!(rule_matches_search(
            &rule,
            "openai",
            Some("自定义"),
            Some("美国代理")
        ));
        assert!(rule_matches_search(&rule, "ai", None, None));
        assert!(rule_matches_search(
            &rule,
            "美国代理",
            None,
            Some("美国代理")
        ));
        assert!(rule_matches_search(&rule, "自定义", Some("自定义"), None));
        assert!(!rule_matches_search(
            &rule,
            "google",
            Some("自定义"),
            Some("美国代理")
        ));

        let mut mesh_matchers = Matchers::default();
        mesh_matchers.domain_suffixes = vec!["git.example.com".into()];
        let mesh_rule = RouteRule::new(
            "公司 Git",
            mesh_matchers,
            RouteAction::mesh_via(xrose_core::model::MeshExitTarget {
                profile_id: "11111111-1111-4111-8111-111111111111".into(),
                peer_id: "peer-1".into(),
                provider: xrose_core::mesh::MeshProvider::Tailscale,
                name: "office-pc".into(),
                address: "100.64.0.11".into(),
                gateway_id: "mesh-exit-11111111-1111-4111-8111-111111111111".into(),
            }),
        );
        assert!(rule_matches_search(
            &mesh_rule,
            "组网",
            None,
            Some("office-pc")
        ));
        assert!(rule_matches_search(
            &mesh_rule,
            "mesh",
            None,
            Some("office-pc")
        ));
        assert!(rule_matches_search(
            &mesh_rule,
            "office-pc",
            None,
            Some("office-pc")
        ));
    }
}
