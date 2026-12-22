//! A compact numeric field, dragged to scrub or clicked to type.
//! A press starts in Pending rather than in Dragging. Releasing from there
//! opens the text editor, and moving 4px sideways first promotes it to a drag,
//! so one control handles both a click to type and a drag to scrub without the
//! two interfering.

use iced::advanced::layout;
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{self, Clipboard, Layout, Shell, Widget};
use iced::mouse;
use iced::{Background, Border, Color, Element, Event, Length, Rectangle, Renderer, Size, Theme};

use crate::styles::radius;
use crate::widgets::field_editor;

pub struct NumberEntry<Message> {
    value: f32,
    on_change: Box<dyn Fn(f32) -> Message>,
    min: f32,
    max: f32,
    step: f32,
    drag_per_px: f32,
    suffix: &'static str,
    width: f32,
    height: f32,
    text_size: f32,
}

impl<Message> NumberEntry<Message> {
    pub fn new(value: f32, on_change: impl Fn(f32) -> Message + 'static) -> Self {
        Self {
            value,
            on_change: Box::new(on_change),
            min: 0.0,
            max: f32::INFINITY,
            step: 1.0,
            drag_per_px: 1.0,
            suffix: "",
            width: 58.0,
            height: 24.0,
            text_size: 12.0,
        }
    }

    pub fn range(mut self, min: f32, max: f32) -> Self {
        self.min = min;
        self.max = max;
        self
    }

    pub fn step(mut self, step: f32) -> Self {
        self.step = step;
        self
    }

    pub fn drag_per_px(mut self, v: f32) -> Self {
        self.drag_per_px = v;
        self
    }

    pub fn suffix(mut self, suffix: &'static str) -> Self {
        self.suffix = suffix;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    fn clamp(&self, v: f32) -> f32 {
        v.clamp(self.min, self.max)
    }

    fn display_value(&self) -> String {
        if self.step.fract() == 0.0 {
            format!("{}", self.value.round() as i64)
        } else {
            format!("{:.1}", self.value)
        }
    }

    fn filter(&self, s: String) -> String {
        field_editor::filter_number(&s, self.step.fract() != 0.0, self.min < 0.0, 6)
    }
}

#[derive(Default)]
struct State {
    mode: Mode,
    ctrl: bool,
}

#[derive(Default)]
enum Mode {
    #[default]
    Idle,
    Pending {
        origin_x: f32,
        origin_value: f32,
    },
    Dragging {
        origin_x: f32,
        origin_value: f32,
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

impl<Message> Widget<Message, Theme, Renderer> for NumberEntry<Message>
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
            width: Length::Fixed(self.width),
            height: Length::Fixed(self.height),
        }
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let bounds = layout::atomic(limits, self.width, self.height);
        let buffer = tree.state.downcast_ref::<State>().mode.buffer().to_owned();
        let editor = field_editor::layout(tree, renderer, &buffer, self.text_size, bounds.size());
        layout::Node::with_children(bounds.size(), vec![editor])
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

        if let Event::Keyboard(iced::keyboard::Event::ModifiersChanged(modifiers)) = event {
            tree.state.downcast_mut::<State>().ctrl = modifiers.control();
        }

        if tree.state.downcast_ref::<State>().mode.is_editing() {
            field_editor::update_editing(
                self, tree, event, layout, cursor, renderer, clipboard, shell, viewport,
            );
            return;
        }

        let ctrl = tree.state.downcast_ref::<State>().ctrl;
        let state = &mut tree.state.downcast_mut::<State>().mode;

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if cursor.is_over(bounds)
                    && let Some(pos) = cursor.position()
                {
                    *state = Mode::Pending {
                        origin_x: pos.x,
                        origin_value: self.value,
                    };
                    shell.capture_event();
                }
            }

            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => match *state {
                Mode::Pending { .. } => {
                    *state = Mode::Editing {
                        buffer: self.display_value(),
                        needs_focus: true,
                        original: self.value,
                    };
                    shell.invalidate_layout();
                    shell.request_redraw();
                    shell.capture_event();
                }
                Mode::Dragging { .. } => {
                    *state = Mode::Idle;
                    shell.capture_event();
                }
                _ => {}
            },

            Event::Mouse(mouse::Event::CursorMoved { position }) => match *state {
                Mode::Pending {
                    origin_x,
                    origin_value,
                } => {
                    let delta_x = position.x - origin_x;
                    if delta_x.abs() >= 4.0 {
                        *state = Mode::Dragging {
                            origin_x,
                            origin_value,
                        };
                        let v = self.clamp(origin_value + delta_x * self.drag_per_px);
                        shell.publish((self.on_change)(v));
                        shell.capture_event();
                    }
                }
                Mode::Dragging {
                    origin_x,
                    origin_value,
                } => {
                    let delta_x = position.x - origin_x;
                    let v = self.clamp(origin_value + delta_x * self.drag_per_px);
                    shell.publish((self.on_change)(v));
                    shell.capture_event();
                }
                _ => {}
            },

