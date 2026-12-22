//! Every style function and layout constant, in one place.
//!
//! A style is a function of the theme, so colors come from the active palette
//! rather than from literals and every theme works without a per-theme branch.
//!
//! The chrome is monochrome: panels are separated by hairlines drawn in the
//! text color at low alpha, and an active toggle inverts (text color behind,
//! background color in front) instead of filling with the accent. The accent
//! is kept for data, such as slider fills and the timeline, so the built-in
//! themes keep their character while sharing one structure.
//!
//! Bloom Dark and Bloom Light are custom themes with no accent of their own:
//! their primary is the ink color, so they come out entirely gray. iced can
//! only build a custom theme at runtime, which is why they are functions over a
//! LazyLock rather than constants.
//!
//! The corner radius is the exception. iced hands a style function nothing but
//! the theme, so a preference cannot reach one through an argument, and the
//! radius lives in a global that Save writes. Anything reading RADIUS directly
//! instead of calling radius() ignores the setting.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;

use iced::font::{Family, Weight};
use iced::theme::Palette;
use iced::{
    Background, Border, Color, Font, Shadow, Theme, Vector, color,
    widget::{button, container, rule, svg, text_input},
};

pub const MONO_FAMILY: &str = "Martian Mono SemiExpanded";

pub const MONO: Font = Font {
    family: Family::Name(MONO_FAMILY),
    ..Font::DEFAULT
};

pub const MONO_MEDIUM: Font = Font {
    weight: Weight::Medium,
    ..MONO
};

pub const FONTS: [&[u8]; 2] = [
    include_bytes!("../assets/fonts/MartianMono-400.ttf"),
    include_bytes!("../assets/fonts/MartianMono-500.ttf"),
];

static BLOOM_DARK: LazyLock<Theme> = LazyLock::new(|| {
    Theme::custom(
        "Bloom Dark",
        Palette {
            background: color!(0x0b0c0e),
            text: color!(0xd9dadc),
            primary: color!(0xd9dadc),
            success: color!(0x7fb98a),
            warning: color!(0xd8b26a),
            danger: color!(0xe0736b),
        },
    )
});

static BLOOM_LIGHT: LazyLock<Theme> = LazyLock::new(|| {
    Theme::custom(
        "Bloom Light",
        Palette {
            background: color!(0xf4f4f2),
            text: color!(0x2c2d30),
            primary: color!(0x2c2d30),
            success: color!(0x3f7d4c),
            warning: color!(0x9a6b14),
            danger: color!(0xb5413a),
        },
    )
});

pub fn bloom_dark() -> Theme {
    BLOOM_DARK.clone()
}

pub fn bloom_light() -> Theme {
    BLOOM_LIGHT.clone()
}

pub fn line(theme: &Theme) -> Color {
    theme
        .extended_palette()
        .background
        .base
        .text
        .scale_alpha(0.1)
}

pub fn line_strong(theme: &Theme) -> Color {
    theme
        .extended_palette()
        .background
        .base
        .text
        .scale_alpha(0.24)
}

pub const PAD: f32 = 5.0;
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(400);
pub const BUTTON_SIZE: f32 = 20.0;
pub const BAR_HEIGHT: f32 = 40.0;
pub const RADIUS: f32 = 6.0;
pub const INFO_PANEL_WIDTH: f32 = 240.0;
pub const RULE_HEIGHT: f32 = 1.0;
pub const HAIRLINE: f32 = 1.0;
pub const EDIT_PANEL_WIDTH: f32 = 240.0;
pub const TOAST_WIDTH: f32 = 300.0;
pub const PREF_SIDEBAR_WIDTH: f32 = 160.0;
pub const PREF_CONTENT_MAX_WIDTH: f32 = 600.0;

pub const INFO_ROW_FONT_SIZE: f32 = 11.0;
pub const INFO_HEADER_LABEL_SIZE: f32 = 10.0;
pub const INFO_SECTION_SPACING: f32 = 6.0;
pub const INFO_SECTION_GAP: f32 = 2.0;
pub const INFO_HISTOGRAM_HEIGHT: f32 = 142.0;
pub const INFO_CHANNEL_COL_WIDTH: f32 = 30.0;

