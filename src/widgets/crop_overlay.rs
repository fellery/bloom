//! The interactive crop rectangle drawn over the viewport.
//!
//! The rect is stored in image coordinates, not screen ones, so it stays put
//! across pan and zoom. Hit testing converts the cursor into that space rather
//! than converting the rect out of it.
//!
//! Handles have a grab margin larger than their drawn size, since a corner
//! that is only clickable on its exact pixels is unusable at low zoom. The
//! margin shrinks with the rect on screen, or a small crop would be all
//! handles and could never be moved.
//!
//! Moving clamps the translation, not the edges. Clamping each edge on its own
//! made a crop pushed into the image border lose width instead of stopping.

use glam::{Vec2, vec2};
use iced::advanced::Renderer as _;
use iced::advanced::layout;
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget};
use iced::keyboard;
use iced::mouse;
use iced::{Background, Border, Color, Element, Event, Length, Rectangle, Renderer, Size, Theme};

use crate::app::{EditMsg, Message};
use crate::wgpu::view_program::ViewProgram;
use crate::widgets::viewport_nav::{self, NavState};

const OVERLAY_ALPHA: f32 = 0.55;
const BORDER_W: f32 = 1.5;
const THIRDS_ALPHA: f32 = 0.45;
const HANDLE_SIZE: f32 = 9.0;
const HANDLE_HIT: f32 = 13.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handle {
    TL,
    TC,
    TR,
    ML,
    MR,
    BL,
    BC,
    BR,
    Inside,
    Outside,
}

struct DragState {
    handle: Handle,
    screen_handle: Handle,
    start_cursor_uv: Vec2,
    start_rect: [f32; 4],
}

#[derive(Default)]
struct State {
    drag: Option<DragState>,
    modifiers: keyboard::Modifiers,
    nav: NavState,
}

pub struct CropOverlay {
    program: ViewProgram,
    modifier_idx: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    img_w: f32,
    img_h: f32,
}

