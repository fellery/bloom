//! The slider used for every numeric modifier parameter.
//!
//! Fmt carries how a value should read (decimals, sign, unit suffix) so the
//! number shown matches the quantity rather than the raw float. Track decides
//! whether the groove is a plain fill or a gradient, which lets a hue or
//! channel slider show the value it is selecting.
//! A plain fill grows from zero when the range spans it, marked by two ticks,
//! so a parameter at its neutral 0 reads as empty rather than half full, and
//! a negative value fills leftward from the mark.
//!
//! The value is editable as text as well as by dragging, so setting an exact
//! number does not mean landing the cursor on one pixel.
//!
//! A single click opens that text edit, so a double-click is caught on its
//! second press while the edit is still fresh: it puts the default back and
//! closes the edit instead of handing the press to the text field.

use iced::advanced::layout;
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{self, Clipboard, Layout, Shell, Widget};
use iced::gradient::Linear;
use iced::keyboard;
use iced::mouse;
use iced::{
    Background, Border, Color, Element, Event, Gradient, Length, Radians, Rectangle, Renderer,
    Size, Theme,
};

use crate::styles::radius;
use crate::widgets::field_editor;

#[derive(Debug, Clone, Copy)]
pub struct Fmt {
    decimals: u8,
    signed: bool,
    suffix: &'static str,
}

impl Fmt {
    pub const fn num(decimals: u8) -> Self {
        Self {
            decimals,
            signed: false,
            suffix: "",
        }
    }

    pub const fn signed(decimals: u8) -> Self {
        Self {
            decimals,
            signed: true,
            suffix: "",
        }
    }

    pub const fn suffix(mut self, suffix: &'static str) -> Self {
        self.suffix = suffix;
        self
    }

    fn render(&self, value: f32) -> String {
        let mut s = self.render_bare(value);
        s.push_str(self.suffix);
        s
    }

    fn render_bare(&self, value: f32) -> String {
        if self.signed {
            format!("{:+.*}", self.decimals as usize, value)
        } else {
            format!("{:.*}", self.decimals as usize, value)
        }
    }
}

const DRAG_THRESHOLD: f32 = 3.0;
const FINE_SENSITIVITY: f32 = 0.2;

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

static HUE_STOPS: [(f32, Color); 7] = [
    (0.0, rgb(1.0, 0.0, 0.0)),
    (1.0 / 6.0, rgb(1.0, 1.0, 0.0)),
    (2.0 / 6.0, rgb(0.0, 1.0, 0.0)),
    (3.0 / 6.0, rgb(0.0, 1.0, 1.0)),
    (4.0 / 6.0, rgb(0.0, 0.0, 1.0)),
    (5.0 / 6.0, rgb(1.0, 0.0, 1.0)),
    (1.0, rgb(1.0, 0.0, 0.0)),
];
static CYAN_RED: [(f32, Color); 2] = [(0.0, rgb(0.0, 0.8, 0.9)), (1.0, rgb(0.95, 0.15, 0.15))];
static MAGENTA_GREEN: [(f32, Color); 2] = [(0.0, rgb(0.9, 0.1, 0.8)), (1.0, rgb(0.1, 0.8, 0.2))];
static YELLOW_BLUE: [(f32, Color); 2] = [(0.0, rgb(0.95, 0.85, 0.1)), (1.0, rgb(0.15, 0.3, 0.95))];

const ZERO_TICK: f32 = 3.0;

#[derive(Debug, Clone, Copy)]
pub enum Track {
    Fill,
    Gradient(&'static [(f32, Color)]),
}

impl Track {
    pub fn hue() -> Self {
        Track::Gradient(&HUE_STOPS)
    }

    pub fn cyan_red() -> Self {
        Track::Gradient(&CYAN_RED)
    }

    pub fn magenta_green() -> Self {
        Track::Gradient(&MAGENTA_GREEN)
    }

