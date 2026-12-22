//! The freehand brush overlay, drawn over the viewport.
//!
//! Points are recorded as uv of the drawing stage's input, which is the space
//! its layer is built in, so a stroke stays put across pan and zoom and lands
//! where it was drawn even when a crop or resize follows the drawing. The brush cursor is sized by converting the brush width
//! through the same transform, rather than by scaling a screen radius.
//!
//! Shift-click draws a straight line from the end of the last stroke, taken
//! from the drawing itself rather than remembered here, so an undo moves the
//! start of the next line back with it.
//!
//! Alt-click picks the color under the cursor into the brush instead of
//! painting, and the brush circle gives way to a crosshair while Alt is held.
//! The pick is an edit like any other, so it can be undone.
//!
//! In shape mode a press only remembers where the drag began. The shape starts
//! once the cursor has moved, so a click leaves no dot, and every move after
//! that sets its far corner. Pressing or releasing Shift mid-drag re-sends the
//! corner so the square or 45 degree snap follows the key straight away. The
//! cursor is a crosshair, since a shape is placed by its corners, not a brush.
//!
//! Points closer together than MIN_POINT_DIST are dropped. The stroke stays
//! continuous under a fast cursor anyway, because the raster walks the segment
//! between consecutive points and stamps a dab every brush spacing. Keeping
//! every cursor event only made long strokes more expensive to re-raster.

use glam::{Vec2, vec2};
use iced::advanced::Renderer as _;
use iced::advanced::graphics::geometry::{
    Frame, LineDash, Path, Renderer as GeometryRenderer, Stroke,
};
use iced::advanced::layout;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget};
use iced::keyboard;
use iced::mouse;
use iced::{Color, Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector};

use crate::app::{EditMsg, Message};
use crate::modifiers::ModifierParam;
use crate::modifiers::kinds::Pen;
use crate::wgpu::view_program::ViewProgram;
use crate::widgets::viewport_nav::{self, NavState};

const MIN_POINT_DIST: f32 = 1.5;
const OUTLINE: Color = Color {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.6,
};

#[derive(Default)]
struct State {
    drawing: bool,
    last_screen: Vec2,
    shift: bool,
    alt: bool,
    shape_from: Option<[f32; 2]>,
    shape_started: bool,
    last_uv: [f32; 2],
    nav: NavState,
}

pub struct DrawOverlay {
    program: ViewProgram,
    modifier_idx: usize,
    pen: Pen,
    last_point: Option<[f32; 2]>,
    erasing: bool,
    shapes: bool,
}

impl DrawOverlay {
    pub fn new(
        program: ViewProgram,
        modifier_idx: usize,
        pen: Pen,
        last_point: Option<[f32; 2]>,
    ) -> Self {
        Self {
            program,
            modifier_idx,
            pen,
            last_point,
            erasing: false,
            shapes: false,
        }
    }

    pub fn shapes(mut self, shapes: bool) -> Self {
        self.shapes = shapes;
        self
    }

    fn shape_end(&self, state: &State) -> Message {
        EditMsg::Update(
            self.modifier_idx,
            ModifierParam::DrawingShapeEnd(state.last_uv, state.shift),
        )
        .into()
    }

    pub fn erasing(mut self, erasing: bool) -> Self {
        self.erasing = erasing;
        self
    }

    fn shows_brush(&self, local: Vec2) -> bool {
        self.stroke_point(local)
            .and_then(|uv| self.brush_screen_radius(uv))
            .is_some()
    }

    fn brush_screen_radius(&self, uv: Vec2) -> Option<f32> {
        let len = self
            .program
            .stage_length_on_screen(self.modifier_idx, uv, self.pen.size)?;
        Some((len * 0.5).max(1.0))
    }

    fn stroke_point(&self, screen: Vec2) -> Option<Vec2> {
        self.program.screen_to_stage_uv(self.modifier_idx, screen)
    }
}