impl CropOverlay {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        program: ViewProgram,
        modifier_idx: usize,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        img_w: f32,
        img_h: f32,
    ) -> Self {
        Self {
            program,
            modifier_idx,
            x,
            y,
            w,
            h,
            img_w,
            img_h,
        }
    }

    fn crop_screen(&self) -> Option<(Vec2, Vec2)> {
        let iw = self.img_w.max(1.0);
        let ih = self.img_h.max(1.0);
        let corners = [
            self.program
                .image_uv_to_screen(vec2(self.x / iw, self.y / ih))?,
            self.program
                .image_uv_to_screen(vec2((self.x + self.w) / iw, self.y / ih))?,
            self.program
                .image_uv_to_screen(vec2(self.x / iw, (self.y + self.h) / ih))?,
            self.program
                .image_uv_to_screen(vec2((self.x + self.w) / iw, (self.y + self.h) / ih))?,
        ];
        let min = corners.iter().copied().fold(corners[0], Vec2::min);
        let max = corners.iter().copied().fold(corners[0], Vec2::max);
        Some((min, max))
    }

    fn remap_handle(h: Handle, rotation: u8, mirrored: bool) -> Handle {
        let h = Self::unturn_handle(h, rotation);
        if !mirrored {
            return h;
        }
        match h {
            Handle::TL => Handle::TR,
            Handle::TR => Handle::TL,
            Handle::ML => Handle::MR,
            Handle::MR => Handle::ML,
            Handle::BL => Handle::BR,
            Handle::BR => Handle::BL,
            other => other,
        }
    }

    fn unturn_handle(h: Handle, rotation: u8) -> Handle {
        match rotation % 4 {
            0 => h,
            1 => match h {
                Handle::TL => Handle::BL,
                Handle::TC => Handle::ML,
                Handle::TR => Handle::TL,
                Handle::ML => Handle::BC,
                Handle::MR => Handle::TC,
                Handle::BL => Handle::BR,
                Handle::BC => Handle::MR,
                Handle::BR => Handle::TR,
                other => other,
            },
            2 => match h {
                Handle::TL => Handle::BR,
                Handle::TC => Handle::BC,
                Handle::TR => Handle::BL,
                Handle::ML => Handle::MR,
                Handle::MR => Handle::ML,
                Handle::BL => Handle::TR,
                Handle::BC => Handle::TC,
                Handle::BR => Handle::TL,
                other => other,
            },
            3 => match h {
                Handle::TL => Handle::TR,
                Handle::TC => Handle::MR,
                Handle::TR => Handle::BR,
                Handle::ML => Handle::TC,
                Handle::MR => Handle::BC,
                Handle::BL => Handle::TL,
                Handle::BC => Handle::ML,
                Handle::BR => Handle::BL,
                other => other,
            },
            _ => h,
        }
    }

    #[cfg(test)]
    fn hit_handle(&self, local: Vec2) -> Handle {
        Self::remap_handle(
            self.hit_screen_handle(local),
            self.program.rotation(),
            self.program.mirrored(),
        )
    }

    fn hit_screen_handle(&self, local: Vec2) -> Handle {
        let Some((tl, br)) = self.crop_screen() else {
            return Handle::Outside;
        };
        let mx = (tl.x + br.x) * 0.5;
        let my = (tl.y + br.y) * 0.5;

        let candidates = [
            (Handle::TL, tl.x, tl.y),
            (Handle::TC, mx, tl.y),
            (Handle::TR, br.x, tl.y),
            (Handle::ML, tl.x, my),
            (Handle::MR, br.x, my),
            (Handle::BL, tl.x, br.y),
            (Handle::BC, mx, br.y),
            (Handle::BR, br.x, br.y),
        ];
        let reach = HANDLE_HIT.min((br - tl).abs().min_element() / 3.0);
        for (h, hx, hy) in candidates {
            if (local - vec2(hx, hy)).length() <= reach {
                return h;
            }
        }
        let edge = reach * 0.5;
        let along_x = local.x >= tl.x && local.x <= br.x;
        let along_y = local.y >= tl.y && local.y <= br.y;
        if along_x && (local.y - tl.y).abs() <= edge {
            return Handle::TC;
        }
        if along_x && (local.y - br.y).abs() <= edge {
            return Handle::BC;
        }
        if along_y && (local.x - tl.x).abs() <= edge {
            return Handle::ML;
        }
        if along_y && (local.x - br.x).abs() <= edge {
            return Handle::MR;
        }
        if along_x && along_y {
            return Handle::Inside;
        }
        Handle::Outside
    }

    fn cursor_for(screen_handle: Handle, dragging: bool) -> mouse::Interaction {
        match screen_handle {
            Handle::TL | Handle::BR => mouse::Interaction::ResizingDiagonallyDown,
            Handle::TR | Handle::BL => mouse::Interaction::ResizingDiagonallyUp,
            Handle::TC | Handle::BC => mouse::Interaction::ResizingVertically,
            Handle::ML | Handle::MR => mouse::Interaction::ResizingHorizontally,
            Handle::Inside if dragging => mouse::Interaction::Grabbing,
            Handle::Inside => mouse::Interaction::Grab,
            Handle::Outside => mouse::Interaction::Crosshair,
        }
    }

    fn current_rect(&self) -> [f32; 4] {
        [self.x, self.y, self.w, self.h]
    }

    fn drag_rect(&self, drag: &DragState, local: Vec2, center: bool, keep: bool) -> [f32; 4] {
        let iw = self.img_w.max(1.0);
        let ih = self.img_h.max(1.0);
        let [_, _, sw, sh] = drag.start_rect;
        let aspect = self
            .program
            .crop_aspect(self.modifier_idx)
            .or_else(|| keep.then(|| (sw / sh).max(0.0001)));
        let cur_uv = self
            .program
            .screen_to_image_uv(local)
            .unwrap_or(vec2((self.x + self.w) / iw, (self.y + self.h) / ih));
        Self::apply_drag(
            drag.handle,
            drag.start_rect,
            drag.start_cursor_uv,
            cur_uv,
            iw,
            ih,
            center,
            aspect,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_drag(
        handle: Handle,
        start_rect: [f32; 4],
        start_uv: Vec2,
        current_uv: Vec2,
        img_w: f32,
        img_h: f32,
        center: bool,
        aspect: Option<f32>,
    ) -> [f32; 4] {
        let img = vec2(img_w, img_h);
        let d = (current_uv - start_uv) * img;
        let [sx, sy, sw, sh] = start_rect;

        match handle {
            Handle::Inside => {
                let nx = (sx + d.x).round().clamp(0.0, (img_w - sw).max(0.0));
                let ny = (sy + d.y).round().clamp(0.0, (img_h - sh).max(0.0));
                return [nx, ny, sw, sh];
            }
            Handle::Outside => {
                let start_px = start_uv * img;
                let cur_px = current_uv * img;
                if let Some(ratio) = aspect {
                    let d = cur_px - start_px;
                    let (mut w, mut h) = (d.x.abs(), d.y.abs());
                    if w >= h * ratio {
                        h = w / ratio;
                    } else {
                        w = h * ratio;
                    }
                    let room_x = if d.x < 0.0 {
                        start_px.x
                    } else {
                        img_w - start_px.x
                    };
                    let room_y = if d.y < 0.0 {
                        start_px.y
                    } else {
                        img_h - start_px.y
                    };
                    let s = (room_x / w.max(1e-6)).min(room_y / h.max(1e-6)).min(1.0);
                    let (w, h) = (w * s, h * s);
                    let nx = if d.x < 0.0 {
                        start_px.x - w
                    } else {
                        start_px.x
                    };
                    let ny = if d.y < 0.0 {
                        start_px.y - h
                    } else {
                        start_px.y
                    };
                    return clamp_rect(nx, ny, w, h, img_w, img_h);
                }
                let nx = start_px.x.min(cur_px.x);
                let ny = start_px.y.min(cur_px.y);
                let nw = (cur_px.x - start_px.x).abs();
                let nh = (cur_px.y - start_px.y).abs();
                return clamp_rect(nx, ny, nw, nh, img_w, img_h);
            }
            _ => {}
        }

        let moves_l = matches!(handle, Handle::TL | Handle::BL | Handle::ML);
        let moves_r = matches!(handle, Handle::TR | Handle::BR | Handle::MR);
        let moves_t = matches!(handle, Handle::TL | Handle::TR | Handle::TC);
        let moves_b = matches!(handle, Handle::BL | Handle::BR | Handle::BC);
        let is_corner = (moves_l || moves_r) && (moves_t || moves_b);

        let cx = sx + sw * 0.5;
        let cy = sy + sh * 0.5;

        let mut dw = if moves_l {
            -d.x
        } else if moves_r {
            d.x
        } else {
            0.0
        };
        let mut dh = if moves_t {
            -d.y
        } else if moves_b {
            d.y
        } else {
            0.0
        };
        if center {
            dw *= 2.0;
            dh *= 2.0;
        }

        let mut fw = sw + dw;
        let mut fh = sh + dh;

        if let Some(ratio) = aspect {
            if is_corner {
                if fw >= fh * ratio {
                    fh = fw / ratio;
                } else {
                    fw = fh * ratio;
                }
            } else if moves_l || moves_r {
                fh = fw / ratio;
            } else {
                fw = fh * ratio;
            }
        }

        let span_x = 2.0 * cx.min(img_w - cx);
        let span_y = 2.0 * cy.min(img_h - cy);
        let max_w = if center || !(moves_l || moves_r) {
            span_x
        } else if moves_l {
            sx + sw
        } else {
            img_w - sx
        };
        let max_h = if center || !(moves_t || moves_b) {
            span_y
        } else if moves_t {
            sy + sh
        } else {
            img_h - sy
        };

        fw = fw.max(1.0);
        fh = fh.max(1.0);
        if aspect.is_some() {
            let s = (max_w / fw).min(max_h / fh).min(1.0);
            fw *= s;
            fh *= s;
        } else {
            fw = fw.min(max_w);
            fh = fh.min(max_h);
        }

        let nx = if center || !(moves_l || moves_r) {
            cx - fw * 0.5
        } else if moves_l {
            (sx + sw) - fw
        } else {
            sx
        };
        let ny = if center || !(moves_t || moves_b) {
            cy - fh * 0.5
        } else if moves_t {
            (sy + sh) - fh
        } else {
            sy
        };

        clamp_rect(nx, ny, fw, fh, img_w, img_h)
    }
}

fn clamp_rect(nx: f32, ny: f32, nw: f32, nh: f32, img_w: f32, img_h: f32) -> [f32; 4] {
    const MIN: f32 = 1.0;
    let right = (nx + nw).round().clamp(MIN, img_w);
    let bottom = (ny + nh).round().clamp(MIN, img_h);
    let nx = nx.round().clamp(0.0, right - MIN);
    let ny = ny.round().clamp(0.0, bottom - MIN);
    [nx, ny, right - nx, bottom - ny]
}

fn fill(renderer: &mut Renderer, x: f32, y: f32, w: f32, h: f32, color: Color) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    renderer.fill_quad(
        Quad {
            bounds: Rectangle {
                x,
                y,
                width: w,
                height: h,
            },
            ..Default::default()
        },
        Background::Color(color),
    );
}

