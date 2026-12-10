use gpui_base::Disableable;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use xrose_core::dns::{self, DnsPreset};
use xrose_core::mesh::{MeshPhase, MeshSnapshot};
use xrose_core::model::dns::default_fakeip_filter;
use xrose_core::model::{DnsServer, DnsServerType, MeshDnsMode, WorkMode};
use xrose_core::settings::Language;

use super::AppView;
use super::menus::{self, MenuTarget};
use super::theme::palette;
use super::widgets::*;
use gpui_kit::component::menu::{ContextMenuExt, DropdownMenu};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Icon, Sizable, WindowExt};

fn visible_dns_servers(servers: &[DnsServer]) -> Vec<&DnsServer> {
    servers.iter().filter(|s| !s.is_fakeip()).collect()
}

fn dns_rules_summary(domains: &[String], lang: Language) -> String {
    if domains.is_empty() {
        super::tr(lang, "匹配所有域名", "All domains").to_string()
    } else {
        domains.join(", ")
    }
}

fn active_magic_dns_suffixes(mesh: &MeshSnapshot, privacy_mode: bool) -> Vec<String> {
    let mut suffixes: Vec<&str> = mesh
        .networks
        .iter()
        .filter(|n| n.phase == MeshPhase::Connected)
        .filter_map(|n| {
            let suffix = n.dns_suffix.as_deref()?;
            let address = n.dns_address.as_deref()?;
            (xrose_core::mesh::coexist::valid_suffix(suffix)
                && address
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback()))
            .then_some(suffix)
        })
        .collect();
    suffixes.sort_unstable();
    suffixes.dedup();
    suffixes
        .into_iter()
        .map(|suffix| {
            let pattern = format!("*.{suffix}");
            if privacy_mode {
                xrose_core::privacy::mask_magic_dns_suffix(&pattern)
            } else {
                pattern
            }
        })
        .collect()
}

fn mesh_magic_dns_notice(
    mesh: &MeshSnapshot,
    privacy_mode: bool,
    lang: Language,
) -> Option<String> {
    let suffixes = active_magic_dns_suffixes(mesh, privacy_mode);
    if suffixes.is_empty() {
        return None;
    }
    let list = suffixes.join(", ");
    Some(match lang {
        Language::Zh => format!(
            "组网 MagicDNS 已启用：{list} 的域名解析优先由组网处理，不经过 Fake-IP 与下方服务器，其余域名不受影响。"
        ),
        Language::En => format!(
            "Mesh MagicDNS is active: {list} queries are resolved by the mesh first, bypassing Fake-IP and the servers below; other domains are unaffected."
        ),
    })
}

impl AppView {
    pub(super) fn select_default_dns(&mut self, tag: &str, cx: &mut Context<Self>) {
        let dns = &self.snapshot.model.dns;
        if dns.final_server.as_deref() == Some(tag)
            || !dns
                .servers
                .iter()
                .any(|server| server.tag == tag && !server.is_fakeip())
        {
            return;
        }
        self.service.set_final_dns(tag);
        self.sync(cx);
    }

