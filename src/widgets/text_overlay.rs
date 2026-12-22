//! The interactive text-editing overlay drawn over the viewport.
//!
//! Like the crop overlay, the box lives in image coordinates so it holds its
//! place across pan and zoom, and hit testing converts the cursor inward
//! rather than converting the box outward.
//!
//! Those coordinates are the text stage's input, the space its raster is built
//! in. frame maps one stage pixel to the screen at the anchor, giving the box
//! its position, its screen pixels per text pixel, and the extra angle the
//! view adds. Sizing by the view's document scale instead drew the box twice
//! the text's size under a 50% resize, and ignoring the view's quarter turns
//! left the box upright while the glyphs were drawn on their side.
//!
//! Alt-click picks the color under the cursor into the selected box, the same
//! way it does for the brush, and does nothing when no box is selected.
//!
//! Editing state (caret, selection, composition) lives here rather than in the
//! modifier, so the modifier stores only the finished text and its styling.

use std::borrow::Cow;

use glam::{Mat2, Vec2, vec2};
use iced::advanced::Renderer as _;
use iced::advanced::clipboard::Kind as ClipboardKind;
use iced::advanced::graphics::geometry::{Frame, Path, Renderer as GeometryRenderer, Stroke};
use iced::advanced::layout;
use iced::advanced::renderer;
use iced::advanced::widget::tree::{self, Tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget};
use iced::keyboard;
use iced::mouse;
use iced::{Color, Element, Event, Length, Rectangle, Renderer, Size, Theme};

use crate::app::{EditMsg, Message};
use crate::modifiers::ModifierParam;
use crate::modifiers::kinds::Text;
use crate::modifiers::text_render;
use crate::wgpu::view_program::ViewProgram;
use crate::widgets::viewport_nav::{self, NavState};

const HANDLE_R: f32 = 6.0;
const HANDLE_HIT: f32 = 12.0;
const EDGE_BAND: f32 = 10.0;
const DRAG_THRESHOLD: f32 = 2.0;
const ROTATION_SNAP: f32 = 15.0;

const OUTLINE: Color = Color {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};

fn clamp_caret(s: &str, caret: usize) -> usize {
    let mut caret = caret.min(s.len());
    while caret > 0 && !s.is_char_boundary(caret) {
        caret -= 1;
    }
    caret
}

