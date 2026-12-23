//! Element builders shared across the views: icon buttons, tooltips, and
//! duration formatting.
//!
//! A tooltip can show the keybinding for its action alongside the label. It
//! reads the binding from the live keymap rather than from a fixed string, so
//! a rebind in preferences shows up without touching the call site.

use std::time::Duration;

use iced::alignment::Vertical;
use iced::widget::svg::Handle;
use iced::widget::tooltip::Position;
use iced::widget::{button, container, row, svg, text, tooltip};
use iced::{Element, Length};

use crate::app::Message;
use crate::keybinds::{Action, Keymap};
use crate::styles::{
    BUTTON_SIZE, PAD, TOOLTIP_DELAY, icon_button_active_style, icon_button_style,
    key_chip_container_style, plain_icon_button_style, svg_inverse_style, svg_style, tooltip_style,
};

pub fn hex_color([r, g, b, a]: [u8; 4]) -> String {
    if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}

pub fn format_duration(d: Duration) -> String {
    format_duration_of(d, d)
}

pub fn format_duration_of(d: Duration, total: Duration) -> String {
    let ms = d.as_millis();
    let secs = ms / 1000;
    let mins = secs / 60;
    let secs = secs % 60;
    let rem = ms % 1000;
    if total.as_secs() >= 3600 {
        format!("{}:{:02}:{secs:02}.{rem:03}", mins / 60, mins % 60)
    } else {
        format!("{mins}:{secs:02}.{rem:03}")
    }
}

pub fn svg_button<'a>(icon: &'static [u8], msg: Message) -> Element<'a, Message> {
    button(
        svg(Handle::from_memory(icon))
            .style(svg_style)
            .width(Length::Fixed(BUTTON_SIZE))
            .height(Length::Fixed(BUTTON_SIZE)),
    )
    .padding(PAD)
    .style(icon_button_style)
    .on_press(msg)
    .into()
}

pub fn svg_button_active<'a>(icon: &'static [u8], msg: Message) -> Element<'a, Message> {
    button(
        svg(Handle::from_memory(icon))
            .style(svg_inverse_style)
            .width(Length::Fixed(BUTTON_SIZE))
            .height(Length::Fixed(BUTTON_SIZE)),
    )
    .padding(PAD)
    .style(icon_button_active_style)
    .on_press(msg)
    .into()
}

pub fn svg_button_plain<'a>(icon: &'static [u8], msg: Message) -> Element<'a, Message> {
    button(
        svg(Handle::from_memory(icon))
            .style(svg_style)
            .width(Length::Fixed(BUTTON_SIZE))
            .height(Length::Fixed(BUTTON_SIZE)),
    )
    .padding(PAD)
    .style(plain_icon_button_style)
    .on_press(msg)
    .into()
}

pub fn with_tooltip<'a>(
    content: impl Into<Element<'a, Message>>,
    label: impl ToString,
    position: Position,
) -> Element<'a, Message> {
    with_tooltip_delay(content, label, position, TOOLTIP_DELAY)
}

pub fn with_tooltip_delay<'a>(
    content: impl Into<Element<'a, Message>>,
    label: impl ToString,
    position: Position,
    delay: Duration,
) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(label.to_string()).size(12))
            .padding(PAD)
            .style(tooltip_style),
        position,
    )
    .delay(delay)
    .into()
}

pub fn with_tooltip_key<'a>(
    content: impl Into<Element<'a, Message>>,
    label: impl ToString,
    position: Position,
    keymap: &Keymap,
    action: Action,
) -> Element<'a, Message> {
    with_tooltip_keys(content, label, position, keymap, &[action])
}

pub fn with_tooltip_keys<'a>(
    content: impl Into<Element<'a, Message>>,
    label: impl ToString,
    position: Position,
    keymap: &Keymap,
    actions: &[Action],
) -> Element<'a, Message> {
    let chips: Vec<Element<'a, Message>> = actions
        .iter()
        .filter_map(|action| keymap.binding_for(action))
        .map(|kb| {
            container(text(kb.display_pretty()).size(11))
                .padding([2.0, 5.0])
                .style(key_chip_container_style)
                .into()
        })
        .collect();

    let body: Element<'a, Message> = if chips.is_empty() {
        text(label.to_string()).size(12).into()
    } else {
        row![
            text(label.to_string()).size(12),
            iced::widget::Row::with_children(chips).spacing(PAD * 0.5)
        ]
        .spacing(PAD * 1.5)
        .align_y(Vertical::Center)
        .into()
    };

    tooltip(
        content,
        container(body).padding(PAD).style(tooltip_style),
        position,
    )
    .delay(TOOLTIP_DELAY)
    .into()
}

pub fn svg_button_toggle<'a>(
    icon: &'static [u8],
    msg: Message,
    active: bool,
) -> Element<'a, Message> {
    if active {
        svg_button_active(icon, msg)
    } else {
        svg_button(icon, msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_show_hours_once_the_media_runs_an_hour() {
        let t = |s: f64| Duration::from_secs_f64(s);
        assert_eq!(format_duration(t(65.25)), "1:05.250");
        assert_eq!(format_duration(t(3599.0)), "59:59.000");
        assert_eq!(format_duration(t(3600.0)), "1:00:00.000");
        assert_eq!(format_duration(t(37_230.5)), "10:20:30.500");
        assert_eq!(format_duration_of(t(65.0), t(5400.0)), "0:01:05.000");
        assert_eq!(format_duration_of(t(65.0), t(600.0)), "1:05.000");
    }
}