fn fill_circle(renderer: &mut Renderer, cx: f32, cy: f32, r: f32, color: Color) {
    renderer.fill_quad(
        Quad {
            bounds: Rectangle {
                x: cx - r,
                y: cy - r,
                width: r * 2.0,
                height: r * 2.0,
            },
            border: Border {
                radius: r.into(),
                ..Default::default()
            },
            ..Default::default()
        },
        Background::Color(color),
    );
}

impl Widget<Message, Theme, Renderer> for CropOverlay {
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

        if state.drag.is_none()
            && viewport_nav::handle(&mut state.nav, event, bounds, cursor, true, shell)
        {
            shell.request_redraw();
            return;
        }

        if let Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = event {
            state.modifiers = *modifiers;
            if let (Some(drag), Some(local)) = (&state.drag, local) {
                let rect = self.drag_rect(drag, local, modifiers.control(), modifiers.shift());
                if rect != self.current_rect() {
                    let [nx, ny, nw, nh] = rect;
                    shell.publish(EditMsg::SetCropRect(self.modifier_idx, nx, ny, nw, nh).into());
                    shell.request_redraw();
                }
            }
            return;
        }

        let Event::Mouse(mouse_event) = event else {
            return;
        };

        match mouse_event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let Some(local) = local else { return };
                let screen_handle = self.hit_screen_handle(local);
                let handle = Self::remap_handle(
                    screen_handle,
                    self.program.rotation(),
                    self.program.mirrored(),
                );
                let iw = self.img_w.max(1.0);
                let ih = self.img_h.max(1.0);
                let start_uv = self
                    .program
                    .screen_to_image_uv(local)
                    .unwrap_or(vec2(self.x / iw, self.y / ih));
                state.drag = Some(DragState {
                    handle,
                    screen_handle,
                    start_cursor_uv: start_uv,
                    start_rect: [self.x, self.y, self.w, self.h],
                });
                shell.capture_event();
                shell.request_redraw();
            }
            mouse::Event::CursorMoved { .. } => {
                if let Some(drag) = &state.drag {
                    let Some(local) = local else { return };
                    let rect = self.drag_rect(
                        drag,
                        local,
                        state.modifiers.control(),
                        state.modifiers.shift(),
                    );
                    if rect != self.current_rect() {
                        let [nx, ny, nw, nh] = rect;
                        shell.publish(
                            EditMsg::SetCropRect(self.modifier_idx, nx, ny, nw, nh).into(),
                        );
                        shell.request_redraw();
                    }
                    shell.capture_event();
                }
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) if state.drag.take().is_some() => {
                shell.capture_event();
                shell.request_redraw();
            }
            _ => {}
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
        let Some((tl, br)) = self.crop_screen() else {
            return;
        };

        let widget_bounds = layout.bounds();
        renderer.with_layer(widget_bounds, |renderer| {
            let bx = widget_bounds.x;
            let by = widget_bounds.y;
            let bw = widget_bounds.width;
            let bh = widget_bounds.height;

            let cx0 = tl.x.clamp(0.0, bw);
            let cy0 = tl.y.clamp(0.0, bh);
            let cx1 = br.x.clamp(0.0, bw);
            let cy1 = br.y.clamp(0.0, bh);
            let strip_h = cy1 - cy0;

            let dark = Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: OVERLAY_ALPHA,
            };

            fill(renderer, bx, by, bw, cy0, dark);
            fill(renderer, bx, by + cy1, bw, bh - cy1, dark);
            fill(renderer, bx, by + cy0, cx0, strip_h, dark);
            fill(renderer, bx + cx1, by + cy0, bw - cx1, strip_h, dark);

            let ax = bx + tl.x;
            let ay = by + tl.y;
            let aw = br.x - tl.x;
            let ah = br.y - tl.y;

            let white = Color::WHITE;

            fill(renderer, ax, ay, aw, BORDER_W, white);
            fill(renderer, ax, ay + ah - BORDER_W, aw, BORDER_W, white);
            fill(
                renderer,
                ax,
                ay + BORDER_W,
                BORDER_W,
                ah - 2.0 * BORDER_W,
                white,
            );
            fill(
                renderer,
                ax + aw - BORDER_W,
                ay + BORDER_W,
                BORDER_W,
                ah - 2.0 * BORDER_W,
                white,
            );

            let thirds = Color {
                r: 1.0,
                g: 1.0,
                b: 1.0,
                a: THIRDS_ALPHA,
            };
            for i in 1..3i32 {
                let vx = ax + aw * i as f32 / 3.0;
                fill(
                    renderer,
                    vx,
                    ay + BORDER_W,
                    1.0,
                    ah - 2.0 * BORDER_W,
                    thirds,
                );
                let hy = ay + ah * i as f32 / 3.0;
                fill(
                    renderer,
                    ax + BORDER_W,
                    hy,
                    aw - 2.0 * BORDER_W,
                    1.0,
                    thirds,
                );
            }

            let state = tree.state.downcast_ref::<State>();
            let show_handles =
                state.drag.is_some() || cursor.position_in(layout.bounds()).is_some();

            if show_handles {
                let mx = tl.x + aw * 0.5;
                let my = tl.y + ah * 0.5;
                for (lx, ly) in [
                    (tl.x, tl.y),
                    (mx, tl.y),
                    (br.x, tl.y),
                    (tl.x, my),
                    (br.x, my),
                    (tl.x, br.y),
                    (mx, br.y),
                    (br.x, br.y),
                ] {
                    fill_circle(renderer, bx + lx, by + ly, HANDLE_SIZE / 2.0, white);
                }
            }
        });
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
        if let Some(drag) = &state.drag {
            return Self::cursor_for(drag.screen_handle, true);
        }
        let Some(local) = cursor.position_in(layout.bounds()).map(|p| vec2(p.x, p.y)) else {
            return mouse::Interaction::None;
        };
        Self::cursor_for(self.hit_screen_handle(local), false)
    }
}