fn sanitize_paste(s: &str) -> String {
    s.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Grab {
    Move,
    Scale,
    Rotate,
    Text,
}

struct DragState {
    grab: Grab,
    start_cursor: Vec2,
    start_x: f32,
    start_y: f32,
    start_size: f32,
    start_rotation: f32,
    text_anchor: usize,
    moved: bool,
}

#[derive(Default)]
struct State {
    drag: Option<DragState>,
    caret: usize,
    caret_idx: Option<usize>,
    selection: Option<usize>,
    pending: Option<String>,
    shift: bool,
    alt: bool,
    typing: bool,
    nav: NavState,
}

impl State {
    fn sel_range(&self) -> Option<(usize, usize)> {
        let a = self.selection?;
        let (lo, hi) = if a <= self.caret {
            (a, self.caret)
        } else {
            (self.caret, a)
        };
        (lo != hi).then_some((lo, hi))
    }
}

struct OtherText {
    idx: usize,
    text: Text,
    block_w: f32,
    block_h: f32,
}

pub struct TextOverlay {
    program: ViewProgram,
    active: bool,
    idx: usize,
    text: Text,
    block_w: f32,
    block_h: f32,
    others: Vec<OtherText>,
}

impl TextOverlay {
    pub fn new(
        program: ViewProgram,
        active: Option<(usize, &Text)>,
        others: Vec<(usize, Text)>,
    ) -> Self {
        let (idx, text) = active
            .map(|(i, t)| (i, t.clone()))
            .unwrap_or((usize::MAX, Text::default()));
        let (block_w, block_h) = text_render::measure_block(&text);
        let others = others
            .into_iter()
            .map(|(idx, text)| {
                let (block_w, block_h) = text_render::measure_block(&text);
                OtherText {
                    idx,
                    text,
                    block_w,
                    block_h,
                }
            })
            .collect();
        Self {
            program,
            active: active.is_some(),
            idx,
            text,
            block_w,
            block_h,
            others,
        }
    }

    fn frame(&self, idx: usize, t: &Text) -> Option<(Vec2, f32, Mat2)> {
        let (sw, sh) = self.program.stage_input_size(idx)?;
        let uv = vec2(t.x, t.y);
        let anchor = self.program.stage_uv_to_screen(idx, uv)?;
        let ex = self
            .program
            .stage_uv_to_screen(idx, uv + vec2(1.0 / sw as f32, 0.0))?
            - anchor;
        let ey = self
            .program
            .stage_uv_to_screen(idx, uv + vec2(0.0, 1.0 / sh as f32))?
            - anchor;
        let axes = Mat2::from_cols(ex.normalize_or_zero(), ey.normalize_or_zero());
        let text_turn = Mat2::from_angle(t.rotation.to_radians());
        Some((anchor, (ex.length() + ey.length()) * 0.5, axes * text_turn))
    }

    fn px_scale(&self) -> f32 {
        self.frame(self.idx, &self.text)
            .map_or_else(|| self.program.scale(), |f| f.1)
    }

    fn to_screen(&self) -> Mat2 {
        self.frame(self.idx, &self.text).map_or_else(
            || Mat2::from_angle(self.text.rotation.to_radians()),
            |f| f.2,
        )
    }

    fn view_mirrored(&self) -> bool {
        self.frame(self.idx, &self.text)
            .is_some_and(|f| f.2.determinant() < 0.0)
    }

    fn other_box(&self, other: &OtherText) -> Option<(Vec2, Vec2, [Vec2; 4])> {
        let t = &other.text;
        let (anchor, k, map) = self.frame(other.idx, t)?;
        let h = self.half_extents_of(t, other.block_w, other.block_h, k);
        let rot = |v: Vec2| map * v;
        let corners = [
            anchor + rot(vec2(-h.x, -h.y)),
            anchor + rot(vec2(h.x, -h.y)),
            anchor + rot(vec2(h.x, h.y)),
            anchor + rot(vec2(-h.x, h.y)),
        ];
        Some((anchor, h, corners))
    }

    fn other_hit(&self, local: Vec2) -> Option<usize> {
        for other in &self.others {
            let Some((anchor, h, _)) = self.other_box(other) else {
                continue;
            };
            let Some((_, _, map)) = self.frame(other.idx, &other.text) else {
                continue;
            };
            let unrot = map.transpose() * (local - anchor);
            if unrot.x.abs() <= h.x + EDGE_BAND && unrot.y.abs() <= h.y + EDGE_BAND {
                return Some(other.idx);
            }
        }
        None
    }

    fn content(&self) -> &str {
        &self.text.content
    }

    fn effective_text(&self, state: &State) -> Cow<'_, Text> {
        match &state.pending {
            Some(s) if *s != self.text.content => {
                let mut t = self.text.clone();
                t.content = s.clone();
                Cow::Owned(t)
            }
            _ => Cow::Borrowed(&self.text),
        }
    }

    fn measured(&self, state: &State, eff_text: &Text) -> (f32, f32) {
        match &state.pending {
            Some(s) if *s != self.text.content => text_render::measure_block(eff_text),
            _ => (self.block_w, self.block_h),
        }
    }

    fn caret_segment(
        &self,
        anchor: Vec2,
        shaped: &text_render::ShapedText,
        h: Vec2,
        caret: usize,
    ) -> (Vec2, Vec2) {
        let scale = self.px_scale();
        let (cx, cy, line_h) = shaped.caret_offset(caret);
        let box_h = h.y * 2.0;
        let caret_h = (line_h * scale).min(box_h);
        let x = -h.x + cx * scale;
        let mut y = -h.y + cy * scale;
        if y + caret_h > h.y {
            y = h.y - caret_h;
        }
        let p_top = vec2(x, y);
        let p_bot = p_top + vec2(0.0, caret_h);
        (anchor + self.rotate(p_top), anchor + self.rotate(p_bot))
    }

    fn anchor_screen(&self) -> Option<Vec2> {
        self.frame(self.idx, &self.text).map(|f| f.0)
    }

    fn half_extents_of(&self, text: &Text, block_w: f32, block_h: f32, scale: f32) -> Vec2 {
        let (bw, bh) = if block_w > 0.0 && block_h > 0.0 {
            (block_w, block_h)
        } else {
            (text.size * 0.6, text.size)
        };
        vec2((bw * scale * 0.5).max(6.0), (bh * scale * 0.5).max(6.0))
    }

    fn half_extents_for(&self, block_w: f32, block_h: f32) -> Vec2 {
        self.half_extents_of(&self.text, block_w, block_h, self.px_scale())
    }

    fn half_extents(&self) -> Vec2 {
        self.half_extents_for(self.block_w, self.block_h)
    }

    fn rotate(&self, v: Vec2) -> Vec2 {
        self.to_screen() * v
    }

    fn corners_for(&self, anchor: Vec2, h: Vec2) -> [Vec2; 4] {
        [
            anchor + self.rotate(vec2(-h.x, -h.y)),
            anchor + self.rotate(vec2(h.x, -h.y)),
            anchor + self.rotate(vec2(h.x, h.y)),
            anchor + self.rotate(vec2(-h.x, h.y)),
        ]
    }

    fn handle_positions_for(&self, anchor: Vec2, h: Vec2) -> (Vec2, Vec2) {
        let scale_h = anchor + self.rotate(vec2(h.x, h.y));
        let rot_h = anchor + self.rotate(vec2(0.0, -(h.y + 24.0)));
        (scale_h, rot_h)
    }

    fn handle_positions(&self, anchor: Vec2) -> (Vec2, Vec2) {
        self.handle_positions_for(anchor, self.half_extents())
    }

    fn hit(&self, local: Vec2) -> Option<Grab> {
        if !self.active {
            return None;
        }
        let anchor = self.anchor_screen()?;
        let (scale_h, rot_h) = self.handle_positions(anchor);
        if (local - rot_h).length() <= HANDLE_HIT {
            return Some(Grab::Rotate);
        }
        if (local - scale_h).length() <= HANDLE_HIT {
            return Some(Grab::Scale);
        }
        let unrot = self.unrotate(local - anchor);
        let h = self.half_extents();
        let outer = h + EDGE_BAND;
        if unrot.x.abs() > outer.x || unrot.y.abs() > outer.y {
            return None;
        }
        let inner = vec2((h.x - EDGE_BAND).max(0.0), (h.y - EDGE_BAND).max(0.0));
        if unrot.x.abs() >= inner.x || unrot.y.abs() >= inner.y {
            Some(Grab::Move)
        } else {
            Some(Grab::Text)
        }
    }

    fn unrotate(&self, v: Vec2) -> Vec2 {
        self.to_screen().transpose() * v
    }

    fn publish_drag(
        &self,
        drag: &DragState,
        local: Vec2,
        shift: bool,
        shell: &mut Shell<'_, Message>,
    ) {
        match drag.grab {
            Grab::Move => {
                if let (Some(start_uv), Some(cur_uv)) = (
                    self.program.screen_to_stage_uv(self.idx, drag.start_cursor),
                    self.program.screen_to_stage_uv(self.idx, local),
                ) {
                    let nx = drag.start_x + cur_uv.x - start_uv.x;
                    let ny = drag.start_y + cur_uv.y - start_uv.y;
                    shell.publish(EditMsg::Update(self.idx, ModifierParam::TextX(nx)).into());
                    shell.publish(EditMsg::Update(self.idx, ModifierParam::TextY(ny)).into());
                }
            }
            Grab::Scale => {
                let Some(anchor) = self.anchor_screen() else {
                    return;
                };
                let start_dist = (drag.start_cursor - anchor).length().max(1.0);
                let cur_dist = (local - anchor).length().max(1.0);
                let new_size = (drag.start_size * cur_dist / start_dist).max(1.0);
                shell.publish(EditMsg::Update(self.idx, ModifierParam::TextSize(new_size)).into());
            }
            Grab::Rotate => {
                let Some(anchor) = self.anchor_screen() else {
                    return;
                };
                let a0 = drag.start_cursor - anchor;
                let a1 = local - anchor;
                let mut delta = a1.y.atan2(a1.x) - a0.y.atan2(a0.x);
                if self.view_mirrored() {
                    delta = -delta;
                }
                let mut deg = drag.start_rotation + delta.to_degrees();
                if shift {
                    deg = (deg / ROTATION_SNAP).round() * ROTATION_SNAP;
                }
                while deg > 180.0 {
                    deg -= 360.0;
                }
                while deg < -180.0 {
                    deg += 360.0;
                }
                shell.publish(EditMsg::Update(self.idx, ModifierParam::TextRotation(deg)).into());
            }
            Grab::Text => {}
        }
    }

    fn place_at(&self, state: &mut State, local: Vec2, shell: &mut Shell<'_, Message>) {
        let stage = if self.active {
            self.idx
        } else {
            self.program.modifiers.len()
        };
        let Some(uv) = self
            .program
            .screen_to_stage_uv(stage, local)
            .filter(|uv| (0.0..=1.0).contains(&uv.x) && (0.0..=1.0).contains(&uv.y))
        else {
            return;
        };
        if self.active {
            shell.publish(EditMsg::Update(self.idx, ModifierParam::TextX(uv.x)).into());
            shell.publish(EditMsg::Update(self.idx, ModifierParam::TextY(uv.y)).into());
            state.typing = true;
        } else {
            shell.publish(EditMsg::AddTextAt(uv.x, uv.y).into());
        }
        shell.capture_event();
        shell.request_redraw();
    }

    fn publish_content(&self, new_content: &str, shell: &mut Shell<'_, Message>) {
        shell.publish(
            EditMsg::Update(
                self.idx,
                ModifierParam::TextContent(new_content.to_string()),
            )
            .into(),
        );
    }

    fn prev_boundary(s: &str, caret: usize) -> usize {
        s[..clamp_caret(s, caret)]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }

    fn next_boundary(s: &str, caret: usize) -> usize {
        let caret = clamp_caret(s, caret);
        s[caret..]
            .char_indices()
            .nth(1)
            .map(|(i, _)| caret + i)
            .unwrap_or(s.len())
    }

    fn prev_word(s: &str, caret: usize) -> usize {
        let caret = clamp_caret(s, caret);
        let before: Vec<(usize, char)> = s[..caret].char_indices().collect();
        let mut i = before.len();
        while i > 0 && before[i - 1].1.is_whitespace() {
            i -= 1;
        }
        while i > 0 && !before[i - 1].1.is_whitespace() {
            i -= 1;
        }
        before.get(i).map_or(caret, |(b, _)| *b)
    }

    fn next_word(s: &str, caret: usize) -> usize {
        let caret = clamp_caret(s, caret);
        let mut chars = s[caret..].char_indices().peekable();
        while chars.next_if(|(_, c)| !c.is_whitespace()).is_some() {}
        while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
        chars.peek().map_or(s.len(), |(i, _)| caret + i)
    }

    fn line_step(text: &Text, caret: usize, down: bool) -> usize {
        let shaped = text_render::ShapedText::shape(text);
        let (cx, cy, line_h) = shaped.caret_offset(caret);
        let y = if down {
            cy + line_h * 1.5
        } else {
            cy - line_h * 0.5
        };
        let target = shaped.caret_at_point(cx, y);
        if shaped.caret_offset(target).1 == cy {
            if down { text.content.len() } else { 0 }
        } else {
            target
        }
    }

    fn line_start(s: &str, caret: usize) -> usize {
        s[..clamp_caret(s, caret)]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0)
    }

    fn line_end(s: &str, caret: usize) -> usize {
        let caret = clamp_caret(s, caret);
        s[caret..].find('\n').map(|i| caret + i).unwrap_or(s.len())
    }

    fn move_caret(state: &mut State, target: usize, shift: bool) {
        if shift {
            if state.selection.is_none() {
                state.selection = Some(state.caret);
            }
        } else {
            state.selection = None;
        }
        state.caret = target;
    }

    fn block_to_screen(&self, anchor: Vec2, h: Vec2, lx: f32, ly: f32) -> Vec2 {
        let scale = self.px_scale();
        let p = vec2(-h.x + lx * scale, -h.y + ly * scale);
        anchor + self.rotate(p)
    }

    fn caret_from_cursor(&self, anchor: Vec2, local: Vec2) -> usize {
        let scale = self.px_scale().max(1e-4);
        let h = self.half_extents();
        let block = self.unrotate(local - anchor) + h;
        text_render::caret_at_point(&self.text, block.x / scale, block.y / scale)
    }

    fn handle_keyboard(
        &self,
        state: &mut State,
        text: Option<&str>,
        key: &keyboard::Key,
        modifiers: keyboard::Modifiers,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
    ) {
        use keyboard::key::Named;
        let shift = modifiers.shift();
        let ctrl = modifiers.command();
        let base = state
            .pending
            .clone()
            .unwrap_or_else(|| self.content().to_string());
        let caret = clamp_caret(&base, state.caret);
        let sel = state
            .sel_range()
            .map(|(lo, hi)| (clamp_caret(&base, lo), clamp_caret(&base, hi)));

        let replace_sel = |state: &mut State, repl: &str, shell: &mut Shell<'_, Message>| -> bool {
            let Some((lo, hi)) = sel else { return false };
            let mut s = base.clone();
            s.replace_range(lo..hi, repl);
            state.caret = lo + repl.len();
            state.selection = None;
            state.pending = Some(s.clone());
            self.publish_content(&s, shell);
            true
        };

        let insert_at_caret = |state: &mut State, repl: &str, shell: &mut Shell<'_, Message>| {
            let mut s = base.clone();
            s.insert_str(caret, repl);
            state.caret = caret + repl.len();
            state.selection = None;
            state.pending = Some(s.clone());
            self.publish_content(&s, shell);
        };

        match key {
            keyboard::Key::Named(Named::Backspace) => {
                if !replace_sel(state, "", shell) && caret > 0 {
                    let prev = Self::prev_boundary(&base, caret);
                    let mut s = base;
                    s.replace_range(prev..caret, "");
                    state.caret = prev;
                    state.selection = None;
                    state.pending = Some(s.clone());
                    self.publish_content(&s, shell);
                }
            }
            keyboard::Key::Named(Named::Delete) => {
                if !replace_sel(state, "", shell) && caret < base.len() {
                    let next = Self::next_boundary(&base, caret);
                    let mut s = base;
                    s.replace_range(caret..next, "");
                    state.selection = None;
                    state.pending = Some(s.clone());
                    self.publish_content(&s, shell);
                }
            }
            keyboard::Key::Named(Named::ArrowLeft) => {
                let target = match sel.filter(|_| !shift) {
                    Some((lo, _)) => lo,
                    None if ctrl => Self::prev_word(&base, caret),
                    None => Self::prev_boundary(&base, caret),
                };
                Self::move_caret(state, target, shift);
            }
            keyboard::Key::Named(Named::ArrowRight) => {
                let target = match sel.filter(|_| !shift) {
                    Some((_, hi)) => hi,
                    None if ctrl => Self::next_word(&base, caret),
                    None => Self::next_boundary(&base, caret),
                };
                Self::move_caret(state, target, shift);
            }
            keyboard::Key::Named(dir @ (Named::ArrowUp | Named::ArrowDown)) => {
                let mut eff = self.text.clone();
                eff.content = base.clone();
                let target = Self::line_step(&eff, caret, *dir == Named::ArrowDown);
                Self::move_caret(state, target, shift);
            }
            keyboard::Key::Named(Named::Home) => {
                Self::move_caret(state, Self::line_start(&base, caret), shift);
            }
            keyboard::Key::Named(Named::End) => {
                Self::move_caret(state, Self::line_end(&base, caret), shift);
            }
            keyboard::Key::Character(c) if ctrl && c.as_str() == "a" => {
                state.selection = Some(0);
                state.caret = base.len();
            }
            keyboard::Key::Character(c) if ctrl && (c.as_str() == "c" || c.as_str() == "x") => {
                if let Some((lo, hi)) = sel {
                    clipboard.write(ClipboardKind::Standard, base[lo..hi].to_string());
                    if c.as_str() == "x" {
                        replace_sel(state, "", shell);
                    }
                }
            }
            keyboard::Key::Character(c) if ctrl && c.as_str() == "v" => {
                if let Some(paste) = clipboard
                    .read(ClipboardKind::Standard)
                    .map(|s| sanitize_paste(&s))
                    .filter(|s| !s.is_empty())
                    && !replace_sel(state, &paste, shell)
                {
                    insert_at_caret(state, &paste, shell);
                }
            }
            keyboard::Key::Named(Named::Enter) => {
                if !replace_sel(state, "\n", shell) {
                    insert_at_caret(state, "\n", shell);
                }
            }
            _ => {
                if !ctrl
                    && let Some(t) = text
                    && !t.is_empty()
                    && t.chars().all(|c| !c.is_control())
                    && !replace_sel(state, t, shell)
                {
                    insert_at_caret(state, t, shell);
                }
            }
        }
    }
}

