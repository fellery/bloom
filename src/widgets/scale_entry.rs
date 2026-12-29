//! The zoom percentage field, dragged to scrub or clicked to type.
//! A press starts in Pending rather than in Dragging. Releasing from there
//! opens the text editor, and moving 4px sideways first promotes it to a drag,
//! so one control handles both a click to type and a drag to scrub without the
//! two interfering.
//!
//! This is ScaleEntry rather than a NumberEntry because it reads and writes a
//! percentage over a stored fraction, and snaps to the zoom steps.

use iced::advanced::layout;
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{self, Clipboard, Layout, Shell, Widget};
use iced::mouse;
use iced::{Background, Border, Color, Element, Event, Length, Rectangle, Renderer, Size, Theme};

use crate::styles::radius;
use crate::wgpu::scale::percent_label;
use crate::widgets::field_editor;

pub struct ScaleEntry<Message> {
    value: f32,
    on_change: Box<dyn Fn(f32) -> Message>,
    width: f32,
    height: f32,
    text_size: f32,
    focused: bool,
}

impl<Message> ScaleEntry<Message> {
    pub fn new(value: f32, on_change: impl Fn(f32) -> Message + 'static) -> Self {
        Self {
            value,
            on_change: Box::new(on_change),
            width: 58.0,
            height: 24.0,
            text_size: 12.0,
            focused: false,
        }
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    fn pct_string(&self) -> String {
        format!("{}", (self.value * 100.0).round() as i32)
    }
}

#[derive(Default)]
enum State {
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

impl State {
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

impl<Message> Widget<Message, Theme, Renderer> for ScaleEntry<Message>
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
        let buffer = tree.state.downcast_ref::<State>().buffer().to_owned();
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
        let buffer = tree.state.downcast_ref::<State>().buffer().to_owned();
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

        if self.focused && !tree.state.downcast_ref::<State>().is_editing() {
            *tree.state.downcast_mut::<State>() = State::Editing {
                buffer: self.pct_string(),
                needs_focus: true,
                original: self.value,
            };
            shell.invalidate_layout();
            shell.request_redraw();
        }

        if tree.state.downcast_ref::<State>().is_editing() {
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
                    *state = State::Pending {
                        origin_x: pos.x,
                        origin_value: self.value,
                    };
                    shell.capture_event();
                }
            }

            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => match *state {
                State::Pending { origin_value, .. } => {
                    *state = State::Editing {
                        buffer: format!("{}", (origin_value * 100.0).round() as i32),
                        needs_focus: true,
                        original: origin_value,
                    };
                    shell.invalidate_layout();
                    shell.request_redraw();
                    shell.capture_event();
                }
                State::Dragging { .. } => {
                    *state = State::Idle;
                    shell.capture_event();
                }
                _ => {}
            },

            Event::Mouse(mouse::Event::CursorMoved { position }) => match *state {
                State::Pending {
                    origin_x,
                    origin_value,
                } => {
                    let delta_x = position.x - origin_x;
                    if delta_x.abs() >= 4.0 {
                        *state = State::Dragging {
                            origin_x,
                            origin_value,
                        };
                        let new_pct = (origin_value * 100.0 + delta_x).round().max(1.0);
                        shell.publish((self.on_change)(new_pct / 100.0));
                        shell.capture_event();
                    }
                }
                State::Dragging {
                    origin_x,
                    origin_value,
                } => {
                    let delta_x = position.x - origin_x;
                    let new_pct = (origin_value * 100.0 + delta_x).round().max(1.0);
                    shell.publish((self.on_change)(new_pct / 100.0));
                    shell.capture_event();
                }
                _ => {}
            },

            Event::Mouse(mouse::Event::WheelScrolled { delta }) if cursor.is_over(bounds) => {
                let lines = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => *y / 16.0,
                };
                let new_pct = ((self.value * 100.0).round() + lines).round().max(1.0);
                shell.publish((self.on_change)(new_pct / 100.0));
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
        let editing = state.is_editing();
        let is_active = cursor.is_over(bounds)
            || editing
            || state.is_dragging()
            || matches!(state, State::Pending { .. });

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

        let display = match state {
            State::Pending { .. } => self.pct_string(),
            _ => percent_label(self.value),
        };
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
        if state.is_dragging() {
            mouse::Interaction::ResizingHorizontally
        } else if state.is_editing() || cursor.is_over(layout.bounds()) {
            mouse::Interaction::Text
        } else {
            mouse::Interaction::default()
        }
    }
}

impl<Message: Clone> ScaleEntry<Message> {
    fn publish_buffer(&self, buffer: &str, shell: &mut Shell<'_, Message>) {
        if let Ok(pct) = buffer.parse::<u32>()
            && pct > 0
        {
            shell.publish((self.on_change)(pct as f32 / 100.0));
        }
    }

    fn commit(&self, tree: &mut Tree, shell: &mut Shell<'_, Message>) {
        let buffer = tree.state.downcast_ref::<State>().buffer().to_owned();
        self.publish_buffer(&buffer, shell);
        *tree.state.downcast_mut::<State>() = State::Idle;
        shell.invalidate_layout();
        shell.request_redraw();
    }
}

impl<'a, Message> From<ScaleEntry<Message>> for Element<'a, Message, Theme, Renderer>
where
    Message: Clone + 'a,
{
    fn from(widget: ScaleEntry<Message>) -> Self {
        Self::new(widget)
    }
}

impl<Message: Clone> field_editor::FieldHost<Message> for ScaleEntry<Message> {
    fn text_size(&self) -> f32 {
        self.text_size
    }

    fn buffer(tree: &Tree) -> String {
        tree.state.downcast_ref::<State>().buffer().to_owned()
    }

    fn set_buffer(tree: &mut Tree, buffer: String) {
        if let State::Editing { buffer: slot, .. } = tree.state.downcast_mut::<State>() {
            *slot = buffer;
        }
    }

    fn take_focus_request(tree: &mut Tree) -> Option<String> {
        match tree.state.downcast_mut::<State>() {
            State::Editing {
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
        *tree.state.downcast_mut::<State>() = State::Idle;
    }

    fn original(tree: &Tree) -> Option<f32> {
        match tree.state.downcast_ref::<State>() {
            State::Editing { original, .. } => Some(*original),
            _ => None,
        }
    }

    fn restore(&self, value: f32, shell: &mut Shell<'_, Message>) {
        shell.publish((self.on_change)(value));
    }

    fn filter(&self, input: String) -> String {
        field_editor::filter_number(&input, false, false, 4)
    }

    fn publish_buffer(&self, buffer: &str, shell: &mut Shell<'_, Message>) {
        ScaleEntry::publish_buffer(self, buffer, shell)
    }

    fn commit(&self, tree: &mut Tree, shell: &mut Shell<'_, Message>) {
        ScaleEntry::commit(self, tree, shell)
    }
}