    pub fn yellow_blue() -> Self {
        Track::Gradient(&YELLOW_BLUE)
    }
}

pub struct ValueSlider<Message> {
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    fmt: Fmt,
    track: Track,
    on_change: Box<dyn Fn(f32) -> Message>,
    on_change_end: Option<Message>,
    height: f32,
    text_size: f32,
    default: Option<f32>,
}

const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);

impl<Message> ValueSlider<Message> {
    pub fn reset_to(mut self, default: Option<f32>) -> Self {
        self.default = default;
        self
    }

    pub fn new(
        value: f32,
        range: std::ops::RangeInclusive<f32>,
        on_change: impl Fn(f32) -> Message + 'static,
    ) -> Self {
        Self {
            value,
            min: *range.start(),
            max: *range.end(),
            step: 0.0,
            fmt: Fmt::num(2),
            track: Track::Fill,
            on_change: Box::new(on_change),
            on_change_end: None,
            height: 16.0,
            text_size: 10.0,
            default: None,
        }
    }

    pub fn step(mut self, step: f32) -> Self {
        self.step = step;
        self
    }

    pub fn on_change_end(mut self, on_change_end: Message) -> Self {
        self.on_change_end = Some(on_change_end);
        self
    }

    pub fn format(mut self, fmt: Fmt) -> Self {
        self.fmt = fmt;
        self
    }

    pub fn track(mut self, track: Track) -> Self {
        self.track = track;
        self
    }

    fn allows_minus(&self) -> bool {
        self.min < 0.0
    }

    fn allows_decimal(&self) -> bool {
        self.fmt.decimals > 0
    }

    fn wheel_step(&self, fine: bool) -> f32 {
        let range = (self.max - self.min).max(0.0);
        match (fine, self.step > 0.0) {
            (true, true) => self.step,
            (true, false) => range / 1000.0,
            (false, true) => self.step.max(range / 100.0),
            (false, false) => range / 100.0,
        }
    }

    fn sanitize(&self, value: f32) -> f32 {
        let clamped = value.clamp(self.min, self.max);
        if self.step > 0.0 {
            let snapped = (clamped / self.step).round() * self.step;
            snapped.clamp(self.min, self.max)
        } else {
            clamped
        }
    }

    fn anchor(&self) -> Option<f32> {
        (self.min < 0.0 && self.max > 0.0).then_some(-self.min / (self.max - self.min))
    }

    fn fill_span(&self) -> (f32, f32) {
        let at = self.fraction();
        let from = self.anchor().unwrap_or(0.0);
        (from.min(at), from.max(at))
    }

    fn fill_radius(&self, r: f32) -> iced::border::Radius {
        let square = iced::border::Radius::default();
        match self.anchor() {
            Some(anchor) if self.fraction() > anchor => square.right(r),
            Some(_) => square.left(r),
            None => r.into(),
        }
    }