impl Widget<Message, Theme, Renderer> for TextOverlay {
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
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        self.on_event(tree, event, layout, cursor, clipboard, shell);
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<State>();
        let accent = theme.extended_palette().primary.base.color;
        let widget_bounds = layout.bounds();
        let pt = |v: Vec2| iced::Point::new(v.x, v.y);
        let translation = iced::Vector::new(widget_bounds.x, widget_bounds.y);

        let mut others_frame = Frame::new(renderer, widget_bounds.size());
        for other in &self.others {
            if let Some((_, _, corners)) = self.other_box(other) {
                let path = Path::new(|b| {
                    b.move_to(pt(corners[0]));
                    b.line_to(pt(corners[1]));
                    b.line_to(pt(corners[2]));
                    b.line_to(pt(corners[3]));
                    b.close();
                });
                others_frame.stroke(
                    &path,
                    Stroke::default()
                        .with_color(OUTLINE.scale_alpha(0.5))
                        .with_width(1.5),
                );
                others_frame.stroke(
                    &path,
                    Stroke::default()
                        .with_color(Color::WHITE.scale_alpha(0.5))
                        .with_width(1.0),
                );
            }
        }

        let anchor = match (self.active, self.anchor_screen()) {
            (true, Some(a)) => a,
            _ => {
                let others_geometry = others_frame.into_geometry();
                renderer.with_translation(translation, |renderer| {
                    renderer.draw_geometry(others_geometry);
                });
                return;
            }
        };

