use crate::app::Desktop;
use gpui_kit::component::{button::*, input::Input, *};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
mod connections;
pub mod dashboard;
mod diagnostics;
mod logs;
mod profiles;
mod proxies;
mod rules;
mod settings;
mod shell;
pub use shell::render;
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
        theme.colors.ring = rgb(p.accent).into();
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
    const PRIMARY: [Self; 4] = [
        Self::Overview,
        Self::Proxies,
        Self::Profiles,
        Self::Settings,
    ];

    fn primary(self) -> Self {
        match self {
            Self::Connections => Self::Overview,
            Self::Rules => Self::Profiles,
            Self::Logs => Self::Settings,
            primary => primary,
        }
    }

    fn secondary(self) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|page| *page != self && page.primary() == self)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "概览",
            Self::Proxies => "代理",
            Self::Profiles => "配置",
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
            Self::Connections => IconName::Network,
            Self::Profiles => IconName::Folder,
            Self::Rules => IconName::BookOpen,
            Self::Logs => IconName::FileText,
            Self::Settings => IconName::Settings,
        }
    }
}
fn columns(wide: bool, left: Div, right: Div) -> Div {
    let column = |body: Div| {
        div()
            .min_w_0()
            .when(wide, |col| col.flex_1())
            .when(!wide, |col| col.w_full())
            .child(body)
    };
    h_flex()
        .w_full()
        .items_start()
        .gap_3()
        .when(!wide, |row| row.flex_col())
        .child(column(left))
        .child(column(right))
}

pub fn card(dark: bool, title: impl Into<SharedString>, body: impl IntoElement) -> Div {
    let p = crate::palette::colors(dark);
    v_flex()
        .min_w_0()
        .w_full()
        .flex_shrink_0()
        .px_4()
        .py_3()
        .gap_3()
        .bg(rgb(p.surface))
        .border_1()
        .border_color(rgb(p.border))
        .rounded_lg()
        .child(div().text_base().font_semibold().child(title.into()))
        .child(body)
}

#[cfg(test)]
mod tests {
    use super::Page;

    #[test]
    fn navigation_labels_fit_the_rail() {
        assert!(
            Page::ALL
                .iter()
                .all(|page| page.label().chars().count() == 2)
        );
        assert_eq!(Page::Profiles.label(), "配置");
        for page in Page::ALL {
            assert!(Page::PRIMARY.contains(&page.primary()));
            if page != page.primary() {
                assert!(page.primary().secondary() == Some(page));
            }
        }
    }
}