    pub(super) fn submit_fake_ip_filter_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw = self.fake_ip_filter_input.read(cx).value().to_string();
        match self.service.add_fake_ip_filter_entries(&raw) {
            Ok(added) => {
                self.fake_ip_filter_input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                if added == 0 {
                    self.service.toast(
                        xrose_core::service::ToastLevel::Info,
                        self.tr("域名已在过滤列表中", "Domain already in filter list")
                            .to_string(),
                    );
                }
                self.sync(cx);
            }
            Err(error) => {
                self.service
                    .toast(xrose_core::service::ToastLevel::Error, error.to_string());
                self.sync(cx);
            }
        }
    }

    pub(super) fn open_fake_ip_filter_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let lang = self.lang();
        let initial = self.snapshot.model.dns.fake_ip_filter.join("\n");
        let input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).rows(8);
            state.set_value(initial, window, cx);
            state
        });
        let error = cx.new(|_| None::<String>);
        let view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, window, cx| {
            let p = palette(cx);
            let tr = |zh, en| super::tr(lang, zh, en);
            let mono = cx.theme().mono_font_family.clone();
            let form = div()
                .flex()
                .flex_col()
                .gap_2()
                .pb_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(p.muted_fg)
                        .child(tr(
                            "每行或逗号分隔一条规则，# 或 ; 开头为注释。支持 *.lan、+.example.com、localhost、keyword:、regex:、geosite: 与 rule_set:。",
                            "One pattern per line or comma-separated (# or ; for comments). Supports *.lan, +.example.com, localhost, keyword:, regex:, geosite:, and rule_set:.",
                        )),
                )
                .child(div().font_family(mono).child(Textarea::new(&input).h(px(220.))));
            let dialog_error = error.read(cx).clone();
            let (reset_input, reset_error) = (input.clone(), error.clone());
            let (save_input, save_error, save_view) = (input.clone(), error.clone(), view.clone());
            let focus = input.read(cx).focus_handle(cx);
            super::dialogs::settings_dialog(
                dialog,
                tr("批量编辑 Fake-IP 过滤域名", "Edit Fake-IP filter domains"),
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
                    .items_center()
                    .justify_between()
                    .w_full()
                    .gap_2()
                    .child(
                        Button::new("fake-ip-filter-dialog-reset")
                            .ghost()
                            .label(tr("恢复默认", "Reset defaults"))
                            .on_click(move |_, window, cx| {
                                reset_input.update(cx, |state, cx| {
                                    state.set_value(
                                        default_fakeip_filter().join("\n"),
                                        window,
                                        cx,
                                    );
                                });
                                reset_error.update(cx, |err, cx| {
                                    *err = None;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("fake-ip-filter-dialog-cancel")
                                    .label(tr("取消", "Cancel"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .child(
                                Button::new("fake-ip-filter-dialog-save")
                                    .primary()
                                    .label(tr("保存", "Save"))
                                    .on_click(move |_, window, cx| {
                                        focus.dispatch_action(
                                            &gpui_kit::component::dialog::Confirm {
                                                secondary: false,
                                            },
                                            window,
                                            cx,
                                        );
                                    }),
                            ),
                    ),
            ))
            .on_ok(move |_, _, cx| {
                save_view
                    .update(cx, |this, cx| {
                        let raw = save_input.read(cx).value().to_string();
                        let result = dns::parse_fake_ip_filter_text(&raw)
                            .and_then(|list| this.service.set_fake_ip_filter(list))
                            .map_err(|err| err.to_string());
                        match result {
                            Ok(()) => {
                                this.sync(cx);
                                true
                            }
                            Err(err) => {
                                save_error.update(cx, |e, cx| {
                                    *e = Some(err);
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

    pub(crate) fn page_dns(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = palette(cx);
        let lang = self.lang();
        let model = self.snapshot.model.clone();
        let dns_config = model.dns.clone();
        let issues = dns::validate(&dns_config);
        let issues = if issues.is_empty() {
            self.service.dns_issues()
        } else {
            issues
        };
        let current_preset = self.snapshot.dns_preset();
        let final_tag = dns_config.final_server.clone().unwrap_or_default();
        let magic_dns_notice = mesh_magic_dns_notice(
            &self.snapshot.mesh,
            self.snapshot.settings.privacy_mode,
            lang,
        );

        let mut body = div().flex().flex_col().gap_4().w_full();

        let fake_ip_filter_sample =
            self.expand_motion
                .sample("dns-fakeip-filter", self.show_fake_ip_filter, window, cx);
        let default_filter = default_fakeip_filter();
        let is_default_filter = dns_config.fake_ip_filter == default_filter;
        let mono = cx.theme().mono_font_family.clone();

        body = body.child(
            card(&p)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(section_title(
                            &p,
                            self.tr("DNS 策略", "DNS policy"),
                            self.tr(
                                "配置域名解析服务器、分流规则、Fake-IP 与静态 Hosts",
                                "Configure DNS servers, split-routing rules, Fake-IP, and static Hosts",
                            ),
                        ))
                        .child(
                            toggle("dns-enabled", self.tr("启用 DNS", "Enable DNS"), dns_config.enabled)
                                .on_change(cx.listener(|this, checked, _, cx| {
                                    this.service.set_dns_enabled(*checked);
                                    this.sync(cx);
                                })),
                        ),
                )
                .when(model.work_mode == WorkMode::Mesh, |card| {
                    card.child(ChoiceGroup::new(
                        "mesh-dns-mode",
                        vec![self.tr("随出口", "Use exit DNS"), self.tr("自定义 DNS", "Custom DNS")],
                        if model.mesh_mode.dns == MeshDnsMode::Exit { 0 } else { 1 },
                    ).on_change(cx.listener(|this, index, _, cx| {
                        let mode = if *index == 0 { MeshDnsMode::Exit } else { MeshDnsMode::Custom };
                        if let Err(error) = this.service.set_mesh_dns_mode(mode) {
                            this.service.toast(xrose_core::service::ToastLevel::Error, error.to_string());
                        }
                        this.sync(cx);
                    })))
                    .child(div().text_sm().text_color(p.muted_fg).child(if model.mesh_mode.dns == MeshDnsMode::Exit {
                        self.tr("组网模式使用出口 DNS。以下自定义配置会保留，本地 Fake-IP 已暂停。", "Mesh mode uses exit DNS. Your custom settings are preserved; local Fake-IP is paused.")
                    } else {
                        self.tr("组网模式使用下方自定义 DNS，查询经组网出口发送。本地 Fake-IP 已暂停。", "Mesh mode uses the custom DNS below through the exit. Local Fake-IP is paused.")
                    }))
                })
                .when_some(magic_dns_notice, |card, notice| {
                    card.child(div().text_sm().text_color(p.muted_fg).child(notice))
                })
                .child({
                    let mut labels = vec![self.tr("分流 + Fake-IP", "Split + Fake-IP"), self.tr("分流 DNS", "Split DNS"), self.tr("加密 DNS", "Encrypted DNS"), self.tr("系统 DNS", "System DNS")];
                    if current_preset.is_none() { labels.push(self.tr("自定义", "Custom")); }
                    ChoiceGroup::new("dns-presets", labels, current_preset.and_then(|p| DnsPreset::all().iter().position(|v| *v == p)).unwrap_or(4)).cards()
                        .on_change(cx.listener(|this, index, _, cx| { if let Some(preset) = DnsPreset::all().get(*index) { this.service.set_dns_preset(*preset); this.sync(cx); } }))
                })
                .child({
                    let tip = self.tr("仅 sing-box 下支持", "Supported on sing-box only");
                    let filter_tip = self.tr(
                        "配置不返回 Fake-IP 的域名，命中后改为真实解析",
                        "Domains excluded from Fake-IP so they resolve to real IPs",
                    );
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_6()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            toggle("fake-ip", self.tr("fake-ip", "fake-ip"), dns_config.fake_ip)
                                                .on_change(cx.listener(|this, checked, _, cx| {
                                                    this.service.set_fake_ip(*checked);
                                                    this.sync(cx);
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("fake-ip-support-tip")
                                                .aria_label(tip.clone())
                                                .flex()
                                                .items_center()
                                                .text_color(p.muted_fg)
                                                .hover(|s| s.text_color(p.fg))
                                                .child(Icon::new(IconName::Info).size(px(14.)))
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(tip.clone()).build(window, cx)
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(p.muted_fg)
                                                .child(self.tr("fake-ip 网段", "fake-ip range")),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_family(mono.clone())
                                                .text_color(p.fg)
                                                .child(dns_config.fake_ip_range.clone()),
                                        ),
                                ),
                        )
                        .child(
                            Button::new("toggle-fake-ip-filter")
                                .compact()
                                .ghost()
                                .h(px(super::theme::CONTROL_HEIGHT))
                                .icon(
                                    Icon::new(IconName::ChevronRight)
                                        .rotate(percentage(0.25 * fake_ip_filter_sample.progress)),
                                )
                                .label(format!(
                                    "{} · {}",
                                    self.tr("过滤域名", "Filter domains"),
                                    dns_config.fake_ip_filter.len()
                                ))
                                .tooltip(filter_tip)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.show_fake_ip_filter = !this.show_fake_ip_filter;
                                    cx.notify();
                                })),
                        )
                })
                .when(fake_ip_filter_sample.mounted, |card| {
                    card.child(fake_ip_filter_sample.wrap(
                        "dns-fakeip-filter-reveal",
                        div().w_full().child(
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
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(220.))
                                                .child(Input::new(&self.fake_ip_filter_input)),
                                        )
                                        .child(
                                            Button::new("add-fake-ip-filter")
                                                .compact()
                                                .h(px(super::theme::CONTROL_HEIGHT))
                                                .primary()
                                                .icon(IconName::Plus)
                                                .label(self.tr("添加", "Add"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.submit_fake_ip_filter_input(window, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("batch-edit-fake-ip-filter")
                                                .compact()
                                                .ghost()
                                                .h(px(super::theme::CONTROL_HEIGHT))
                                                .label(self.tr("批量编辑…", "Batch edit…"))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.open_fake_ip_filter_dialog(window, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("reset-fake-ip-filter")
                                                .compact()
                                                .ghost()
                                                .h(px(super::theme::CONTROL_HEIGHT))
                                                .disabled(is_default_filter)
                                                .label(self.tr("恢复默认", "Reset"))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Err(err) =
                                                        this.service.reset_fake_ip_filter()
                                                    {
                                                        this.service.toast(
                                                            xrose_core::service::ToastLevel::Error,
                                                            err.to_string(),
                                                        );
                                                    }
                                                    this.sync(cx);
                                                })),
                                        ),
                                )
                                .when(dns_config.fake_ip_filter.is_empty(), |panel| {
                                    panel.child(
                                        div()
                                            .text_xs()
                                            .text_color(p.muted_fg)
                                            .child(self.tr(
                                                "暂无过滤域名，所有命中代理域名的查询都会分配 Fake-IP",
                                                "No filter domains configured; matching proxy queries receive Fake-IPs",
                                            )),
                                    )
                                })
                                .when(!dns_config.fake_ip_filter.is_empty(), |panel| {
                                    panel.child(
                                        div()
                                            .flex()
                                            .flex_wrap()
                                            .gap_1p5()
                                            .children(dns_config.fake_ip_filter.iter().enumerate().map(
                                                |(index, entry)| {
                                                    let remove_entry = entry.clone();
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap_1()
                                                        .pl_2()
                                                        .pr_1()
                                                        .py_0p5()
                                                        .rounded_md()
                                                        .bg(p.panel)
                                                        .border_1()
                                                        .border_color(p.border)
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .font_family(mono.clone())
                                                                .text_color(p.fg)
                                                                .child(entry.clone()),
                                                        )
                                                        .child(
                                                            Button::new((
                                                                "remove-fake-ip-filter",
                                                                index,
                                                            ))
                                                            .ghost()
                                                            .xsmall()
                                                            .p_0()
                                                            .w(px(18.))
                                                            .h(px(18.))
                                                            .icon(
                                                                Icon::new(IconName::X)
                                                                    .size(px(12.))
                                                                    .text_color(p.muted_fg),
                                                            )
                                                            .accessibility_label(self.tr(
                                                                "移除过滤域名",
                                                                "Remove filter domain",
                                                            ))
                                                            .on_click(cx.listener(
                                                                move |this, _, _, cx| {
                                                                    if let Err(err) = this
                                                                        .service
                                                                        .remove_fake_ip_filter_entry(
                                                                            &remove_entry,
                                                                        )
                                                                    {
                                                                        this.service.toast(
                                                                            xrose_core::service::ToastLevel::Error,
                                                                            err.to_string(),
                                                                        );
                                                                    }
                                                                    this.sync(cx);
                                                                },
                                                            )),
                                                        )
                                                },
                                            )),
                                    )
                                })
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.muted_fg)
                                        .child(self.tr(
                                            "支持 *.example.com、+.example.com、精确域名、keyword:、regex:、geosite: 与 rule_set:，多个条件用逗号分隔；命中后跳过 Fake-IP 并使用真实 DNS 解析",
                                            "Supports *.example.com, +.example.com, exact domains, keyword:, regex:, geosite:, and rule_set: (comma-separated); matching domains bypass Fake-IP",
                                        )),
                                ),
                        ),
                    ))
                }),
        );

        // Servers.
        let visible_servers = visible_dns_servers(&dns_config.servers);
        let dns_form_sample =
            self.expand_motion
                .sample("dns-server-form", self.show_dns_form, window, cx);
        body = body.child(
            card(&p)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .justify_between()
                                .child(section_title(
                                    &p,
                                    self.tr("DNS 服务器", "DNS servers"),
                                    self.tr("按域名条件匹配解析服务器，未命中时使用默认服务器（final）", "Match DNS servers by domain conditions; unmatched queries use the final server"),
                                ))
                                .child(
                                    Button::new("toggle-dns-form")
                                        .compact().h(px(crate::ui::theme::CONTROL_HEIGHT))
                                        .when(!self.show_dns_form, |b| b.primary())
                                        .icon(if self.show_dns_form {
                                            IconName::X
                                        } else {
                                            IconName::Plus
                                        })
                                        .label(if self.show_dns_form {
                                            self.tr("收起面板", "Collapse")
                                        } else {
                                            self.tr("添加服务器", "Add server")
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_dns_form = !this.show_dns_form;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when(dns_form_sample.mounted, |d| {
                            d.child(dns_form_sample.wrap(
                                "dns-server-form-reveal",
                                div().pt_3().w_full().child(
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
                                    .items_center()
                                    .gap_2()
                                    .child(inline_field_label(&p, self.tr("服务器标识", "Tag")))
                                    .child(
                                        div()
                                            .w(px(180.))
                                            .max_w_full()
                                            .child(Input::new(&self.dns_tag)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(inline_field_label(&p, self.tr("服务器地址", "Address")))
                                    .child(
                                        div()
                                            .w(px(360.))
                                            .max_w_full()
                                            .child(Input::new(&self.dns_address)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(inline_field_label(&p, self.tr("域名条件", "Domains")))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .child(Input::new(&self.dns_domains)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .justify_between()
                                    .items_center()
                                    .gap_3()
                                    .pt_3()
                                    .border_t_1()
                                    .border_color(p.border)
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(220.))
                                            .text_xs()
                                            .text_color(p.muted_fg)
                                            .child(self.tr(
                                                "地址支持 1.1.1.1、https://…、tls://…、quic://…；留空域名条件表示匹配所有域名",
                                                "Supports 1.1.1.1, https://…, tls://…, quic://…; leave domains blank to match all",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .flex_shrink_0()
                                            .child(
                                                Button::new("cancel-dns-form")
                                                    .compact()
                                                    .ghost()
                                                    .h(px(crate::ui::theme::CONTROL_HEIGHT))
                                                    .label(self.tr("取消", "Cancel"))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.show_dns_form = false;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new("save-dns-server")
                                                    .compact()
                                                    .h(px(crate::ui::theme::CONTROL_HEIGHT))
                                                    .primary()
                                                    .label(self.tr("保存服务器", "Save server"))
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        let tag = this.dns_tag.read(cx).value().trim().to_string();
                                                        let address = this.dns_address.read(cx).value().trim().to_string();
                                                        if tag.is_empty() || address.is_empty() {
                                                            this.service.toast(
                                                                xrose_core::service::ToastLevel::Warning,
                                                                this.tr(
                                                                    "标识与地址不能为空",
                                                                    "Tag and address are required",
                                                                )
                                                                .to_string(),
                                                            );
                                                            return;
                                                        }
                                                        let server_type = if address.starts_with("https://") {
                                                            DnsServerType::Https
                                                        } else if address.starts_with("tls://") {
                                                            DnsServerType::Tls
                                                        } else if address.starts_with("quic://") {
                                                            DnsServerType::Quic
                                                        } else if address.starts_with("h3://") {
                                                            DnsServerType::H3
                                                        } else {
                                                            DnsServerType::Udp
                                                        };
                                                        let domains = this
                                                            .dns_domains
                                                            .read(cx)
                                                            .value()
                                                            .split(',')
                                                            .map(|s| s.trim().to_string())
                                                            .filter(|s| !s.is_empty())
                                                            .collect();
                                                        let server = DnsServer {
                                                            id: xrose_core::util::new_id("dns"),
                                                            tag,
                                                            server_type,
                                                            address,
                                                            domains,
                                                            detour: Some("proxy".into()),
                                                            strategy: None,
                                                            expect_ips: Vec::new(),
                                                            client_subnet: None,
                                                            preset_managed: Some(false),
                                                        };
                                                        this.service.upsert_dns_server(server);
                                                        for input in [&this.dns_tag, &this.dns_address, &this.dns_domains] {
                                                            input.update(cx, |s, cx| s.set_value("", window, cx));
                                                        }
                                                        this.show_dns_form = false;
                                                        this.sync(cx);
                                                    })),
                                            ),
                                    ),
                                ),
                            )))
                        }),
                )
                .when(visible_servers.is_empty(), |d| {
                    d.child(empty_hint(
                        &p,
                        self.tr("没有 DNS 服务器", "No DNS servers"),
                    ))
                })
                .children(visible_servers.into_iter().map(|server| {
                    let tag = server.tag.clone();
                    let is_final = final_tag == tag;
                    let menu_target = MenuTarget::Dns(tag.clone());
                    let action_tag = tag.clone();
                    let address = server.display_address();
                    let rules = dns_rules_summary(&server.domains, lang);
                    let hover_bg = p.row_hover();
                    let hover_group = SharedString::from(format!("dns-group-{tag}"));
                    div()
                        .id(SharedString::from(format!("dns-row-{tag}")))
                        .group(hover_group.clone())
                        .w_full()
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .py_2()
                        .rounded_lg()
                        .bg(p.row_bg())
                        .hover(move |s| s.bg(hover_bg))
                        .child(
                            div()
                                .id(SharedString::from(format!("dns-name-{tag}")))
                                .w(px(super::theme::DNS_NAME_COL_WIDTH))
                                .flex_shrink_0()
                                .min_w(px(0.))
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .when(tag.chars().count() > 16, |d| {
                                    let tip = tag.clone();
                                    d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                                })
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(p.fg)
                                        .min_w(px(0.))
                                        .truncate()
                                        .child(tag.clone()),
                                )
                                .when(tag != server.server_type.as_str(), |d| {
                                    d.child(pill(server.server_type.as_str(), p.muted_fg, p.panel_alt))
                                })
                                .when(is_final, |d| {
                                    d.child(pill("final", p.primary, p.accent))
                                }),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("dns-addr-{tag}")))
                                .flex_1()
                                .min_w(px(0.))
                                .text_sm()
                                .text_color(p.muted_fg)
                                .truncate()
                                .when(address.chars().count() > 20, |d| {
                                    let tip = address.clone();
                                    d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                                })
                                .child(address),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("dns-rules-{tag}")))
                                .flex_1()
                                .min_w(px(0.))
                                .text_sm()
                                .text_color(p.muted_fg)
                                .truncate()
                                .when(!server.domains.is_empty() && rules.chars().count() > 20, |d| {
                                    let tip = rules.clone();
                                    d.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                                })
                                .child(rules),
                        )
                        .child(
                            div()
                                .w(px(super::theme::DNS_ACTION_WIDTH))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_end()
                                .when(!is_final, |d| {
                                    d.child(
                                        div()
                                            .id(SharedString::from(format!("dns-set-default-{tag}")))
                                            .opacity(0.)
                                            .group_hover(hover_group, |s| s.opacity(1.))
                                            .cursor_pointer()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.primary)
                                            .whitespace_nowrap()
                                            .hover(|s| s.underline())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.select_default_dns(&action_tag, cx);
                                            }))
                                            .child(self.tr("设为默认", "Set as default")),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .child(
                                    more_button(
                                        SharedString::from(format!("dns-menu-{tag}")),
                                        self.tr("服务器操作", "Server actions"),
                                        cx,
                                    )
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .dropdown_menu(menus::builder(cx.entity().downgrade(), menu_target.clone())),
                                ),
                        )
                        .context_menu(menus::builder(cx.entity().downgrade(), menu_target))
                })),
        );

        // Hosts.
        let host_form_sample =
            self.expand_motion
                .sample("dns-host-form", self.show_host_form, window, cx);
        body = body.child(
            card(&p)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .justify_between()
                                .child(section_title(
                                    &p,
                                    self.tr("Hosts", "Hosts"),
                                    self.tr(
                                        "配置域名到 IP 地址的静态映射",
                                        "Configure static domain-to-IP address mappings",
                                    ),
                                ))
                                .child(
                                    Button::new("toggle-host-form")
                                        .compact()
                                        .h(px(crate::ui::theme::CONTROL_HEIGHT))
                                        .when(!self.show_host_form, |b| b.primary())
                                        .icon(if self.show_host_form {
                                            IconName::X
                                        } else {
                                            IconName::Plus
                                        })
                                        .label(if self.show_host_form {
                                            self.tr("收起面板", "Collapse")
                                        } else {
                                            self.tr("添加解析", "Add host")
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_host_form = !this.show_host_form;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .when(host_form_sample.mounted, |d| {
                            d.child(host_form_sample.wrap(
                                "dns-host-form-reveal",
                                div().pt_3().w_full().child(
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
                                    .items_center()
                                    .gap_2()
                                    .child(inline_field_label(&p, self.tr("目标域名", "Domain")))
                                    .child(
                                        div()
                                            .w(px(280.))
                                            .max_w_full()
                                            .child(Input::new(&self.host_domain)),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(inline_field_label(&p, self.tr("映射地址", "IP addresses")))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .child(Input::new(&self.host_ips)),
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
                                            .flex_1()
                                            .min_w(px(220.))
                                            .text_xs()
                                            .text_color(p.muted_fg)
                                            .child(self.tr(
                                                "支持 IPv4 / IPv6 地址，多个地址用逗号分隔",
                                                "IPv4 or IPv6 addresses, comma-separated",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .flex_shrink_0()
                                            .child(
                                                Button::new("cancel-host-form")
                                                    .compact()
                                                    .ghost()
                                                    .h(px(crate::ui::theme::CONTROL_HEIGHT))
                                                    .label(self.tr("取消", "Cancel"))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.show_host_form = false;
                                                        cx.notify();
                                                    })),
                                            )
                                            .child(
                                                Button::new("save-host")
                                                    .compact()
                                                    .h(px(crate::ui::theme::CONTROL_HEIGHT))
                                                    .primary()
                                                    .label(self.tr("保存解析", "Save mapping"))
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        let domain =
                                                            this.host_domain.read(cx).value().trim().to_string();
                                                        let ips: Vec<String> = this
                                                            .host_ips
                                                            .read(cx)
                                                            .value()
                                                            .split(',')
                                                            .map(|s| s.trim().to_string())
                                                            .filter(|s| !s.is_empty())
                                                            .collect();
                                                        if domain.is_empty() || ips.is_empty() {
                                                            this.service.toast(
                                                                xrose_core::service::ToastLevel::Warning,
                                                                this.tr(
                                                                    "域名与 IP 不能为空",
                                                                    "Domain and IP are required",
                                                                )
                                                                .to_string(),
                                                            );
                                                            return;
                                                        }
                                                        let mut hosts = this.snapshot.model.dns.hosts.clone();
                                                        hosts.insert(domain, ips);
                                                        this.service.set_hosts(hosts);
                                                        for input in [&this.host_domain, &this.host_ips] {
                                                            input.update(cx, |s, cx| s.set_value("", window, cx));
                                                        }
                                                        this.show_host_form = false;
                                                        this.sync(cx);
                                                    })),
                                            ),
                                    ),
                                ),
                            )))
                        }),
                )
                .when(dns_config.hosts.is_empty(), |d| {
                    d.child(empty_hint(
                        &p,
                        self.tr("没有静态映射", "No static mappings"),
                    ))
                })
                .children(dns_config.hosts.iter().map(|(domain, ips)| {
                    let target = MenuTarget::Host(domain.clone());
                    div()
                        .id(SharedString::from(format!("host-{domain}")))
                        .flex()
                        .items_center()
                        .gap_3()
                        .p_2()
                        .rounded_md()
                        .bg(p.row_bg())
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_sm()
                                .text_color(p.fg)
                                .truncate()
                                .child(domain.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_sm()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(p.muted_fg)
                                .truncate()
                                .child(ips.join(", ")),
                        )
                        .child(
                            more_button(
                                SharedString::from(format!("host-menu-{domain}")),
                                self.tr("静态解析操作", "Host mapping actions"),
                                cx,
                            )
                            .dropdown_menu(menus::builder(cx.entity().downgrade(), target.clone())),
                        )
                        .context_menu(menus::builder(cx.entity().downgrade(), target))
                })),
        );

        if !issues.is_empty() {
            body = body.child(
                card(&p)
                    .border_color(p.danger)
                    .child(section_title(
                        &p,
                        self.tr("DNS 问题", "DNS issues"),
                        self.tr(
                            "这些配置可能导致解析失败或泄漏",
                            "These may cause failures or leaks",
                        ),
                    ))
                    .children(
                        issues
                            .into_iter()
                            .map(|issue| div().text_xs().text_color(p.danger).child(issue)),
                    ),
            );
        }

        let _ = lang;
        body
    }
}