        let is_active = state.caret_idx == Some(self.idx);

        let eff_text = self.effective_text(state);
        let shaped = is_active.then(|| text_render::ShapedText::shape(&eff_text));

        let (block_w, block_h) = match &shaped {
            Some(s) => s.measure(),
            None => self.measured(state, &eff_text),
        };
        let h = self.half_extents_for(block_w, block_h);
        let corners = self.corners_for(anchor, h);
        let (scale_h, rot_h) = self.handle_positions_for(anchor, h);
        let top_mid = (corners[0] + corners[1]) * 0.5;

        let box_path = Path::new(|b| {
            b.move_to(pt(corners[0]));
            b.line_to(pt(corners[1]));
            b.line_to(pt(corners[2]));
            b.line_to(pt(corners[3]));
            b.close();
            b.move_to(pt(top_mid));
            b.line_to(pt(rot_h));
        });
        let mut frame = Frame::new(renderer, widget_bounds.size());

        if is_active && let Some((lo, hi)) = state.sel_range() {
            let sel_fill = accent.scale_alpha(0.35);
            for (rx, ry, rw, rh) in shaped.as_ref().unwrap().selection_rects(lo, hi) {
                let quad = Path::new(|b| {
                    b.move_to(pt(self.block_to_screen(anchor, h, rx, ry)));
                    b.line_to(pt(self.block_to_screen(anchor, h, rx + rw, ry)));
                    b.line_to(pt(self.block_to_screen(anchor, h, rx + rw, ry + rh)));
                    b.line_to(pt(self.block_to_screen(anchor, h, rx, ry + rh)));
                    b.close();
                });
                frame.fill(&quad, sel_fill);
            }
        }

