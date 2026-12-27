use crate::app::Desktop;
use gpui_kit::component::{button::*, input::Input, sidebar::*, *};
use gpui_kit::*;
mod connections;
pub mod dashboard;
mod logs;
mod profiles;
mod proxies;
mod rules;
mod settings;
pub fn id(namespace: &str, key: impl std::fmt::Display) -> ElementId {
    SharedString::from(format!("{namespace}:{key}")).into()
}
pub fn theme(dark: bool, cx: &mut App) {
    Theme::change(
        if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );
    let p = crate::palette::colors(dark);
    Theme::update(cx, |theme| {
        theme.font_family = if cfg!(windows) {
            "Microsoft YaHei UI"
        } else if cfg!(target_os = "macos") {
            "PingFang SC"
        } else {
            "Noto Sans CJK SC"
        }
        .into();
        theme.font_size = px(14.);
        theme.colors.background = rgb(p.background).into();
        theme.colors.foreground = rgb(p.ink).into();
        theme.colors.border = rgb(p.border).into();
        theme.colors.accent = rgb(p.nav).into();
        theme.colors.accent_foreground = rgb(p.accent).into();
        theme.colors.primary = rgb(p.accent).into();
        theme.colors.primary_foreground = rgb(p.on_accent).into();
        theme.colors.button_primary = rgb(p.accent).into();
        theme.colors.button_primary_foreground = rgb(p.on_accent).into();
        theme.colors.sidebar = rgb(p.rail).into();
        theme.colors.sidebar_foreground = rgb(p.ink).into();
        theme.colors.sidebar_accent = rgb(p.nav).into();
        theme.colors.sidebar_accent_foreground = rgb(p.accent).into();
        theme.colors.muted_foreground = rgb(p.muted).into();
        theme.colors.input = rgb(p.surface).into();
        theme.colors.table = rgb(p.surface).into();
    });
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Proxies,
    Profiles,
    Connections,
    Rules,
    Logs,
    Settings,
}
impl Page {
    pub const ALL: [Self; 7] = [
        Self::Overview,
        Self::Proxies,
        Self::Profiles,
        Self::Connections,
        Self::Rules,
        Self::Logs,
        Self::Settings,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "概览",
            Self::Proxies => "代理",
            Self::Profiles => "配置与订阅",
            Self::Connections => "连接",
            Self::Rules => "规则",
            Self::Logs => "日志",
            Self::Settings => "设置",
        }
    }
    pub fn icon(self) -> IconName {
        match self {
            Self::Overview => IconName::LayoutDashboard,
            Self::Proxies => IconName::Globe,
            Self::Profiles => IconName::Folder,
            Self::Connections => IconName::Globe,
            Self::Rules => IconName::Folder,
            Self::Logs => IconName::FileText,
            Self::Settings => IconName::Settings,
        }
    }
}
pub fn card(dark: bool, title: impl Into<SharedString>, body: impl IntoElement) -> Div {
    let p = crate::palette::colors(dark);
    v_flex()
        .p_4()
        .gap_3()
        .bg(rgb(p.surface))
        .border_1()
        .border_color(rgb(p.border))
        .rounded_lg()
        .child(div().text_base().font_semibold().child(title.into()))
        .child(body)
}
pub fn render(view: &mut Desktop, window: &mut Window, cx: &mut Context<Desktop>) -> AnyElement {
    let p = crate::palette::colors(view.dark);
    let menus = SidebarMenu::new().children(Page::ALL.map(|page| {
        SidebarMenuItem::new(page.label())
            .icon(page.icon())
            .active(view.page == page)
            .on_click(cx.listener(move |this, _, _, cx| this.navigate(page, cx)))
    }));
    let sidebar = Sidebar::new("passgo-sidebar")
        .w(px(200.))
        .collapsible(SidebarCollapsible::Icon)
        .collapsed(view.collapsed)
        .header(SidebarHeader::new().child(div().font_semibold().text_lg().child("PassGo")))
        .child(SidebarGroup::new("工作区").child(menus))
        .footer(
            SidebarFooter::new().child(
                v_flex()
                    .gap_1()
                    .text_xs()
                    .child(env!("PASSGO_LABEL"))
                    .child(if view.snapshot.is_some() {
                        "核心已连接"
                    } else {
                        "核心未连接"
                    }),
            ),
        );
    let content = match view.page {
        Page::Overview => dashboard::render(view, cx),
        Page::Proxies => proxies::render(view, cx),
        Page::Profiles => profiles::render(view, cx),
        Page::Connections => connections::render(view, cx),
        Page::Rules => rules::render(view, cx),
        Page::Logs => logs::render(view, cx),
        Page::Settings => settings::render(view, window, cx),
    };
    let review = view.review.as_ref().map(|review| {
        card(
            view.dark,
            review.title.clone(),
            v_flex().gap_3().child(review.text.clone()).child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("confirm-file")
                            .primary()
                            .label("确认保存")
                            .disabled(view.file_pending)
                            .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                    )
                    .child(
                        Button::new("cancel-file")
                            .label("取消")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_review(cx))),
                    ),
            ),
        )
        .into_any_element()
    });
    h_flex()
        .size_full()
        .bg(rgb(p.background))
        .text_color(rgb(p.ink))
        .child(sidebar)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(
                    h_flex()
                        .px_6()
                        .py_4()
                        .gap_3()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .child(
                            SidebarToggleButton::new()
                                .collapsed(view.collapsed)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.collapsed = !this.collapsed;
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_lg()
                                .font_semibold()
                                .child(view.page.label()),
                        )
                        .child(
                            Button::new("refresh")
                                .ghost()
                                .icon(IconName::RefreshCw)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.control(passgo_control::Command::Snapshot, cx)
                                })),
                        ),
                )
                .child(
                    v_flex()
                        .id("page-scroll")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_6()
                        .gap_4()
                        .children(review)
                        .child(content),
                )
                .child(
                    div()
                        .px_6()
                        .py_3()
                        .text_sm()
                        .border_t_1()
                        .border_color(rgb(p.border))
                        .text_color(rgb(if view.uncertain { p.attention } else { p.muted }))
                        .child(view.notice.clone()),
                ),
        )
        .into_any_element()
}