impl Widget<Message, Theme, Renderer> for DrawOverlay {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size {
            width: Length::Fill,
            height: Length::Fill,
        }
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.max())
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
        let bounds = layout.bounds();
        let local = cursor.position_in(bounds).map(|p| vec2(p.x, p.y));

        if !state.drawing
            && viewport_nav::handle(&mut state.nav, event, bounds, cursor, true, shell)
        {
            shell.request_redraw();
            return;
        }

        if let Event::Keyboard(keyboard::Event::ModifiersChanged(m)) = event {
            let shift_changed = state.shift != m.shift();
            state.shift = m.shift();
            state.alt = m.alt();
            if shift_changed && state.drawing && state.shape_started {
                shell.publish(self.shape_end(state));
                shell.request_redraw();
            }
            return;
        }

        let Event::Mouse(mouse_event) = event else {
            return;
        };

        match mouse_event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let Some(local) = local else { return };
                if state.alt && !self.erasing {
                    shell.publish(EditMsg::PickColor(self.modifier_idx, local.x, local.y).into());
                    shell.capture_event();
                    return;
                }
                let Some(doc_uv) = self.program.screen_to_image_uv(local) else {
                    return;
                };
                if !(0.0..=1.0).contains(&doc_uv.x) || !(0.0..=1.0).contains(&doc_uv.y) {
                    return;
                }
                let Some(uv) = self.stroke_point(local) else {
                    return;
                };
                state.drawing = true;
                state.last_screen = local;
                if self.shapes {
                    state.shape_from = Some([uv.x, uv.y]);
                    state.shape_started = false;
                    shell.capture_event();
                    return;
                }
                let start = match self.last_point {
                    Some(p) if state.shift => p,
                    _ => [uv.x, uv.y],
                };
                let begin = if self.erasing {
                    ModifierParam::DrawingEraseStart(start, self.pen)
                } else {
                    ModifierParam::DrawingStrokeStart(start, self.pen)
                };
                shell.publish(EditMsg::Update(self.modifier_idx, begin).into());
                if start != [uv.x, uv.y] {
                    shell.publish(
                        EditMsg::Update(
                            self.modifier_idx,
                            ModifierParam::DrawingStrokeExtend([uv.x, uv.y]),
                        )
                        .into(),
                    );
                }
                shell.capture_event();
                shell.request_redraw();
            }
            mouse::Event::CursorMoved { .. } => {
                let Some(local) = local else { return };
                if state.drawing && self.shapes {
                    if let Some(from) = state.shape_from
                        && (state.shape_started
                            || (local - state.last_screen).length() >= MIN_POINT_DIST)
                        && let Some(uv) = self.stroke_point(local)
                    {
                        if !state.shape_started {
                            state.shape_started = true;
                            shell.publish(
                                EditMsg::Update(
                                    self.modifier_idx,
                                    ModifierParam::DrawingShapeStart(from, self.pen),
                                )
                                .into(),
                            );
                        }
                        state.last_uv = [uv.x, uv.y];
                        shell.publish(self.shape_end(state));
                    }
                    shell.capture_event();
                } else if state.drawing {
                    if (local - state.last_screen).length() >= MIN_POINT_DIST
                        && let Some(uv) = self.stroke_point(local)
                    {
                        state.last_screen = local;
                        shell.publish(
                            EditMsg::Update(
                                self.modifier_idx,
                                ModifierParam::DrawingStrokeExtend([uv.x, uv.y]),
                            )
                            .into(),
                        );
                    }
                    shell.capture_event();
                }
                shell.request_redraw();
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) if state.drawing => {
                state.drawing = false;
                state.shape_from = None;
                state.shape_started = false;
                shell.capture_event();
                shell.request_redraw();
            }
            _ => {}
        }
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
        if let Some(nav) = state.nav.interaction() {
            return nav;
        }
        let inside = cursor.position_in(layout.bounds());
        if inside.is_some() && (self.shapes || state.alt && !self.erasing && !state.drawing) {
            return mouse::Interaction::Crosshair;
        }
        let over_brush = inside.is_some_and(|p| self.shows_brush(vec2(p.x, p.y)));
        if state.drawing || over_brush {
            mouse::Interaction::Hidden
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        if self.shapes || tree.state.downcast_ref::<State>().alt && !self.erasing {
            return;
        }
        let bounds = layout.bounds();
        let Some(pos) = cursor.position_in(bounds) else {
            return;
        };
        let Some(uv) = self.stroke_point(vec2(pos.x, pos.y)) else {
            return;
        };
        let Some(radius) = self.brush_screen_radius(uv) else {
            return;
        };

        let mut frame = Frame::new(renderer, bounds.size());
        let center = Point::new(pos.x, pos.y);
        let circle = Path::circle(center, radius);
        frame.stroke(
            &circle,
            Stroke::default().with_color(OUTLINE).with_width(2.5),
        );
        let ring = if self.erasing {
            Stroke {
                line_dash: LineDash {
                    segments: &[4.0, 3.0],
                    offset: 0,
                },
                ..Stroke::default().with_color(Color::WHITE)
            }
        } else {
            Stroke::default().with_color(Color::from_rgb(
                self.pen.color[0],
                self.pen.color[1],
                self.pen.color[2],
            ))
        };
        frame.stroke(&circle, ring.with_width(1.0));

        let geometry = frame.into_geometry();
        renderer.with_translation(Vector::new(bounds.x, bounds.y), |renderer| {
            renderer.draw_geometry(geometry);
        });
    }
}