        frame.stroke(
            &box_path,
            Stroke::default().with_color(OUTLINE).with_width(3.0),
        );
        frame.stroke(
            &box_path,
            Stroke::default().with_color(Color::WHITE).with_width(1.5),
        );

        if is_active && state.typing && state.sel_range().is_none() {
            let caret = clamp_caret(&eff_text.content, state.caret);
            let (top, bot) = self.caret_segment(anchor, shaped.as_ref().unwrap(), h, caret);
            let caret_path = Path::new(|b| {
                b.move_to(pt(top));
                b.line_to(pt(bot));
            });
            frame.stroke(
                &caret_path,
                Stroke::default().with_color(OUTLINE).with_width(3.5),
            );
            frame.stroke(
                &caret_path,
                Stroke::default().with_color(accent).with_width(2.0),
            );
        }

        let mut handle_frame = Frame::new(renderer, widget_bounds.size());
        let mut handle = |c: Vec2, r: f32, fill: Color| {
            let path = Path::circle(pt(c), r);
            handle_frame.fill(&path, fill);
            handle_frame.stroke(&path, Stroke::default().with_color(OUTLINE).with_width(1.5));
        };
        for c in corners {
            handle(c, HANDLE_R, Color::WHITE);
        }
        handle(scale_h, HANDLE_R, accent);
        handle(rot_h, HANDLE_R, accent);

        let others_geometry = others_frame.into_geometry();
        let geometry = frame.into_geometry();
        let handle_geometry = handle_frame.into_geometry();
        renderer.with_translation(translation, |renderer| {
            renderer.draw_geometry(others_geometry);
            renderer.draw_geometry(geometry);
            renderer.draw_geometry(handle_geometry);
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
            return match drag.grab {
                Grab::Move => mouse::Interaction::Grabbing,
                Grab::Text => mouse::Interaction::Text,
                _ => mouse::Interaction::Crosshair,
            };
        }
        let Some(local) = cursor.position_in(layout.bounds()).map(|p| vec2(p.x, p.y)) else {
            return mouse::Interaction::None;
        };
        if state.alt && self.active {
            return mouse::Interaction::Crosshair;
        }
        match self.hit(local) {
            Some(Grab::Move) => mouse::Interaction::Grab,
            Some(Grab::Text) => mouse::Interaction::Text,
            Some(_) => mouse::Interaction::Crosshair,
            None => {
                if self.other_hit(local).is_some() {
                    mouse::Interaction::Pointer
                } else {
                    mouse::Interaction::None
                }
            }
        }
    }
}

impl<'a> From<TextOverlay> for Element<'a, Message> {
    fn from(o: TextOverlay) -> Self {
        Element::new(o)
    }
}

impl TextOverlay {
    fn on_event(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
    ) {
        let state = tree.state.downcast_mut::<State>();
        let bounds = layout.bounds();
        let local = cursor.position_in(bounds).map(|p| vec2(p.x, p.y));

        if state.caret_idx != Some(self.idx) {
            state.caret_idx = Some(self.idx);
            state.caret = self.content().len();
            state.selection = None;
            state.pending = None;
            state.typing = self.active;
        }
        if state.pending.as_deref() == Some(self.content()) {
            state.pending = None;
        }
        let clamp_against = state.pending.as_deref().unwrap_or(self.content());
        state.caret = clamp_caret(clamp_against, state.caret);
        if let Some(sel) = state.selection {
            state.selection = Some(clamp_caret(clamp_against, sel));
        }

        let allow_space = !(self.active && state.typing);
        if state.drag.is_none()
            && viewport_nav::handle(&mut state.nav, event, bounds, cursor, allow_space, shell)
        {
            shell.request_redraw();
            return;
        }

        if let Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) = event {
            state.shift = modifiers.shift();
            state.alt = modifiers.alt();
            return;
        }

        if let Event::Keyboard(keyboard::Event::KeyPressed {
            text,
            key,
            modifiers,
            ..
        }) = event
        {
            if !self.active || !state.typing || shell.is_event_captured() {
                return;
            }
            if let keyboard::Key::Named(keyboard::key::Named::Escape) = key {
                state.typing = false;
                state.selection = None;
                shell.capture_event();
                shell.request_redraw();
                return;
            }
            if modifiers.command()
                && let keyboard::Key::Character(c) = key
                && matches!(c.to_lowercase().as_str(), "z" | "y")
            {
                return;
            }
            state.shift = modifiers.shift();
            self.handle_keyboard(state, text.as_deref(), key, *modifiers, clipboard, shell);
            shell.capture_event();
            shell.request_redraw();
            return;
        }