#[cfg(test)]
mod tests {
    use super::{dns_rules_summary, mesh_magic_dns_notice, visible_dns_servers};
    use xrose_core::dns::{DnsPreset, apply_preset};
    use xrose_core::mesh::{MeshPhase, MeshRuntimeView, MeshSnapshot};
    use xrose_core::model::DnsConfig;
    use xrose_core::settings::Language;

    #[test]
    fn visible_dns_servers_hides_virtual_fakeip() {
        let mut config = DnsConfig::default();
        apply_preset(&mut config, DnsPreset::SplitFakeIp);
        let tags: Vec<&str> = visible_dns_servers(&config.servers)
            .into_iter()
            .map(|s| s.tag.as_str())
            .collect();
        assert!(!tags.contains(&"fakeip"));
        assert_eq!(tags, vec!["cn", "remote", "local"]);
    }

    #[test]
    fn dns_rules_summary_formats_empty_and_non_empty_domains() {
        assert_eq!(dns_rules_summary(&[], Language::Zh), "匹配所有域名");
        assert_eq!(dns_rules_summary(&[], Language::En), "All domains");
        let domains = vec!["geosite:cn".into(), "example.com".into()];
        assert_eq!(
            dns_rules_summary(&domains, Language::Zh),
            "geosite:cn, example.com"
        );
    }

