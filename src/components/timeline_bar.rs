//! The scrubber row shown for animations and video: timeline, transport, and
//! the trim handles when a trim modifier is being edited, and the playback
//! speed.
//!
//! The speed picker's tooltip is emptied while its menu is open. Both are
//! overlays, and iced draws one overlay's text above the other's background,
//! so a tooltip left showing bled through the menu. The tooltip widget itself
//! stays, so the picker keeps its place in the tree and its menu stays open.

use std::time::Duration;

use iced::alignment::Vertical;
use iced::widget::tooltip::Position;
use iced::widget::{Space, container, pick_list, row, text, tooltip};
use iced::{Element, Length};

use crate::app::{EditMsg, Message, SPEEDS, Speed, TransportMsg};
use crate::keybinds::{Action, Keymap};
use crate::modifiers::ModifierParam;
use crate::styles::{BAR_HEIGHT, PAD, TOOLTIP_DELAY, bar_style, tooltip_style};
use crate::ui::{format_duration, format_duration_of, svg_button, with_tooltip_key};
use crate::widgets::timeline::{Timeline, TrimEdge};
use crate::widgets::value_slider::{Fmt, ValueSlider};

pub type TrimHandles = (usize, Duration, (f32, f32));

#[allow(clippy::too_many_arguments)]
pub fn view<'a>(
    total_frames: usize,
    position: f32,
    playing: bool,
    timestamp: Option<(Duration, Duration)>,
    volume: Option<f32>,
    muted: bool,
    speed: Speed,
    speed_menu_open: bool,
    keymap: &Keymap,
    trim: Option<TrimHandles>,
) -> Element<'a, Message> {
    let (play_pause_icon, play_pause_tooltip): (&'static [u8], &str) = if playing {
        (include_bytes!("../../assets/icons/pause.svg"), "Pause")
    } else {
        (include_bytes!("../../assets/icons/play.svg"), "Play")
    };

    let controls = row![
        with_tooltip_key(
            svg_button(
                include_bytes!("../../assets/icons/first.svg"),
                TransportMsg::FrameFirst.into()
            ),
            "First frame",
            Position::Top,
            keymap,
            Action::FrameFirst,
        ),
        with_tooltip_key(
            svg_button(
                include_bytes!("../../assets/icons/left.svg"),
                TransportMsg::FramePrev.into()
            ),
            "Previous frame",
            Position::Top,
            keymap,
            Action::FramePrev,
        ),
        with_tooltip_key(
            svg_button(play_pause_icon, TransportMsg::TogglePlayback.into()),
            play_pause_tooltip,
            Position::Top,
            keymap,
            Action::TogglePlayback,
        ),
        with_tooltip_key(
            svg_button(
                include_bytes!("../../assets/icons/right.svg"),
                TransportMsg::FrameNext.into()
            ),
            "Next frame",
            Position::Top,
            keymap,
            Action::FrameNext,
        ),
        with_tooltip_key(
            svg_button(
                include_bytes!("../../assets/icons/last.svg"),
                TransportMsg::FrameLast.into()
            ),
            "Last frame",
            Position::Top,
            keymap,
            Action::FrameLast,
        ),
    ]
    .align_y(Vertical::Center)
    .spacing(PAD);

    let mut timeline = Timeline::new(playing, position, total_frames, |i| {
        TransportMsg::FrameSeek(i).into()
    })
    .on_drag_start(TransportMsg::ScrubStart.into())
    .on_drag_end(TransportMsg::ScrubEnd.into());

    if let Some((index, duration, range)) = trim {
        timeline = timeline.trim(range, move |edge, frac| {
            let secs = duration.as_secs_f32() * frac;
            let param = match edge {
                TrimEdge::Start => ModifierParam::TrimStart(secs, duration),
                TrimEdge::End => ModifierParam::TrimEnd(secs, duration),
            };
            EditMsg::Update(index, param).into()
        });
    }

    let label = timestamp
        .map(|(ts, dur)| format!("{} – {}", format_duration_of(ts, dur), format_duration(dur)))
        .unwrap_or_default();

    let label_widget = container(text(label).size(11).font(crate::styles::MONO))
        .padding([2.0, PAD])
        .style(|theme: &iced::Theme| {
            let palette = theme.extended_palette();
            container::Style {
                text_color: Some(palette.background.base.text),
                background: Some(iced::Background::Color(palette.background.base.color)),
                border: iced::Border {
                    radius: crate::styles::radius().into(),
                    ..iced::Border::default()
                },
                ..Default::default()
            }
        });

    let picker = pick_list(SPEEDS, Some(speed), |s| TransportMsg::SetSpeed(s).into())
        .text_size(11)
        .font(crate::styles::MONO)
        .padding([2.0, PAD])
        .on_open(TransportMsg::SpeedMenu(true).into())
        .on_close(TransportMsg::SpeedMenu(false).into());
    let tip: Element<'a, Message> = if speed_menu_open {
        Space::new().into()
    } else {
        container(text("Playback speed").size(12))
            .padding(PAD)
            .style(tooltip_style)
            .into()
    };
    let speed_picker = tooltip(picker, tip, Position::Top).delay(TOOLTIP_DELAY);

    let mut bar = row![controls, timeline, label_widget, speed_picker]
        .height(Length::Fixed(BAR_HEIGHT))
        .width(Length::Fill)
        .align_y(Vertical::Center)
        .spacing(PAD);

    if let Some(level) = volume {
        let (icon, tooltip): (&'static [u8], &str) = if muted || level <= 0.0 {
            (
                include_bytes!("../../assets/icons/volume-mute.svg"),
                "Unmute",
            )
        } else {
            (include_bytes!("../../assets/icons/volume.svg"), "Mute")
        };
        let shown = if muted { 0.0 } else { level };
        let volume_control = row![
            with_tooltip_key(
                svg_button(icon, TransportMsg::ToggleMute.into()),
                tooltip,
                Position::Top,
                keymap,
                Action::ToggleMute,
            ),
            container(
                ValueSlider::new(shown * 100.0, 0.0..=200.0, |v| TransportMsg::SetVolume(
                    v / 100.0
                )
                .into())
                .step(1.0)
                .format(Fmt::num(0).suffix("%"))
                .on_change_end(TransportMsg::CommitVolume.into())
            )
            .width(Length::Fixed(90.0)),
        ]
        .align_y(Vertical::Center)
        .spacing(PAD);
        bar = bar.push(volume_control);
    }

    container(bar).padding([0.0, PAD]).style(bar_style).into()
}