            Event::Mouse(mouse::Event::WheelScrolled { delta })
                if ctrl && cursor.is_over(bounds) =>
            {
                let lines = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => *y / 16.0,
                };
                let v = self.clamp(self.value + lines * self.step);
                if v != self.value {
                    shell.publish((self.on_change)(v));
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

        let state = &tree.state.downcast_ref::<State>().mode;
        let bounds = layout.bounds();
        let palette = theme.extended_palette();
        let editing = state.is_editing();
        let is_active = cursor.is_over(bounds)
            || editing
            || state.is_dragging()
            || matches!(state, Mode::Pending { .. });

        if is_active {
            renderer.fill_quad(
                Quad {
                    bounds,
                    border: Border {
                        color: if editing {
                            palette.primary.base.color
                        } else {
                            Color::TRANSPARENT
                        },
                        width: 1.5,
                        radius: radius().into(),
                    },
                    ..Quad::default()
                },
                Background::Color(palette.background.weak.color),
            );
        }

        if editing {
            field_editor::draw(
                tree,
                renderer,
                theme,
                style,
                layout,
                cursor,
                viewport,
                state.buffer(),
                self.text_size,
            );
            return;
        }

        let display = format!("{}{}", self.display_value(), self.suffix);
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
        let state = &tree.state.downcast_ref::<State>().mode;
        if state.is_dragging() {
            mouse::Interaction::ResizingHorizontally
        } else if state.is_editing() || cursor.is_over(layout.bounds()) {
            mouse::Interaction::Text
        } else {
            mouse::Interaction::default()
        }
    }
}

impl<Message: Clone> NumberEntry<Message> {
    fn publish_buffer(&self, buffer: &str, shell: &mut Shell<'_, Message>) {
        if let Ok(v) = buffer.parse::<f32>() {
            shell.publish((self.on_change)(self.clamp(v)));
        }
    }

    fn commit(&self, tree: &mut Tree, shell: &mut Shell<'_, Message>) {
        let buffer = tree.state.downcast_ref::<State>().mode.buffer().to_owned();
        self.publish_buffer(&buffer, shell);
        tree.state.downcast_mut::<State>().mode = Mode::Idle;
        shell.invalidate_layout();
        shell.request_redraw();
    }
}

impl<'a, Message> From<NumberEntry<Message>> for Element<'a, Message, Theme, Renderer>
where
    Message: Clone + 'a,
{
    fn from(widget: NumberEntry<Message>) -> Self {
        Self::new(widget)
    }
}

impl<Message: Clone> field_editor::FieldHost<Message> for NumberEntry<Message> {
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
        match &tree.state.downcast_ref::<State>().mode {
            Mode::Editing { original, .. } => Some(*original),
            _ => None,
        }
    }

    fn restore(&self, value: f32, shell: &mut Shell<'_, Message>) {
        shell.publish((self.on_change)(value));
    }

    fn filter(&self, input: String) -> String {
        NumberEntry::filter(self, input)
    }

    fn publish_buffer(&self, buffer: &str, shell: &mut Shell<'_, Message>) {
        NumberEntry::publish_buffer(self, buffer, shell)
    }

    fn commit(&self, tree: &mut Tree, shell: &mut Shell<'_, Message>) {
        NumberEntry::commit(self, tree, shell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_harness::Harness;
    use iced::keyboard::{Key, Modifiers, key::Named};

    fn width(value: f32) -> NumberEntry<f32> {
        NumberEntry::new(value, |v| v).range(1.0, 8000.0).step(1.0)
    }

    #[test]
    fn the_wheel_scrolls_the_panel_unless_ctrl_is_held() {
        let mut h = Harness::new(width(100.0), Size::new(80.0, 20.0));
        let at = h.center();

        let (captured, sent) = h.wheel(1.0, at);
        assert!(
            !captured && sent.is_empty(),
            "a plain wheel over the field changed it to {sent:?} instead of \
             letting the edit panel scroll"
        );

        h.modifiers(Modifiers::CTRL);
        let (_, sent) = h.wheel(1.0, at);
        assert_eq!(sent, [101.0], "Ctrl+wheel did not step the field");
    }

    #[test]
    fn escape_puts_back_the_value_from_before_typing() {
        let mut h = Harness::new(width(100.0), Size::new(80.0, 20.0));
        let at = h.center();
        h.click(at);
        h.rebuild(width(4.0));

        let (_, sent) = h.key(Key::Named(Named::Escape));
        assert_eq!(
            sent,
            [100.0],
            "typing 4 then pressing Escape left the field at 4"
        );
    }
}