impl<'a> From<CropOverlay> for Element<'a, Message> {
    fn from(overlay: CropOverlay) -> Self {
        Element::new(overlay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wgpu::media::image_data::ImageData;

    const W: f32 = 400.0;
    const H: f32 = 300.0;

    fn moved(rect: [f32; 4], by: Vec2) -> [f32; 4] {
        let start = vec2(0.5, 0.5);
        CropOverlay::apply_drag(
            Handle::Inside,
            rect,
            start,
            start + by / vec2(W, H),
            W,
            H,
            false,
            None,
        )
    }

    #[test]
    fn a_locked_ratio_shapes_a_new_rect_drawn_outside_the_crop() {
        let drawn = CropOverlay::apply_drag(
            Handle::Outside,
            [0.0, 0.0, W, H],
            vec2(0.25, 0.25),
            vec2(0.75, 0.3),
            W,
            H,
            false,
            Some(1.0),
        );
        assert_eq!(drawn, [100.0, 75.0, 200.0, 200.0]);
        let up_left = CropOverlay::apply_drag(
            Handle::Outside,
            [0.0, 0.0, W, H],
            vec2(0.25, 0.25),
            vec2(0.0, 0.0),
            W,
            H,
            false,
            Some(1.0),
        );
        assert_eq!(
            up_left,
            [25.0, 0.0, 75.0, 75.0],
            "it must stop at the image edge"
        );
    }

    #[test]
    fn moving_a_crop_into_the_border_stops_it_without_shrinking_it() {
        for (by, want) in [
            (vec2(500.0, 0.0), [200.0, 50.0, 200.0, 100.0]),
            (vec2(-500.0, 0.0), [0.0, 50.0, 200.0, 100.0]),
            (vec2(0.0, 900.0), [100.0, 200.0, 200.0, 100.0]),
            (vec2(-900.0, -900.0), [0.0, 0.0, 200.0, 100.0]),
        ] {
            assert_eq!(
                moved([100.0, 50.0, 200.0, 100.0], by),
                want,
                "dragging the crop by {by:?} changed its size instead of \
                 stopping it at the image border"
            );
        }
    }

    #[test]
    fn every_handle_grabs_the_corner_under_it_when_turned_or_flipped() {
        let rect = [50.0, 80.0, 300.0, 150.0];
        let [x, y, w, h] = rect;
        let image_point = |hd: Handle| match hd {
            Handle::TL => vec2(x, y),
            Handle::TC => vec2(x + w / 2.0, y),
            Handle::TR => vec2(x + w, y),
            Handle::ML => vec2(x, y + h / 2.0),
            Handle::MR => vec2(x + w, y + h / 2.0),
            Handle::BL => vec2(x, y + h),
            Handle::BC => vec2(x + w / 2.0, y + h),
            Handle::BR => vec2(x + w, y + h),
            other => panic!("{other:?} is not an edge handle"),
        };
        for rotation in 0..4 {
            for flips in 0..3 {
                let mut o = overlay(rect, rotation);
                match flips {
                    1 => o.program.flip_horizontal(),
                    2 => o.program.flip_vertical(),
                    _ => {}
                }
                let (tl, br) = o.crop_screen().unwrap();
                let mid = (tl + br) / 2.0;
                for at in [
                    tl,
                    vec2(mid.x, tl.y),
                    vec2(br.x, tl.y),
                    vec2(tl.x, mid.y),
                    vec2(br.x, mid.y),
                    vec2(tl.x, br.y),
                    vec2(mid.x, br.y),
                    br,
                ] {
                    let grabbed = o.hit_handle(at);
                    let p = image_point(grabbed);
                    let drawn = o
                        .program
                        .image_uv_to_screen(vec2(p.x / W, p.y / H))
                        .unwrap();
                    assert!(
                        (drawn - at).length() < 1.0,
                        "turned {rotation}, flip {flips}: the cursor at {at:?} grabbed \
                         {grabbed:?}, which is drawn at {drawn:?}"
                    );
                }
            }
        }
    }

    fn overlay(rect: [f32; 4], rotation: u8) -> CropOverlay {
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(
            vec![0u8; (W * H * 4.0) as usize],
            W as u32,
            H as u32,
        ));
        p.set_base_rotation(rotation);
        p.set_bounds(Rectangle::new(iced::Point::ORIGIN, Size::new(W, W)));
        p.fit();
        let [x, y, w, h] = rect;
        CropOverlay::new(p, 0, x, y, w, h, W, H)
    }

    #[test]
    fn an_edge_can_be_grabbed_anywhere_along_it() {
        let o = overlay([50.0, 50.0, 300.0, 200.0], 0);
        let (tl, br) = o.crop_screen().unwrap();
        let quarter = tl.x + (br.x - tl.x) * 0.25;
        assert_eq!(o.hit_handle(vec2(quarter, tl.y + 2.0)), Handle::TC);
        assert_eq!(o.hit_handle(vec2(quarter, br.y - 2.0)), Handle::BC);
        let quarter_y = tl.y + (br.y - tl.y) * 0.25;
        assert_eq!(o.hit_handle(vec2(tl.x - 2.0, quarter_y)), Handle::ML);
        assert_eq!(o.hit_handle(vec2(br.x + 2.0, quarter_y)), Handle::MR);
        assert_eq!(o.hit_handle(vec2(quarter, quarter_y)), Handle::Inside);
        assert_eq!(o.hit_handle(vec2(quarter, tl.y - 30.0)), Handle::Outside);
    }

    #[test]
    fn the_cursor_shows_which_way_a_handle_resizes_on_screen() {
        use mouse::Interaction as I;
        for rotation in 0..4 {
            let o = overlay([50.0, 50.0, 300.0, 200.0], rotation);
            let (tl, br) = o.crop_screen().unwrap();
            let mid = (tl + br) * 0.5;
            let at = |p: Vec2| CropOverlay::cursor_for(o.hit_screen_handle(p), false);
            assert_eq!(at(tl), I::ResizingDiagonallyDown, "rotation {rotation}");
            assert_eq!(at(br), I::ResizingDiagonallyDown, "rotation {rotation}");
            assert_eq!(
                at(vec2(br.x, tl.y)),
                I::ResizingDiagonallyUp,
                "rotation {rotation}"
            );
            assert_eq!(
                at(vec2(mid.x, tl.y)),
                I::ResizingVertically,
                "rotation {rotation}"
            );
            assert_eq!(
                at(vec2(tl.x, mid.y)),
                I::ResizingHorizontally,
                "rotation {rotation}"
            );
            assert_eq!(at(mid), I::Grab, "rotation {rotation}");
            assert_eq!(
                at(tl - vec2(30.0, 30.0)),
                I::Crosshair,
                "rotation {rotation}"
            );
        }
    }

    #[test]
    fn a_crop_small_on_screen_can_still_be_grabbed_to_move() {
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(
            vec![0u8; (W * H * 4.0) as usize],
            W as u32,
            H as u32,
        ));
        p.set_bounds(Rectangle::new(iced::Point::ORIGIN, Size::new(W, H)));
        p.fit();
        let overlay = CropOverlay::new(p, 0, 190.0, 140.0, 20.0, 20.0, W, H);
        let (tl, br) = overlay.crop_screen().expect("on screen");
        assert_eq!(
            overlay.hit_handle((tl + br) * 0.5),
            Handle::Inside,
            "the center of a {}px crop grabs a handle, so it can only be resized",
            (br - tl).x
        );
        assert_eq!(
            overlay.hit_handle(tl),
            Handle::TL,
            "its corner is no longer grabbable"
        );
    }
}