    fn fraction(&self) -> f32 {
        if self.max <= self.min {
            0.0
        } else {
            ((self.value - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
        }
    }

    fn value_at(&self, x: f32, bounds: Rectangle) -> f32 {
        let t = if bounds.width > 0.0 {
            ((x - bounds.x) / bounds.width).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.sanitize(self.min + t * (self.max - self.min))
    }
}

#[derive(Default)]
struct State {
    mode: Mode,
    shift: bool,
    ctrl: bool,
    opened_edit: Option<std::time::Instant>,
}

#[derive(Default)]
enum Mode {
    #[default]
    Idle,
    Pending {
        origin_x: f32,
    },
    Dragging {
        last_x: f32,
        accum: f32,
    },
    Editing {
        buffer: String,
        needs_focus: bool,
        original: f32,
    },
}

impl Mode {
    fn is_editing(&self) -> bool {
        matches!(self, Self::Editing { .. })
    }

    fn is_dragging(&self) -> bool {
        matches!(self, Self::Dragging { .. })
    }

    fn buffer(&self) -> &str {
        match self {
            Self::Editing { buffer, .. } => buffer,
            _ => "",
        }
    }
}

impl<Message> Widget<Message, Theme, Renderer> for ValueSlider<Message>
where
    Message: Clone,
{
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(field_editor::input("", self.text_size))]
    }

    fn diff(&self, tree: &mut Tree) {
        let buffer = tree.state.downcast_ref::<State>().mode.buffer().to_owned();
        tree.diff_children(&[field_editor::input(&buffer, self.text_size)]);
    }

    fn size(&self) -> Size<Length> {
        Size {
            width: Length::Fill,
            height: Length::Fixed(self.height),
        }
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let node = layout::atomic(limits, Length::Fill, self.height);
        let size = node.bounds().size();
        let buffer = tree.state.downcast_ref::<State>().mode.buffer().to_owned();
        let editor = field_editor::layout(tree, renderer, &buffer, self.text_size, size);
        layout::Node::with_children(size, vec![editor])
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();

        if let Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = event {
            let state = tree.state.downcast_mut::<State>();
            state.shift = modifiers.shift();
            state.ctrl = modifiers.control();
        }

        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && let Some(default) = self.default
            && cursor.is_over(bounds)
        {
            let state = tree.state.downcast_mut::<State>();
            if state.mode.is_editing()
                && state
                    .opened_edit
                    .is_some_and(|t| t.elapsed() <= DOUBLE_CLICK)
            {
                state.mode = Mode::Idle;
                state.opened_edit = None;
                let default = self.sanitize(default);
                if default != self.value {
                    shell.publish((self.on_change)(default));
                    self.publish_end(shell);
                }
                shell.invalidate_layout();
                shell.request_redraw();
                shell.capture_event();
                return;
            }
        }

        if tree.state.downcast_ref::<State>().mode.is_editing() {
            field_editor::update_editing(
                self, tree, event, layout, cursor, renderer, clipboard, shell, viewport,
            );
            return;
        }

        let state = tree.state.downcast_mut::<State>();

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if cursor.is_over(bounds)
                    && let Some(pos) = cursor.position()
                {
                    state.mode = Mode::Pending { origin_x: pos.x };
                    shell.capture_event();
                }
            }

            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => match state.mode {
                Mode::Pending { .. } => {
                    state.opened_edit = Some(std::time::Instant::now());
                    state.mode = Mode::Editing {
                        buffer: self.fmt.render_bare(self.value),
                        needs_focus: true,
                        original: self.value,
                    };
                    shell.invalidate_layout();
                    shell.request_redraw();
                    shell.capture_event();
                }
                Mode::Dragging { .. } => {
                    state.mode = Mode::Idle;
                    self.publish_end(shell);
                    shell.capture_event();
                }
                _ => {}
            },

            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                let shift = state.shift;
                match state.mode {
                    Mode::Pending { origin_x }
                        if (position.x - origin_x).abs() >= DRAG_THRESHOLD =>
                    {
                        let accum = if shift {
                            self.value
                        } else {
                            self.value_at(position.x, bounds)
                        };
                        state.mode = Mode::Dragging {
                            last_x: position.x,
                            accum,
                        };
                        shell.publish((self.on_change)(self.sanitize(accum)));
                        shell.capture_event();
                    }
                    Mode::Dragging { last_x, accum } => {
                        let sens = if shift { FINE_SENSITIVITY } else { 1.0 };
                        let range = self.max - self.min;
                        let new_accum = (accum
                            + (position.x - last_x) / bounds.width.max(1.0) * range * sens)
                            .clamp(self.min, self.max);
                        state.mode = Mode::Dragging {
                            last_x: position.x,
                            accum: new_accum,
                        };
                        let new = self.sanitize(new_accum);
                        if new != self.value {
                            shell.publish((self.on_change)(new));
                        }
                        shell.capture_event();
                    }
                    _ => {}
                }
            }