impl<'a> From<DrawOverlay> for Element<'a, Message> {
    fn from(overlay: DrawOverlay) -> Self {
        Element::new(overlay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modifiers::kinds::Drawing;
    use crate::modifiers::{Modifier, ModifierKind};
    use crate::wgpu::media::image_data::ImageData;
    use crate::widgets::test_harness::Harness;

    fn program() -> ViewProgram {
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(vec![0u8; 400 * 300 * 4], 400, 300));
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Drawing(Drawing::default())));
        p.set_bounds(Rectangle::new(Point::ORIGIN, Size::new(400.0, 300.0)));
        p.fit();
        p
    }

    fn pen() -> Pen {
        Pen {
            size: 10.0,
            color: [1.0; 3],
            ..Pen::default()
        }
    }

    fn params(msgs: Vec<Message>) -> Vec<ModifierParam> {
        msgs.into_iter()
            .filter_map(|m| match m {
                Message::Edit(EditMsg::Update(0, p)) => Some(p),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn shift_click_draws_a_line_from_the_end_of_the_last_stroke() {
        let p = program();
        let at = p.image_uv_to_screen(vec2(0.75, 0.5)).unwrap();
        let at = Point::new(at.x, at.y);
        let mut h = Harness::new(
            DrawOverlay::new(p.clone(), 0, pen(), Some([0.25, 0.5])),
            Size::new(400.0, 300.0),
        );
        h.modifiers(keyboard::Modifiers::SHIFT);
        let sent = params(h.click(at));
        assert!(
            matches!(sent.as_slice(), [
                ModifierParam::DrawingStrokeStart([0.25, 0.5], _),
                ModifierParam::DrawingStrokeExtend([x, _]),
            ] if (x - 0.75).abs() < 1e-3),
            "{sent:?}"
        );

        let mut h = Harness::new(
            DrawOverlay::new(p, 0, pen(), Some([0.25, 0.5])),
            Size::new(400.0, 300.0),
        );
        let sent = params(h.click(at));
        assert!(
            matches!(sent.as_slice(), [ModifierParam::DrawingStrokeStart([x, _], _)] if (x - 0.75).abs() < 1e-3),
            "a plain click must start a new stroke where it lands: {sent:?}"
        );
    }

    #[test]
    fn alt_click_picks_a_color_instead_of_painting() {
        let mut h = Harness::new(
            DrawOverlay::new(program(), 0, pen(), None),
            Size::new(400.0, 300.0),
        );
        h.modifiers(keyboard::Modifiers::ALT);
        assert_eq!(h.interaction(h.center()), mouse::Interaction::Crosshair);
        let at = h.center();
        let sent = h.click(at);
        assert!(
            matches!(sent.as_slice(), [Message::Edit(EditMsg::PickColor(0, x, y))] if *x == at.x && *y == at.y),
            "{sent:?}"
        );
    }

    #[test]
    fn a_shape_starts_on_the_first_move_and_follows_shift() {
        let mut h = Harness::new(
            DrawOverlay::new(program(), 0, pen(), None).shapes(true),
            Size::new(400.0, 300.0),
        );
        assert_eq!(h.interaction(h.center()), mouse::Interaction::Crosshair);
        let at = h.center();
        assert!(params(h.click(at)).is_empty(), "a click left a shape");

        let press = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
        let moved = |p: Point| Event::Mouse(mouse::Event::CursorMoved { position: p });
        assert!(params(h.send(press, at).1).is_empty());
        let to = Point::new(at.x + 40.0, at.y + 20.0);
        let sent = params(h.send(moved(to), to).1);
        assert!(
            matches!(
                sent.as_slice(),
                [
                    ModifierParam::DrawingShapeStart([x0, _], _),
                    ModifierParam::DrawingShapeEnd([x1, _], false)
                ] if (x0 - 0.5).abs() < 1e-3 && (x1 - 0.6).abs() < 1e-3
            ),
            "{sent:?}"
        );
        let sent = params(
            h.send(
                Event::Keyboard(keyboard::Event::ModifiersChanged(
                    keyboard::Modifiers::SHIFT,
                )),
                to,
            )
            .1,
        );
        assert!(
            matches!(sent.as_slice(), [ModifierParam::DrawingShapeEnd([x, _], true)] if (x - 0.6).abs() < 1e-3),
            "pressing Shift mid-drag did not re-snap: {sent:?}"
        );
    }

    #[test]
    fn the_eraser_starts_erase_strokes_even_with_alt_held() {
        let mut h = Harness::new(
            DrawOverlay::new(program(), 0, pen(), None).erasing(true),
            Size::new(400.0, 300.0),
        );
        h.modifiers(keyboard::Modifiers::ALT);
        assert_eq!(h.interaction(h.center()), mouse::Interaction::Hidden);
        let sent = h.click(h.center());
        assert!(
            matches!(
                sent.as_slice(),
                [Message::Edit(EditMsg::Update(
                    0,
                    ModifierParam::DrawingEraseStart(..)
                ))]
            ),
            "{sent:?}"
        );
    }

    #[test]
    fn the_arrow_hides_while_the_brush_circle_stands_in_for_it() {
        let h = Harness::new(
            DrawOverlay::new(program(), 0, pen(), None),
            Size::new(400.0, 300.0),
        );
        assert_eq!(h.interaction(h.center()), mouse::Interaction::Hidden);
    }
}