pub const DROPDOWN_ROW_HEIGHT: f32 = 28.0;
pub const DROPDOWN_ITEM_PADDING_H: f32 = 8.0;
pub const DROPDOWN_TEXT_SIZE: f32 = 13.0;
pub const DROPDOWN_PADDING: f32 = 6.0;
pub const DROPDOWN_GAP: f32 = 4.0;
pub const DROPDOWN_SCROLLBAR_WIDTH: f32 = 4.0;
pub const DROPDOWN_SCROLLBAR_GUTTER: f32 = 4.0;
pub const DROPDOWN_SEARCH_TEXT_SIZE: f32 = 12.0;
pub const DROPDOWN_SEARCH_V_PAD: f32 = 8.0;
pub const DROPDOWN_SEARCH_H: f32 = DROPDOWN_SEARCH_TEXT_SIZE + 2.0 * DROPDOWN_SEARCH_V_PAD;

pub const DROPDOWN_ROW_HEIGHT_COMPACT: f32 = 24.0;
pub const DROPDOWN_TRIGGER_H_COMPACT: f32 = 22.0;
pub const DROPDOWN_TEXT_SIZE_COMPACT: f32 = 11.0;
pub const DROPDOWN_PADDING_COMPACT: f32 = 4.0;

static ACTIVE_RADIUS: OnceLock<AtomicU32> = OnceLock::new();

pub fn set_radius(rounded: bool) {
    let val = if rounded { RADIUS } else { 0.0 };
    ACTIVE_RADIUS
        .get_or_init(|| AtomicU32::new(val.to_bits()))
        .store(val.to_bits(), Ordering::Relaxed);
}

pub fn radius() -> f32 {
    f32::from_bits(
        ACTIVE_RADIUS
            .get_or_init(|| AtomicU32::new(RADIUS.to_bits()))
            .load(Ordering::Relaxed),
    )
}

pub fn bar_style(theme: &Theme) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        text_color: Some(palette.background.base.text),
        background: Some(Background::Color(palette.background.weakest.color)),
        ..Default::default()
    }
}

pub fn svg_style(theme: &Theme, status: svg::Status) -> svg::Style {
    let palette = theme.extended_palette();
    let base = palette.background.base.text;

    let color = match status {
        svg::Status::Hovered => base,
        svg::Status::Idle => base.scale_alpha(0.7),
    };

    svg::Style { color: Some(color) }
}

pub fn svg_inverse_style(theme: &Theme, _status: svg::Status) -> svg::Style {
    svg::Style {
        color: Some(theme.extended_palette().background.base.color),
    }
}

pub fn svg_color_style(color: Color) -> impl Fn(&Theme, svg::Status) -> svg::Style {
    move |_, _| svg::Style { color: Some(color) }
}

pub struct SpinnerStyle {
    pub track_color: Color,
    pub bar_color: Color,
}

pub fn spinner_style(theme: &Theme) -> SpinnerStyle {
    let palette = theme.extended_palette();
    SpinnerStyle {
        track_color: line(theme),
        bar_color: palette.background.base.text,
    }
}

pub fn spinner_bg_style(theme: &Theme) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        text_color: Some(palette.background.base.text),
        background: Some(Background::Color(
            palette.background.base.color.scale_alpha(0.9),
        )),
        border: Border {
            color: line_strong(theme),
            width: HAIRLINE,
            radius: radius().into(),
        },
        ..Default::default()
    }
}

pub fn menu_container_style(theme: &Theme) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        text_color: Some(palette.background.base.text),
        background: Some(Background::Color(palette.background.base.color)),
        border: Border {
            color: line_strong(theme),
            width: HAIRLINE,
            radius: radius().into(),
        },
        ..Default::default()
    }
}

pub fn tooltip_style(theme: &Theme) -> container::Style {
    menu_container_style(theme)
}

pub fn text_input_style(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let palette = theme.extended_palette();
    let text_color = palette.background.base.text;
    let border_color = match status {
        text_input::Status::Focused { .. } => text_color,
        text_input::Status::Hovered => text_color.scale_alpha(0.5),
        _ => line_strong(theme),
    };
    text_input::Style {
        background: Background::Color(palette.background.base.color),
        border: Border {
            color: border_color,
            width: HAIRLINE,
            radius: radius().into(),
        },
        icon: text_color,
        placeholder: text_color.scale_alpha(0.4),
        value: text_color,
        selection: palette.primary.base.color.scale_alpha(0.35),
    }
}

