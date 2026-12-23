//! An on/off switch whose knob slides between its two ends.
//!
//! The switch follows the app's monochrome chrome: off is a hairline track
//! with a muted knob, on is a track filled with the text color and a knob in
//! the background color, the same inversion active buttons use. Corners follow
//! the rounded-corners preference: square by default, a pill when rounded.
//!
//! The value comes from the app, so the switch only asks for a change and then
//! animates toward whatever value the next view hands it. The position lives in
//! the widget's state and moves on each redraw frame until it reaches the
//! value, which means a change made elsewhere, by Reset for example, slides
//! too. A switch without a handler is disabled and drawn faded.

use std::time::{Duration, Instant};

use iced::advanced::widget::{Tree, tree};
use iced::advanced::{self, Clipboard, Layout, Shell, Widget, layout, renderer};
use iced::{
    Background, Border, Color, Element, Event, Length, Rectangle, Renderer, Size, Theme, mouse,
    window,
};

pub const WIDTH: f32 = 28.0;
pub const HEIGHT: f32 = 16.0;
const INSET: f32 = 3.0;
const DURATION: Duration = Duration::from_millis(140);

pub struct Toggle<'a, Message> {
    on: bool,
    on_toggle: Option<Box<dyn Fn(bool) -> Message + 'a>>,
}

pub fn toggle<'a, Message>(on: bool) -> Toggle<'a, Message> {
    Toggle {
        on,
        on_toggle: None,
    }
}

impl<'a, Message> Toggle<'a, Message> {
    pub fn on_toggle(mut self, f: impl Fn(bool) -> Message + 'a) -> Self {
        self.on_toggle = Some(Box::new(f));
        self
    }
}

struct State {
    position: f32,
    last_frame: Option<Instant>,
    pressed: bool,
}

impl State {
    fn step(&mut self, target: f32, now: Instant) -> bool {
        if self.position == target {
            self.last_frame = None;
            return false;
        }
        let elapsed = self.last_frame.map_or(Duration::from_millis(16), |last| {
            now.saturating_duration_since(last)
        });
        let step = elapsed.as_secs_f32() / DURATION.as_secs_f32();
        self.position = if target > self.position {
            (self.position + step).min(target)
        } else {
            (self.position - step).max(target)
        };
        self.last_frame = Some(now);
        true
    }
}

fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

impl<'a, Message> Widget<Message, Theme, Renderer> for Toggle<'a, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            position: if self.on { 1.0 } else { 0.0 },
            last_frame: None,
            pressed: false,
        })
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(WIDTH), Length::Fixed(HEIGHT))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, WIDTH, HEIGHT)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let target = if self.on { 1.0 } else { 0.0 };
        match event {
            Event::Window(window::Event::RedrawRequested(now)) => {
                if state.step(target, *now) {
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
                if cursor.is_over(layout.bounds()) =>
            {
                if let Some(on_toggle) = &self.on_toggle {
                    shell.publish(on_toggle(!self.on));
                    shell.capture_event();
                    state.pressed = true;
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) if state.pressed => {
                state.pressed = false;
                shell.capture_event();
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        if self.on_toggle.is_some() && cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let t = ease(tree.state.downcast_ref::<State>().position);
        let bounds = layout.bounds();
        let palette = theme.extended_palette();
        let ink = palette.background.base.text;
        let paper = palette.background.base.color;
        let enabled = self.on_toggle.is_some();
        let hovered = enabled && cursor.is_over(bounds);
        let fade = |c: Color| if enabled { c } else { c.scale_alpha(0.4) };

        let rounded = crate::styles::radius() > 0.0;
        let knob_size = HEIGHT - INSET * 2.0;
        let track_radius = if rounded { HEIGHT / 2.0 } else { 0.0 };
        let knob_radius = if rounded { knob_size / 2.0 } else { 0.0 };

        let off_border = if hovered {
            crate::styles::line_strong(theme).scale_alpha(2.0)
        } else {
            crate::styles::line_strong(theme)
        };
        let track_fill = mix(Color::TRANSPARENT, ink, t);
        let border = mix(off_border, ink, t);
        let knob = mix(crate::styles::muted_text(theme), paper, t);

        advanced::Renderer::fill_quad(
            renderer,
            renderer::Quad {
                bounds,
                border: Border {
                    color: fade(border),
                    width: crate::styles::HAIRLINE,
                    radius: track_radius.into(),
                },
                ..Default::default()
            },
            Background::Color(fade(track_fill)),
        );
        let travel = WIDTH - INSET * 2.0 - knob_size;
        advanced::Renderer::fill_quad(
            renderer,
            renderer::Quad {
                bounds: Rectangle {
                    x: bounds.x + INSET + travel * t,
                    y: bounds.y + INSET,
                    width: knob_size,
                    height: knob_size,
                },
                border: Border {
                    radius: knob_radius.into(),
                    ..Default::default()
                },
                ..Default::default()
            },
            Background::Color(fade(knob)),
        );
    }
}

impl<'a, Message: 'a> From<Toggle<'a, Message>> for Element<'a, Message, Theme, Renderer> {
    fn from(toggle: Toggle<'a, Message>) -> Self {
        Element::new(toggle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_harness::Harness;
    use iced::Point;

    #[test]
    fn a_click_asks_for_the_opposite_value() {
        let mut h = Harness::new(toggle(false).on_toggle(|v| v), Size::new(WIDTH, HEIGHT));
        assert_eq!(h.click(h.center()), [true]);
        let mut h = Harness::new(toggle(true).on_toggle(|v| v), Size::new(WIDTH, HEIGHT));
        assert_eq!(h.click(h.center()), [false]);
    }

    #[test]
    fn a_disabled_switch_and_a_click_beside_it_ask_for_nothing() {
        let mut h = Harness::new(toggle::<bool>(false), Size::new(WIDTH, HEIGHT));
        assert!(h.click(h.center()).is_empty());
        let mut h = Harness::new(
            iced::widget::row![
                toggle(false).on_toggle(|v| v),
                iced::widget::Space::new().width(40)
            ],
            Size::new(WIDTH + 40.0, HEIGHT),
        );
        assert!(h.click(Point::new(WIDTH + 20.0, HEIGHT / 2.0)).is_empty());
    }

    #[test]
    fn the_release_of_its_own_click_is_kept_from_the_card_around_it() {
        let mut h = Harness::new(toggle(false).on_toggle(|v| v), Size::new(WIDTH, HEIGHT));
        let release = Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));
        assert!(!h.send(release.clone(), h.center()).0, "a stray release");
        h.send(
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            h.center(),
        );
        assert!(h.send(release.clone(), Point::new(WIDTH * 4.0, 0.0)).0);
        assert!(
            !h.send(release, h.center()).0,
            "it held on after the release"
        );
    }

    #[test]
    fn the_knob_slides_over_the_duration_and_stops_at_the_value() {
        let mut state = State {
            position: 0.0,
            last_frame: None,
            pressed: false,
        };
        let start = Instant::now();
        assert!(state.step(1.0, start));
        let half = start + DURATION / 2;
        assert!(state.step(1.0, half));
        assert!(
            (0.4..0.75).contains(&state.position),
            "halfway through the slide the knob is at {}",
            state.position
        );
        assert!(state.step(1.0, half + DURATION));
        assert_eq!(state.position, 1.0);
        assert!(
            !state.step(1.0, half + DURATION * 2),
            "it kept animating at rest"
        );
        assert!(
            state.step(0.0, half + DURATION * 3),
            "it ignored a change back"
        );
        assert!(state.position < 1.0);
    }
}