            Event::Mouse(mouse::Event::WheelScrolled { delta })
                if state.ctrl && cursor.is_over(bounds) =>
            {
                let lines = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => *y / 16.0,
                };
                let next = self.sanitize(self.value + lines * self.wheel_step(state.shift));
                if next != self.value {
                    shell.publish((self.on_change)(next));
                    self.publish_end(shell);
                }
                shell.capture_event();
            }

            _ => {}
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use advanced::Renderer as _;

        let state = tree.state.downcast_ref::<State>();
        let bounds = layout.bounds();
        let palette = theme.extended_palette();
        let is_hovered = cursor.is_over(bounds);
        let editing = state.mode.is_editing();
        let active = is_hovered || editing || state.mode.is_dragging();

        renderer.fill_quad(
            Quad {
                bounds,
                border: Border {
                    color: if editing {
                        palette.primary.base.color
                    } else {
                        Color::TRANSPARENT
                    },
                    width: 1.0,
                    radius: radius().into(),
                },
                ..Quad::default()
            },
            Background::Color(palette.background.weak.color),
        );

        if editing {
            field_editor::draw(
                tree,
                renderer,
                theme,
                style,
                layout,
                cursor,
                viewport,
                state.mode.buffer(),
                self.text_size,
            );
            return;
        }

        match self.track {
            Track::Fill => {
                let (from, to) = self.fill_span();
                let x0 = (bounds.x + bounds.width * from).round();
                let x1 = (bounds.x + bounds.width * to).round();
                if let Some(anchor) = self.anchor() {
                    let x = (bounds.x + bounds.width * anchor).round();
                    for y in [bounds.y, bounds.y + bounds.height - ZERO_TICK] {
                        renderer.fill_quad(
                            Quad {
                                bounds: Rectangle {
                                    x,
                                    y,
                                    width: crate::styles::HAIRLINE,
                                    height: ZERO_TICK,
                                },
                                ..Quad::default()
                            },
                            Background::Color(crate::styles::line_strong(theme).scale_alpha(2.0)),
                        );
                    }
                }
                if x1 > x0 {
                    renderer.fill_quad(
                        Quad {
                            bounds: Rectangle {
                                x: x0,
                                width: x1 - x0,
                                ..bounds
                            },
                            border: Border {
                                radius: self.fill_radius(radius()),
                                ..Border::default()
                            },
                            ..Quad::default()
                        },
                        Background::Color(if active {
                            palette.primary.base.color.scale_alpha(0.45)
                        } else {
                            palette.primary.base.color.scale_alpha(0.30)
                        }),
                    );
                }
            }
            Track::Gradient(stops) => {
                let mut linear = Linear::new(Radians(std::f32::consts::FRAC_PI_2));
                for (offset, color) in stops {
                    linear = linear.add_stop(*offset, *color);
                }
                renderer.fill_quad(
                    Quad {
                        bounds,
                        border: Border {
                            radius: radius().into(),
                            ..Border::default()
                        },
                        ..Quad::default()
                    },
                    Background::Gradient(Gradient::Linear(linear)),
                );

                let marker_x = (bounds.x + bounds.width * self.fraction())
                    .min(bounds.x + bounds.width - 2.0)
                    .max(bounds.x + 2.0);
                renderer.fill_quad(
                    Quad {
                        bounds: Rectangle {
                            x: marker_x - 2.0,
                            y: bounds.y,
                            width: 4.0,
                            height: bounds.height,
                        },
                        border: Border {
                            radius: 1.0.into(),
                            ..Border::default()
                        },
                        ..Quad::default()
                    },
                    Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.5)),
                );
                renderer.fill_quad(
                    Quad {
                        bounds: Rectangle {
                            x: marker_x - 1.0,
                            y: bounds.y + 1.0,
                            width: 2.0,
                            height: bounds.height - 2.0,
                        },
                        ..Quad::default()
                    },
                    Background::Color(Color::WHITE),
                );

                let label = self.fmt.render(self.value);
                let pill_w = label.chars().count() as f32 * self.text_size * 0.7 + 8.0;
                let pill_h = self.text_size + 4.0;
                renderer.fill_quad(
                    Quad {
                        bounds: Rectangle {
                            x: (bounds.center_x() - pill_w / 2.0).round(),
                            y: (bounds.center_y() - pill_h / 2.0).round(),
                            width: pill_w,
                            height: pill_h,
                        },
                        border: Border {
                            radius: 3.0.into(),
                            ..Border::default()
                        },
                        ..Quad::default()
                    },
                    Background::Color(palette.background.base.color.scale_alpha(0.7)),
                );
            }
        }

        let display = self.fmt.render(self.value);
        field_editor::draw_centered_text(
            renderer,
            &display,
            bounds,
            self.text_size,
            palette.background.base.text,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<State>();
        if state.mode.is_dragging() {
            mouse::Interaction::ResizingHorizontally
        } else if state.mode.is_editing() {
            mouse::Interaction::Text
        } else if cursor.is_over(layout.bounds()) {
            mouse::Interaction::ResizingHorizontally
        } else {
            mouse::Interaction::default()
        }
    }
}