    #[test]
    fn magic_dns_notice_requires_connected_network_with_valid_loopback_dns() {
        let empty = MeshSnapshot::default();
        assert_eq!(mesh_magic_dns_notice(&empty, false, Language::Zh), None);

        let inactive = MeshSnapshot {
            networks: vec![
                MeshRuntimeView {
                    phase: MeshPhase::Starting,
                    dns_suffix: Some("alpha-bravo.ts.net".into()),
                    dns_address: Some("127.0.0.1".into()),
                    ..Default::default()
                },
                MeshRuntimeView {
                    phase: MeshPhase::Connected,
                    dns_suffix: None,
                    dns_address: None,
                    ..Default::default()
                },
                MeshRuntimeView {
                    phase: MeshPhase::Connected,
                    dns_suffix: Some("ts.net".into()),
                    dns_address: Some("127.0.0.1".into()),
                    ..Default::default()
                },
                MeshRuntimeView {
                    phase: MeshPhase::Connected,
                    dns_suffix: Some("alpha-bravo.ts.net".into()),
                    dns_address: Some("192.0.2.53".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(mesh_magic_dns_notice(&inactive, false, Language::Zh), None);
        assert_eq!(mesh_magic_dns_notice(&inactive, false, Language::En), None);
    }

    #[test]
    fn magic_dns_notice_formats_bilingual_and_respects_privacy_mode() {
        let mesh = MeshSnapshot {
            networks: vec![
                MeshRuntimeView {
                    phase: MeshPhase::Connected,
                    dns_suffix: Some("charlie-delta.ts.net".into()),
                    dns_address: Some("127.0.0.153".into()),
                    ..Default::default()
                },
                MeshRuntimeView {
                    phase: MeshPhase::Connected,
                    dns_suffix: Some("alpha-bravo.ts.net".into()),
                    dns_address: Some("127.0.0.1".into()),
                    ..Default::default()
                },
                MeshRuntimeView {
                    phase: MeshPhase::Connected,
                    dns_suffix: Some("alpha-bravo.ts.net".into()),
                    dns_address: Some("127.0.0.1".into()),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let zh = mesh_magic_dns_notice(&mesh, false, Language::Zh).unwrap();
        assert_eq!(
            zh,
            "组网 MagicDNS 已启用：*.alpha-bravo.ts.net, *.charlie-delta.ts.net 的域名解析优先由组网处理，不经过 Fake-IP 与下方服务器，其余域名不受影响。"
        );

        let en = mesh_magic_dns_notice(&mesh, false, Language::En).unwrap();
        assert_eq!(
            en,
            "Mesh MagicDNS is active: *.alpha-bravo.ts.net, *.charlie-delta.ts.net queries are resolved by the mesh first, bypassing Fake-IP and the servers below; other domains are unaffected."
        );

        let single = MeshSnapshot {
            networks: vec![MeshRuntimeView {
                phase: MeshPhase::Connected,
                dns_suffix: Some("alpha-bravo.ts.net".into()),
                dns_address: Some("127.0.0.1".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let zh_private = mesh_magic_dns_notice(&single, true, Language::Zh).unwrap();
        assert!(zh_private.contains("*.***.ts.net"));
        assert!(!zh_private.contains("alpha-bravo"));

        let en_private = mesh_magic_dns_notice(&single, true, Language::En).unwrap();
        assert!(en_private.contains("*.***.ts.net"));
        assert!(!en_private.contains("alpha-bravo"));
    }
}