        let Event::Mouse(mouse_event) = event else {
            return;
        };

        match mouse_event {
            mouse::Event::ButtonPressed(mouse::Button::Left) => {
                let Some(local) = local else {
                    state.typing = false;
                    return;
                };
                if state.alt {
                    if self.active {
                        shell.publish(EditMsg::PickColor(self.idx, local.x, local.y).into());
                    }
                    shell.capture_event();
                    return;
                }
                let Some(grab) = self.hit(local) else {
                    state.typing = false;
                    if let Some(other_idx) = self.other_hit(local) {
                        shell.publish(EditMsg::SetActive(other_idx).into());
                        shell.capture_event();
                        shell.request_redraw();
                    } else if self.active && !self.content().is_empty() {
                        shell.publish(EditMsg::ClearActive.into());
                        shell.request_redraw();
                    } else {
                        self.place_at(state, local, shell);
                    }
                    return;
                };
                if matches!(grab, Grab::Text | Grab::Move) {
                    state.typing = true;
                }
                let text_anchor = if grab == Grab::Text
                    && let Some(anchor) = self.anchor_screen()
                {
                    let c = self.caret_from_cursor(anchor, local);
                    state.caret = c;
                    state.selection = Some(c);
                    c
                } else {
                    state.caret
                };
                state.drag = Some(DragState {
                    grab,
                    start_cursor: local,
                    start_x: self.text.x,
                    start_y: self.text.y,
                    start_size: self.text.size,
                    start_rotation: self.text.rotation,
                    text_anchor,
                    moved: false,
                });
                shell.capture_event();
                shell.request_redraw();
            }
            mouse::Event::CursorMoved { .. } => {
                let Some(local) = local else { return };
                let Some(drag) = &mut state.drag else { return };
                if (local - drag.start_cursor).length() > DRAG_THRESHOLD {
                    drag.moved = true;
                }
                if drag.grab == Grab::Text {
                    if let Some(anchor) = self.anchor_screen() {
                        let anchor_byte = drag.text_anchor;
                        state.caret = self.caret_from_cursor(anchor, local);
                        state.selection = Some(anchor_byte);
                    }
                } else {
                    let shift = state.shift;
                    let drag = state.drag.as_ref().unwrap();
                    self.publish_drag(drag, local, shift, shell);
                }
                shell.capture_event();
                shell.request_redraw();
            }
            mouse::Event::ButtonReleased(mouse::Button::Left) => {
                if let Some(drag) = state.drag.take() {
                    if drag.grab == Grab::Text && !drag.moved {
                        state.selection = None;
                    }
                    shell.capture_event();
                    shell.request_redraw();
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modifiers::kinds::{Crop, Resize, ResizeFilter, ResizeMode};
    use crate::modifiers::{Modifier, ModifierKind};
    use crate::wgpu::media::image_data::ImageData;

    const W: u32 = 400;
    const H: u32 = 300;

    fn text(x: f32) -> Text {
        Text {
            content: "HHHH".into(),
            size: 40.0,
            x,
            ..Default::default()
        }
    }

    fn half() -> Modifier {
        Modifier::new(ModifierKind::Resize(Resize {
            mode: ResizeMode::Percent,
            width: 50.0,
            height: 50.0,
            filter: ResizeFilter::Bilinear,
            lock_aspect: true,
        }))
    }

    fn right_half() -> Modifier {
        Modifier::new(ModifierKind::Crop(Crop {
            x: 200.0,
            y: 0.0,
            width: 200.0,
            height: 300.0,
        }))
    }

    fn program(stack: Vec<Modifier>, turns: u8) -> ViewProgram {
        let mut p = ViewProgram::default();
        p.set_image(ImageData::new(vec![0u8; (W * H * 4) as usize], W, H));
        p.modifiers_mut().extend(stack);
        p.set_bounds(Rectangle::new(iced::Point::ORIGIN, Size::new(800.0, 600.0)));
        for _ in 0..turns {
            p.rotate();
        }
        p.fit();
        p
    }

    fn bbox(points: impl IntoIterator<Item = Vec2>) -> (Vec2, Vec2) {
        points.into_iter().fold(
            (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)),
            |(lo, hi), p| (lo.min(p), hi.max(p)),
        )
    }

    fn ink_on_screen(p: &ViewProgram) -> (Vec2, Vec2) {
        let layers = crate::modifiers::text_raster::build_layers(&p.modifiers, W, H);
        let src = vec![0u8; (W * H * 4) as usize];
        let out = crate::modifiers::cpu::render_full(&p.modifiers, &layers, &[], &src, W, H);
        let (dw, dh) = p.document_size().expect("a document");
        let (mut lo, mut hi) = (vec2(f32::MAX, f32::MAX), vec2(0.0f32, 0.0f32));
        for y in 0..dh {
            for x in 0..dw {
                if out[((y * dw + x) * 4) as usize] > 128 {
                    lo = lo.min(vec2(x as f32, y as f32));
                    hi = hi.max(vec2(x as f32 + 1.0, y as f32 + 1.0));
                }
            }
        }
        assert!(hi.x > lo.x, "no text was rendered");
        let doc = vec2(dw as f32, dh as f32);
        bbox(
            [lo, vec2(hi.x, lo.y), hi, vec2(lo.x, hi.y)]
                .map(|c| p.image_uv_to_screen(c / doc).expect("on screen")),
        )
    }

    #[test]
    fn the_box_follows_the_text_when_the_view_is_turned_or_flipped() {
        let t = Text {
            rotation: 30.0,
            ..text(0.4)
        };
        for turns in 0..4 {
            for flips in 0..3 {
                let mut p = program(vec![Modifier::new(ModifierKind::Text(t.clone()))], turns);
                match flips {
                    1 => p.flip_horizontal(),
                    2 => p.flip_vertical(),
                    _ => {}
                }
                let o = TextOverlay::new(p.clone(), Some((0, &t)), vec![]);
                let anchor = o.anchor_screen().unwrap();
                let k = o.px_scale();
                let h = o.half_extents();
                let turn = Mat2::from_angle(t.rotation.to_radians());
                let size = vec2(W as f32, H as f32);
                for (corner, local) in o.corners_for(anchor, h).into_iter().zip([
                    vec2(-h.x, -h.y),
                    vec2(h.x, -h.y),
                    vec2(h.x, h.y),
                    vec2(-h.x, h.y),
                ]) {
                    let uv = vec2(t.x, t.y) + turn * (local / k) / size;
                    let want = p.stage_uv_to_screen(0, uv).unwrap();
                    assert!(
                        (corner - want).length() < 0.5,
                        "turned {turns}, flip {flips}: box corner {local:?} drawn at \
                         {corner:?}, but that point of the text is at {want:?}"
                    );
                }
            }
        }
    }

    fn box_on_screen(p: &ViewProgram, idx: usize, t: &Text) -> (Vec2, Vec2) {
        let o = TextOverlay::new(p.clone(), Some((idx, t)), vec![]);
        let anchor = o.anchor_screen().expect("on screen");
        bbox(o.corners_for(anchor, o.half_extents()))
    }

    fn fit(p: &ViewProgram, idx: usize, t: &Text) -> (Vec2, Vec2) {
        let (ilo, ihi) = ink_on_screen(p);
        let (blo, bhi) = box_on_screen(p, idx, t);
        let size = bhi - blo;
        let offset = ((ilo + ihi) - (blo + bhi)) * 0.5 / size;
        ((ihi - ilo) / size, offset)
    }

    fn key(
        overlay: &mut TextOverlay,
        tree: &mut Tree,
        named: keyboard::key::Named,
        modifiers: keyboard::Modifiers,
    ) {
        let node = layout::Node::new(Size::new(800.0, 600.0));
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        let key = keyboard::Key::Named(named);
        overlay.on_event(
            tree,
            &Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Unidentified(
                    keyboard::key::NativeCode::Unidentified,
                ),
                location: keyboard::Location::Standard,
                modifiers,
                text: None,
                repeat: false,
            }),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &mut iced::advanced::clipboard::Null,
            &mut shell,
        );
    }