impl<Message: Clone> ValueSlider<Message> {
    fn publish_buffer(&self, buffer: &str, shell: &mut Shell<'_, Message>) {
        if let Ok(parsed) = buffer.parse::<f32>() {
            shell.publish((self.on_change)(self.sanitize(parsed)));
        }
    }

    fn publish_end(&self, shell: &mut Shell<'_, Message>) {
        if let Some(on_change_end) = &self.on_change_end {
            shell.publish(on_change_end.clone());
        }
    }

    fn commit(&self, tree: &mut Tree, shell: &mut Shell<'_, Message>) {
        let buffer = tree.state.downcast_ref::<State>().mode.buffer().to_owned();
        self.publish_buffer(&buffer, shell);
        tree.state.downcast_mut::<State>().mode = Mode::Idle;
        self.publish_end(shell);
        shell.invalidate_layout();
        shell.request_redraw();
    }
}

impl<'a, Message> From<ValueSlider<Message>> for Element<'a, Message, Theme, Renderer>
where
    Message: Clone + 'a,
{
    fn from(widget: ValueSlider<Message>) -> Self {
        Self::new(widget)
    }
}

impl<Message: Clone> field_editor::FieldHost<Message> for ValueSlider<Message> {
    fn text_size(&self) -> f32 {
        self.text_size
    }

    fn buffer(tree: &Tree) -> String {
        tree.state.downcast_ref::<State>().mode.buffer().to_owned()
    }

    fn set_buffer(tree: &mut Tree, buffer: String) {
        if let Mode::Editing { buffer: slot, .. } = &mut tree.state.downcast_mut::<State>().mode {
            *slot = buffer;
        }
    }

    fn take_focus_request(tree: &mut Tree) -> Option<String> {
        match &mut tree.state.downcast_mut::<State>().mode {
            Mode::Editing {
                buffer,
                needs_focus,
                ..
            } if *needs_focus => {
                *needs_focus = false;
                Some(buffer.clone())
            }
            _ => None,
        }
    }

    fn set_idle(tree: &mut Tree) {
        tree.state.downcast_mut::<State>().mode = Mode::Idle;
    }

    fn original(tree: &Tree) -> Option<f32> {
        match tree.state.downcast_ref::<State>().mode {
            Mode::Editing { original, .. } => Some(original),
            _ => None,
        }
    }

    fn restore(&self, value: f32, shell: &mut Shell<'_, Message>) {
        shell.publish((self.on_change)(value));
        self.publish_end(shell);
    }

    fn filter(&self, input: String) -> String {
        field_editor::filter_number(&input, self.allows_decimal(), self.allows_minus(), 8)
    }