pub fn dropdown_search_style(theme: &Theme, _status: text_input::Status) -> text_input::Style {
    let palette = theme.extended_palette();
    let text_color = palette.background.base.text;
    text_input::Style {
        background: Background::Color(palette.background.base.color),
        border: Border {
            color: line_strong(theme),
            width: HAIRLINE,
            radius: radius().into(),
        },
        icon: text_color,
        placeholder: text_color.scale_alpha(0.5),
        value: text_color,
        selection: palette.primary.base.color.scale_alpha(0.35),
    }
}

pub fn menu_item_hover_color(theme: &Theme) -> Color {
    theme.extended_palette().background.weak.color
}

pub fn muted_text(theme: &Theme) -> Color {
    theme
        .extended_palette()
        .background
        .base
        .text
        .scale_alpha(0.55)
}

pub fn menu_separator_style(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(line(theme))),
        ..Default::default()
    }
}

pub fn icon_button_style(theme: &Theme, status: button::Status) -> button::Style {
    let palette = theme.extended_palette();

    let background = match status {
        button::Status::Hovered => Some(Background::Color(palette.background.weak.color)),
        button::Status::Pressed => Some(Background::Color(palette.background.strong.color)),
        _ => None,
    };

    button::Style {
        background,
        border: iced::border::rounded(radius()),
        text_color: palette.background.base.text,
        ..Default::default()
    }
}

pub fn info_value_style(theme: &Theme, status: button::Status) -> button::Style {
    let palette = theme.extended_palette();
    let background = match status {
        button::Status::Hovered => Some(Background::Color(palette.background.weak.color)),
        button::Status::Pressed => Some(Background::Color(palette.background.strong.color)),
        _ => None,
    };
    button::Style {
        background,
        text_color: palette.background.base.text,
        ..Default::default()
    }
}

pub fn plain_icon_button_style(theme: &Theme, status: button::Status) -> button::Style {
    icon_button_style(theme, status)
}

pub fn pref_nav_button_style(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme: &Theme, status: button::Status| {
        let palette = theme.extended_palette();
        let background = if active {
            Some(Background::Color(palette.background.weak.color))
        } else {
            match status {
                button::Status::Hovered => Some(Background::Color(palette.background.weaker.color)),
                button::Status::Pressed => Some(Background::Color(palette.background.weak.color)),
                _ => None,
            }
        };
        let text_color = if active {
            palette.background.base.text
        } else {
            muted_text(theme)
        };
        button::Style {
            background,
            border: Border {
                color: if active {
                    line_strong(theme)
                } else {
                    Color::TRANSPARENT
                },
                width: HAIRLINE,
                radius: radius().into(),
            },
            text_color,
            ..Default::default()
        }
    }
}

pub fn pref_section_rule_style(theme: &Theme) -> rule::Style {
    rule::Style {
        color: line(theme),
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    }
}

pub fn key_chip_style(theme: &Theme, status: button::Status) -> button::Style {
    let palette = theme.extended_palette();
    let (background, border) = match status {
        button::Status::Hovered | button::Status::Pressed => (
            Some(Background::Color(palette.background.weak.color)),
            palette.background.base.text.scale_alpha(0.5),
        ),
        _ => (None, line_strong(theme)),
    };
    button::Style {
        background,
        border: Border {
            color: border,
            width: HAIRLINE,
            radius: radius().into(),
        },
        text_color: palette.background.base.text,
        ..Default::default()
    }
}

pub fn key_chip_container_style(theme: &Theme) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        background: Some(Background::Color(palette.background.weak.color)),
        border: Border {
            color: line_strong(theme),
            width: HAIRLINE,
            radius: radius().into(),
        },
        text_color: Some(palette.background.base.text),
        ..Default::default()
    }
}

pub fn capturing_chip_style(theme: &Theme, _status: button::Status) -> button::Style {
    let palette = theme.extended_palette();
    button::Style {
        background: Some(Background::Color(palette.background.base.text)),
        border: Border {
            color: palette.background.base.text,
            width: HAIRLINE,
            radius: radius().into(),
        },
        text_color: palette.background.base.color,
        ..Default::default()
    }
}

