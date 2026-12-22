//! Toast notifications stacked in the corner.
//!
//! An entry outlives its notification's timeout, because the dismissal is
//! animated. `dismissing_at` starts the fade out and `is_gone` reports when it
//! has finished, which is when the app drops the entry. The app must keep
//! redrawing while `is_animating` returns true, since elapsed time drives the
//! fade and no message arrives to trigger a frame.
//!
//! Alpha multiplies the fade in and the fade out together, so a toast dismissed
//! before it finished arriving fades from wherever it had got to instead of
//! snapping to full opacity first.
//!
//! A toast can carry one action, a button that sends its message and dismisses
//! the toast. One that does never times out: it is asking the user something,
//! like whether to update, and should wait for an answer or a dismissal.
//!
//! The dismiss button names its toast by id, not by position: a tick can drop
//! an earlier toast between drawing the button and the click arriving, and an
//! index would then point at a neighbor.

use std::time::{Duration, Instant};

use iced::widget::svg::Handle;
use iced::widget::{button, column, container, row, svg, text};
use iced::{Alignment, Color, Element, Length, Padding};

use crate::app::Message;
use crate::easing::{ease_in_cubic, ease_out_cubic};
use crate::styles::{
    BUTTON_SIZE, PAD, TOAST_WIDTH, toast_action_style, toast_container_style, toast_dismiss_style,
};
use crate::widgets::slide_in::SlideIn;

const ANIM_SECS: f32 = 0.25;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationKind {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct Notification {
    pub kind: NotificationKind,
    pub message: String,
    pub action: Option<(String, Box<Message>)>,
}

impl Notification {
    pub fn info(message: impl Into<String>) -> Self {
        Self {
            kind: NotificationKind::Info,
            message: message.into(),
            action: None,
        }
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self {
            kind: NotificationKind::Warning,
            message: message.into(),
            action: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            kind: NotificationKind::Error,
            message: message.into(),
            action: None,
        }
    }

    pub fn with_action(mut self, label: impl Into<String>, message: Message) -> Self {
        self.action = Some((label.into(), Box::new(message)));
        self
    }

    fn timeout(&self) -> Option<Duration> {
        if self.action.is_some() {
            return None;
        }
        match self.kind {
            NotificationKind::Info => Some(Duration::from_secs(4)),
            NotificationKind::Warning | NotificationKind::Error => Some(Duration::from_secs(8)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NotificationEntry {
    pub id: u64,
    pub notification: Notification,
    pub pushed_at: Instant,
    pub dismissing_at: Option<Instant>,
}

impl NotificationEntry {
    pub fn new(notification: Notification) -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self {
            id: NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            notification,
            pushed_at: Instant::now(),
            dismissing_at: None,
        }
    }

    pub fn is_animating(&self) -> bool {
        self.pushed_at.elapsed().as_secs_f32() < ANIM_SECS || self.dismissing_at.is_some()
    }

    pub fn is_gone(&self, now: Instant) -> bool {
        self.dismissing_at
            .is_some_and(|d| now.duration_since(d).as_secs_f32() >= ANIM_SECS)
    }

    pub fn expire_if_due(&mut self, now: Instant) {
        if self.dismissing_at.is_none()
            && let Some(timeout) = self.notification.timeout()
            && now.duration_since(self.pushed_at) >= timeout
        {
            self.dismissing_at = Some(now);
        }
    }

    fn alpha(&self, now: Instant) -> f32 {
        let t_in = (now.duration_since(self.pushed_at).as_secs_f32() / ANIM_SECS).min(1.0);
        let fade_in = ease_out_cubic(t_in);
        let fade_out = self.dismissing_at.map_or(1.0, |d| {
            let t_out = (now.duration_since(d).as_secs_f32() / ANIM_SECS).min(1.0);
            1.0 - ease_in_cubic(t_out)
        });
        fade_in * fade_out
    }
}

pub fn view<'a>(notifications: &'a [NotificationEntry]) -> Element<'a, Message> {
    if notifications.is_empty() {
        return iced::widget::Space::new().into();
    }

    let now = Instant::now();
    let toasts: Vec<Element<'a, Message>> = notifications
        .iter()
        .map(|entry| {
            let alpha = entry.alpha(now);
            let offset_x = (1.0 - alpha) * (TOAST_WIDTH + PAD * 2.0);
            SlideIn::new(toast_view(entry.id, &entry.notification, alpha), offset_x).into()
        })
        .collect();

    container(column(toasts).spacing(PAD).align_x(Alignment::End))
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(iced::alignment::Horizontal::Right)
        .align_y(iced::alignment::Vertical::Bottom)
        .padding(Padding {
            top: 0.0,
            right: PAD * 2.0,
            bottom: PAD * 2.0,
            left: 0.0,
        })
        .clip(true)
        .into()
}

fn toast_view(id: u64, n: &Notification, alpha: f32) -> Element<'_, Message> {
    let (icon_bytes, accent_fn): (&'static [u8], fn(&iced::Theme) -> Color) = match n.kind {
        NotificationKind::Info => (
            include_bytes!("../../assets/icons/check.svg"),
            |t: &iced::Theme| t.extended_palette().success.base.color,
        ),
        NotificationKind::Warning => (
            include_bytes!("../../assets/icons/info.svg"),
            |t: &iced::Theme| t.extended_palette().warning.base.color,
        ),
        NotificationKind::Error => (
            include_bytes!("../../assets/icons/error.svg"),
            |t: &iced::Theme| t.extended_palette().danger.base.color,
        ),
    };

    let icon = svg(Handle::from_memory(icon_bytes))
        .style(move |theme, _| iced::widget::svg::Style {
            color: Some(accent_fn(theme).scale_alpha(alpha)),
        })
        .width(Length::Fixed(BUTTON_SIZE))
        .height(Length::Fixed(BUTTON_SIZE));

    let dismiss = button(
        svg(Handle::from_memory(include_bytes!(
            "../../assets/icons/close.svg"
        )))
        .style(move |theme: &iced::Theme, _| iced::widget::svg::Style {
            color: Some(
                theme
                    .extended_palette()
                    .background
                    .base
                    .text
                    .scale_alpha(0.6 * alpha),
            ),
        })
        .width(Length::Fixed(BUTTON_SIZE))
        .height(Length::Fixed(BUTTON_SIZE)),
    )
    .on_press(Message::DismissNotification(id))
    .style(move |theme, status| toast_dismiss_style(theme, status, alpha))
    .padding(PAD);

    let mut body = row![
        icon,
        text(n.message.as_str()).size(13.0).width(Length::Fill)
    ]
    .spacing(PAD)
    .width(Length::Fill)
    .align_y(Alignment::Center);
    if let Some((label, _)) = &n.action {
        body = body.push(
            button(text(label.as_str()).size(12.0))
                .on_press(Message::NotificationAction(id))
                .style(move |theme, status| toast_action_style(theme, status, alpha))
                .padding([PAD * 0.8, PAD * 2.0]),
        );
    }

    container(body.push(dismiss))
        .padding([PAD, PAD * 1.5])
        .style(move |theme| toast_container_style(theme, accent_fn(theme), alpha))
        .width(Length::Fixed(TOAST_WIDTH))
        .into()
}