    fn publish_buffer(&self, buffer: &str, shell: &mut Shell<'_, Message>) {
        ValueSlider::publish_buffer(self, buffer, shell)
    }

    fn commit(&self, tree: &mut Tree, shell: &mut Shell<'_, Message>) {
        ValueSlider::commit(self, tree, shell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_harness::Harness;
    use iced::keyboard::key::Named;

    fn exposure(value: f32) -> ValueSlider<f32> {
        ValueSlider::new(value, -5.0..=5.0, |v| v).step(0.01)
    }

    #[test]
    fn a_range_across_zero_fills_from_zero_and_one_above_it_from_the_left() {
        assert_eq!(
            exposure(0.0).fill_span(),
            (0.5, 0.5),
            "neutral is not empty"
        );
        assert_eq!(exposure(2.5).fill_span(), (0.5, 0.75));
        assert_eq!(exposure(-5.0).fill_span(), (0.0, 0.5));
        let size = |v| ValueSlider::new(v, 0.0..=1.0, |v| v);
        assert_eq!(size(0.25).fill_span(), (0.0, 0.25));
        let lopsided = |v| ValueSlider::new(v, -1.0..=3.0, |v| v);
        assert_eq!(lopsided(0.0).fill_span(), (0.25, 0.25));
    }

    #[test]
    fn a_fill_from_zero_is_square_where_it_meets_zero() {
        let up = exposure(2.5).fill_radius(6.0);
        assert_eq!((up.top_left, up.top_right), (0.0, 6.0));
        let down = exposure(-2.5).fill_radius(6.0);
        assert_eq!((down.bottom_left, down.bottom_right), (6.0, 0.0));
        let size = ValueSlider::new(0.5, 0.0..=1.0, |v| v).fill_radius(6.0);
        assert_eq!((size.top_left, size.top_right), (6.0, 6.0));
    }

    #[test]
    fn a_double_click_puts_the_default_back() {
        let mut h = Harness::new(exposure(2.5).reset_to(Some(0.0)), Size::new(200.0, 16.0));
        let at = h.center();
        let first = h.click(at);
        assert!(first.is_empty(), "one click changed the value: {first:?}");
        let second = h.click(at);
        assert_eq!(second.first().copied(), Some(0.0), "{second:?}");

        let mut h = Harness::new(exposure(2.5), Size::new(200.0, 16.0));
        h.click(at);
        assert!(
            h.click(at).is_empty(),
            "a slider with no default must leave a double-click to the text field"
        );
    }

    #[test]
    fn the_wheel_scrolls_the_panel_unless_ctrl_is_held() {
        let mut h = Harness::new(exposure(0.0), Size::new(200.0, 16.0));
        let at = h.center();

        let (captured, sent) = h.wheel(1.0, at);
        assert!(
            !captured && sent.is_empty(),
            "a plain wheel over the slider changed it to {sent:?} instead of \
             letting the edit panel scroll"
        );

        h.modifiers(keyboard::Modifiers::CTRL);
        let (captured, sent) = h.wheel(1.0, at);
        assert!(captured, "Ctrl+wheel did not adjust the slider");
        let moved = sent.first().copied().unwrap_or_default();
        assert!(
            (moved - 0.1).abs() < 1e-4,
            "one notch moved a -5..5 slider to {moved}, not 1% of its range"
        );
    }

    #[test]
    fn escape_puts_back_the_value_from_before_typing() {
        let mut h = Harness::new(exposure(1.0), Size::new(200.0, 16.0));
        let at = h.center();
        h.modifiers(keyboard::Modifiers::SHIFT);
        h.click(at);
        h.modifiers(keyboard::Modifiers::default());
        h.rebuild(exposure(4.0));

        let (_, sent) = h.key(keyboard::Key::Named(Named::Escape));
        assert_eq!(
            sent.first().copied(),
            Some(1.0),
            "typing 4 then pressing Escape left the slider at 4"
        );
    }
}