pub fn info_section_header_style(_theme: &Theme, _status: button::Status) -> button::Style {
    button::Style {
        background: None,
        border: iced::Border::default(),
        ..Default::default()
    }
}

pub fn icon_button_active_style(theme: &Theme, status: button::Status) -> button::Style {
    let palette = theme.extended_palette();
    let ink = palette.background.base.text;

    let background = match status {
        button::Status::Hovered | button::Status::Pressed => ink.scale_alpha(0.85),
        _ => ink,
    };

    button::Style {
        background: Some(Background::Color(background)),
        border: iced::border::rounded(radius()),
        text_color: palette.background.base.color,
        ..Default::default()
    }
}

pub fn modifier_add_button_style(theme: &Theme, status: button::Status) -> button::Style {
    let palette = theme.extended_palette();
    let ink = palette.background.base.text;
    let (background, text_color) = match status {
        button::Status::Hovered | button::Status::Pressed => {
            (Some(Background::Color(ink)), palette.background.base.color)
        }
        _ => (None, ink),
    };
    button::Style {
        background,
        border: Border {
            color: line_strong(theme),
            width: HAIRLINE,
            radius: radius().into(),
        },
        text_color,
        ..Default::default()
    }
}

pub fn toast_container_style(theme: &Theme, accent: Color, alpha: f32) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        text_color: Some(palette.background.base.text.scale_alpha(alpha)),
        background: Some(Background::Color(
            palette.background.base.color.scale_alpha(alpha),
        )),
        border: Border {
            color: accent.scale_alpha(alpha),
            width: HAIRLINE,
            radius: radius().into(),
        },
        shadow: Shadow {
            color: Color::BLACK.scale_alpha(0.3 * alpha),
            offset: Vector::new(0.0, 2.0),
            blur_radius: 8.0,
        },
        snap: false,
    }
}

pub fn modifier_card_style(theme: &Theme) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        background: Some(Background::Color(palette.background.base.color)),
        border: Border {
            color: line(theme),
            width: HAIRLINE,
            radius: radius().into(),
        },
        ..Default::default()
    }
}

pub fn modifier_active_card_style(theme: &Theme) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        background: Some(Background::Color(palette.background.base.color)),
        border: Border {
            color: palette.background.base.text.scale_alpha(0.6),
            width: HAIRLINE,
            radius: radius().into(),
        },
        ..Default::default()
    }
}

pub fn modifier_disabled_card_style(theme: &Theme) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        background: Some(Background::Color(palette.background.weakest.color)),
        text_color: Some(palette.background.base.text.scale_alpha(0.45)),
        border: Border {
            color: line(theme),
            width: HAIRLINE,
            radius: radius().into(),
        },
        ..Default::default()
    }
}

pub fn modifier_drop_indicator_style(theme: &Theme) -> container::Style {
    let palette = theme.extended_palette();
    container::Style {
        background: Some(Background::Color(palette.background.base.text)),
        ..Default::default()
    }
}

pub fn color_swatch_style(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |theme| container::Style {
        background: Some(Background::Color(color)),
        border: Border {
            color: line_strong(theme),
            width: HAIRLINE,
            radius: radius().into(),
        },
        ..Default::default()
    }
}

pub fn panel_divider_style(theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(line(theme))),
        ..Default::default()
    }
}

pub fn toast_dismiss_style(theme: &Theme, status: button::Status, alpha: f32) -> button::Style {
    let palette = theme.extended_palette();
    let background = match status {
        button::Status::Hovered | button::Status::Pressed => Some(Background::Color(
            palette.background.weak.color.scale_alpha(alpha),
        )),
        _ => None,
    };
    button::Style {
        background,
        border: iced::border::rounded(radius()),
        text_color: palette.background.base.text.scale_alpha(0.6 * alpha),
        ..Default::default()
    }
}

pub fn toast_action_style(theme: &Theme, status: button::Status, alpha: f32) -> button::Style {
    let style = modifier_add_button_style(theme, status);
    button::Style {
        background: style.background.map(|b| b.scale_alpha(alpha)),
        text_color: style.text_color.scale_alpha(alpha),
        border: Border {
            color: style.border.color.scale_alpha(alpha),
            ..style.border
        },
        ..style
    }
}