    fn click(overlay: &mut TextOverlay, tree: &mut Tree, at: Vec2) -> Vec<Message> {
        let node = layout::Node::new(Size::new(800.0, 600.0));
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        overlay.on_event(
            tree,
            &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            Layout::new(&node),
            mouse::Cursor::Available(iced::Point::new(at.x, at.y)),
            &mut iced::advanced::clipboard::Null,
            &mut shell,
        );
        drop(shell);
        messages
    }

    fn typing_in(content: &str) -> (TextOverlay, Tree) {
        let mut p = program(vec![], 0);
        let t = Text {
            content: content.into(),
            size: 40.0,
            ..Default::default()
        };
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Text(t.clone())));
        let mut overlay = TextOverlay::new(p, Some((0, &t)), vec![]);
        let mut tree = Tree {
            tag: tree::Tag::of::<State>(),
            state: tree::State::new(State::default()),
            children: vec![],
        };
        let _ = press(&mut overlay, &mut tree, "");
        (overlay, tree)
    }

    fn caret(tree: &Tree) -> usize {
        tree.state.downcast_ref::<State>().caret
    }

    #[test]
    fn ctrl_arrows_jump_a_word_at_a_time() {
        use keyboard::key::Named;
        let (mut o, mut tree) = typing_in("one two  three");
        let ctrl = keyboard::Modifiers::CTRL;
        assert_eq!(caret(&tree), 14);
        key(&mut o, &mut tree, Named::ArrowLeft, ctrl);
        assert_eq!(caret(&tree), 9);
        key(&mut o, &mut tree, Named::ArrowLeft, ctrl);
        assert_eq!(caret(&tree), 4);
        key(&mut o, &mut tree, Named::ArrowRight, ctrl);
        assert_eq!(caret(&tree), 9);
        key(
            &mut o,
            &mut tree,
            Named::ArrowLeft,
            keyboard::Modifiers::empty(),
        );
        assert_eq!(caret(&tree), 8, "a plain arrow still moves one character");
    }

    #[test]
    fn up_and_down_move_the_caret_between_lines() {
        use keyboard::key::Named;
        let (mut o, mut tree) = typing_in("abc\ndef");
        let none = keyboard::Modifiers::empty();
        assert_eq!(caret(&tree), 7);
        key(&mut o, &mut tree, Named::ArrowUp, none);
        assert_eq!(caret(&tree), 3, "Up from the end of the second line");
        key(&mut o, &mut tree, Named::ArrowUp, none);
        assert_eq!(caret(&tree), 0, "Up on the first line goes to the start");
        key(&mut o, &mut tree, Named::ArrowDown, none);
        assert_eq!(caret(&tree), 4, "Down from the start of the first line");
        key(&mut o, &mut tree, Named::ArrowDown, none);
        assert_eq!(caret(&tree), 7, "Down on the last line goes to the end");
    }

    #[test]
    fn clicking_empty_canvas_places_an_empty_box_or_starts_a_new_one() {
        let p = program(vec![], 0);
        let at = p.image_uv_to_screen(vec2(0.25, 0.75)).unwrap();

        let (mut empty, mut tree) = typing_in("");
        let msgs = click(&mut empty, &mut tree, at);
        assert!(
            msgs.iter().any(|m| matches!(m,
                Message::Edit(EditMsg::Update(0, ModifierParam::TextX(x))) if (x - 0.25).abs() < 1e-3)),
            "the empty box did not move to the click: {msgs:?}"
        );

        let mut none = TextOverlay::new(p.clone(), None, vec![]);
        let mut tree = Tree {
            tag: tree::Tag::of::<State>(),
            state: tree::State::new(State::default()),
            children: vec![],
        };
        let msgs = click(&mut none, &mut tree, at);
        assert!(
            msgs.iter().any(|m| matches!(m,
                Message::Edit(EditMsg::AddTextAt(x, y)) if (x - 0.25).abs() < 1e-3 && (y - 0.75).abs() < 1e-3)),
            "a click with no box selected did not start a new one: {msgs:?}"
        );

        let (mut filled, mut tree) = typing_in("keep");
        let msgs = click(&mut filled, &mut tree, at);
        assert!(
            msgs.iter()
                .any(|m| matches!(m, Message::Edit(EditMsg::ClearActive))),
            "a click off a box with text should deselect it first: {msgs:?}"
        );
    }

    fn press(overlay: &mut TextOverlay, tree: &mut Tree, ch: &str) -> (bool, Vec<Message>) {
        press_with(overlay, tree, ch, keyboard::Modifiers::default())
    }

    fn press_with(
        overlay: &mut TextOverlay,
        tree: &mut Tree,
        ch: &str,
        modifiers: keyboard::Modifiers,
    ) -> (bool, Vec<Message>) {
        let node = layout::Node::new(Size::new(800.0, 600.0));
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        let key = keyboard::Key::Character(ch.into());
        overlay.on_event(
            tree,
            &Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Unidentified(
                    keyboard::key::NativeCode::Unidentified,
                ),
                location: keyboard::Location::Standard,
                modifiers,
                text: Some(ch.into()),
                repeat: false,
            }),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &mut iced::advanced::clipboard::Null,
            &mut shell,
        );
        let captured = shell.is_event_captured();
        drop(shell);
        (captured, messages)
    }

    #[test]
    fn alt_click_picks_a_color_for_the_active_box_only() {
        let p = program(vec![], 0);
        let at = p.image_uv_to_screen(vec2(0.2, 0.2)).unwrap();
        let alt = |o: &mut TextOverlay, tree: &mut Tree| {
            let node = layout::Node::new(Size::new(800.0, 600.0));
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            o.on_event(
                tree,
                &Event::Keyboard(keyboard::Event::ModifiersChanged(keyboard::Modifiers::ALT)),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
            );
        };
        let (mut o, mut tree) = typing_in("abc");
        alt(&mut o, &mut tree);
        let msgs = click(&mut o, &mut tree, at);
        assert!(
            matches!(msgs.as_slice(), [Message::Edit(EditMsg::PickColor(0, ..))]),
            "{msgs:?}"
        );

        let mut none = TextOverlay::new(p, None, vec![]);
        let mut tree = Tree {
            tag: tree::Tag::of::<State>(),
            state: tree::State::new(State::default()),
            children: vec![],
        };
        alt(&mut none, &mut tree);
        let msgs = click(&mut none, &mut tree, at);
        assert!(
            msgs.is_empty(),
            "with no box to color, Alt-click did {msgs:?}"
        );
    }

    #[test]
    fn undo_and_redo_keys_pass_through_while_typing() {
        let (mut o, mut tree) = typing_in("abc");
        let ctrl = keyboard::Modifiers::CTRL;
        let shift = ctrl | keyboard::Modifiers::SHIFT;
        for (ch, mods) in [("z", ctrl), ("y", ctrl), ("Z", shift)] {
            let (captured, messages) = press_with(&mut o, &mut tree, ch, mods);
            assert!(
                !captured && messages.is_empty(),
                "the text box swallowed {ch} with {mods:?}, so undo never reached the app"
            );
        }
        let (captured, _) = press_with(&mut o, &mut tree, "a", ctrl);
        assert!(captured, "Ctrl+A should still select all in the box");
    }

    #[test]
    fn a_text_box_the_tool_activates_takes_keys_without_a_click() {
        let t = text(0.5);
        let p = program(vec![Modifier::new(ModifierKind::Text(t.clone()))], 0);
        let mut overlay = TextOverlay::new(p, Some((0, &t)), vec![]);
        let mut tree = Tree {
            tag: overlay.tag(),
            state: overlay.state(),
            children: vec![],
        };

        let (captured, messages) = press(&mut overlay, &mut tree, "d");
        assert!(
            captured && !messages.is_empty(),
            "pressing T and typing \"d\" left the key uncaptured, so it reached \
             the global shortcuts and switched to the Draw tool instead of typing"
        );
    }

    #[test]
    fn the_text_box_sits_on_the_rendered_text() {
        let t = text(0.5);
        let (want, want_off) = fit(
            &program(vec![Modifier::new(ModifierKind::Text(t.clone()))], 0),
            0,
            &t,
        );
        let tt = |x| Modifier::new(ModifierKind::Text(text(x)));
        let cases = [
            ("text then resize", vec![tt(0.5), half()], 0, 0, 0.5),
            ("text then crop", vec![tt(0.75), right_half()], 0, 0, 0.75),
            ("resize then text", vec![half(), tt(0.5)], 1, 0, 0.5),
            ("quarter-turned view", vec![tt(0.5)], 0, 1, 0.5),
        ];
        for (label, stack, idx, turns, x) in cases {
            let p = program(stack, turns);
            let (ratio, off) = fit(&p, idx, &text(x));
            let (want, want_off) = if turns % 2 == 1 {
                (vec2(want.y, want.x), vec2(-want_off.y, want_off.x))
            } else {
                (want, want_off)
            };
            assert!(
                (ratio - want).abs().max_element() < 0.1 * want.max_element()
                    && (off - want_off).abs().max_element() < 0.05,
                "{label}: the rendered text fills {ratio:?} of the box on screen, \
                 offset {off:?} from its center, but {want:?} offset {want_off:?} \
                 with nothing applied, so the box is not where or how big the text \
                 is drawn"
            );
        }
    }
}
