//! Edit-mode state: the active tool and the modifier stack's message handling.
//!
//! Modifiers live in an ordered list the user can reorder freely; nothing here
//! restricts what may sit where. Geometry-changing modifiers are handled by the
//! renderer's planning, not by constraining the stack.
//!
//! An edit is resolved against the size that modifier *receives*, via
//! stage_input_size, not against the source. The two differ as soon as anything
//! upstream resizes or crops, and a parameter clamped against the wrong one
//! produces a document the panel never showed. A modifier about to be appended
//! asks for index len(), which is the chain's current output.
//!
//! A stack may hold any number of crops. The old one-crop rule was not a
//! product decision but a consequence of crop being a single display-time
//! window; as a chain stage each crop reframes whatever the one before it
//! produced, which is what makes crop, effect, crop possible.
//!
//! update refits the view by comparing the displayed size across the edit,
//! rather than listing the messages that resize. The list form only named Resize's
//! width and height, so editing a crop, dragging the crop overlay, disabling a
//! resize, or removing one all left the view scaled for the previous document.
//! Any new geometry-changing modifier would have joined them. Comparing sizes
//! also leaves a size-preserving edit alone, which matters because a refit
//! fights a user who zoomed in deliberately.
//!
//! The displayed size, not the document size, because the crop tool shows the
//! image before the crop it edits. Dragging a handle changes the document but
//! not what is on screen, and refitting on it threw away the zoom the user had
//! set to place the handle precisely. Opening and closing the tool is the
//! reverse: the view switches extents while the document keeps its size, so
//! SelectTool refits explicitly.
//!
//! Opening the crop tool on an image with no crop adds one covering the whole
//! frame, so the overlay has something to drag. If the tool closes with that
//! crop still covering the whole frame, it is removed: it does nothing, and as
//! a fixed pixel size it would cut the image back if an earlier resize later
//! grew it.
//!
//! The Draw and Text tools each need an enabled layer to work on. When an edit
//! removes or disables the last one, the tool falls back to Select rather than
//! staying selected with nothing to draw into.
//!
//! Undo and Redo restore a whole stack (see history.rs). Only messages that
//! edit the stack are recorded; selecting a tool, expanding a card or picking
//! the active one are not edits, and undoing them would feel like a no-op. A
//! tool's own scaffolding, like the full-frame crop the crop tool adds, is not
//! recorded either, so the first undo takes back the user's first change. A
//! restored stack can leave a tool with nothing to work on, so the same
//! fallbacks as after a removal run after it.
//!
//! CancelCrop is Escape in the crop tool: it puts back the rect the crop had
//! when the tool opened and closes the tool. A crop the tool added goes back to
//! the whole frame, so closing then removes it like any untouched one.

use std::{sync::Arc, time::Instant};

use iced::Task;

use crate::{
    app::{
        Message,
        history::{Coalesce, History, stack_hash},
    },
    components::notifications::Notification,
    modifiers::{
        Modifier, ModifierKind, ModifierParam, ModifierType,
        kinds::{Crop, CropRatio, Drawing, Pen, Text, fit_aspect},
        tool_target,
    },
    wgpu::view_program::ViewProgram,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tool {
    Select,
    Crop,
    Draw,
    Erase,
    Shape,
    Text,
}

#[derive(Debug, Clone)]
pub enum EditMsg {
    SelectTool(Tool),
    CancelCrop,
    Add(ModifierType),
    Remove(usize),
    ToggleExpanded(usize),
    ToggleEnabled(usize),
    Update(usize, ModifierParam),
    SetActive(usize),
    ClearActive,
    DragStart(usize),
    DragHover(usize),
    DragEnd,
    SetCropRect(usize, f32, f32, f32, f32),
    SetCropRatio(usize, CropRatio),
    ResetCrop(usize),
    NudgeCrop(f32, f32),
    AddTextAt(f32, f32),
    ResetModifier(usize),
    PickColor(usize, f32, f32),
    PasteStack(Vec<Modifier>, (u32, u32)),
    SetPen(Pen),
    Undo,
    Redo,
}

pub struct EditState {
    pub selected_tool: Tool,
    pub active: Option<usize>,
    pub dragging: Option<usize>,
    pub drag_hover: Option<usize>,
    pub tool_crop: Option<usize>,
    pub crop_before: Option<(usize, Crop)>,
    pub history: History,
    pub pen: Pen,
}

impl Default for EditState {
    fn default() -> Self {
        Self {
            selected_tool: Tool::Select,
            active: None,
            dragging: None,
            drag_hover: None,
            tool_crop: None,
            crop_before: None,
            history: History::default(),
            pen: Pen::default(),
        }
    }
}

fn records(msg: &EditMsg) -> bool {
    !matches!(
        msg,
        EditMsg::SelectTool(_)
            | EditMsg::ToggleExpanded(_)
            | EditMsg::SetActive(_)
            | EditMsg::ClearActive
            | EditMsg::DragStart(_)
            | EditMsg::DragHover(_)
            | EditMsg::SetPen(_)
            | EditMsg::Undo
            | EditMsg::Redo
    )
}

fn coalesce_key(msg: &EditMsg) -> Option<Coalesce> {
    match msg {
        EditMsg::Update(
            i,
            ModifierParam::DrawingStrokeStart(..)
            | ModifierParam::DrawingEraseStart(..)
            | ModifierParam::DrawingShapeStart(..),
        ) => Some(Coalesce::StrokeStart(*i)),
        EditMsg::Update(i, ModifierParam::DrawingShapeEnd(..)) => Some(Coalesce::Stroke(*i)),
        EditMsg::Update(i, ModifierParam::DrawingStrokeExtend(_)) => Some(Coalesce::Stroke(*i)),
        EditMsg::Update(i, ModifierParam::TextX(_) | ModifierParam::TextY(_)) => {
            Some(Coalesce::TextMove(*i))
        }
        EditMsg::Update(_, ModifierParam::DrawingUndoStroke | ModifierParam::DrawingClear) => None,
        EditMsg::Update(i, p) => Some(Coalesce::Param(*i, std::mem::discriminant(p))),
        EditMsg::SetCropRect(i, ..) => Some(Coalesce::CropRect(*i)),
        EditMsg::NudgeCrop(..) => Some(Coalesce::Nudge),
        _ => None,
    }
}

fn restore(state: &mut EditState, program: &mut ViewProgram, stack: Arc<Vec<Modifier>>) {
    program.modifiers = stack;
    program.mark_dirty();
    let len = program.modifiers.len();
    let is_crop = |i: usize| {
        program
            .modifiers
            .get(i)
            .is_some_and(|m| m.kind.as_crop().is_some())
    };
    state.active = state.active.filter(|&i| i < len);
    state.tool_crop = state.tool_crop.filter(|&i| is_crop(i));
    state.crop_before = state.crop_before.take().filter(|(i, _)| is_crop(*i));
    if state.selected_tool == Tool::Crop && !(0..len).any(is_crop) {
        state.crop_before = None;
        let _ = update_inner(state, program, false, EditMsg::SelectTool(Tool::Select));
    }
}

pub fn update(
    state: &mut EditState,
    program: &mut ViewProgram,
    timed: bool,
    msg: EditMsg,
) -> Task<Message> {
    let shown_before = program.effective_display_size();
    let task = match msg {
        EditMsg::Undo => {
            if let Some(prev) = state.history.undo(program.modifiers.clone()) {
                restore(state, program, prev);
            }
            Task::none()
        }
        EditMsg::Redo => {
            if let Some(next) = state.history.redo(program.modifiers.clone()) {
                restore(state, program, next);
            }
            Task::none()
        }
        msg => {
            let record = records(&msg);
            let key = coalesce_key(&msg);
            let before = program.modifiers.clone();
            let before_hash = record.then(|| stack_hash(&before));
            let task = update_inner(state, program, timed, msg);
            if before_hash.is_some_and(|h| h != stack_hash(&program.modifiers)) {
                state.history.record(before, key, Instant::now());
            }
            task
        }
    };
    drop_untouched_tool_crop(state, program);
    leave_a_tool_with_no_layer(state, program);
    program.selected_modifier = state.active;
    if program.effective_display_size() != shown_before {
        program.fit();
    }
    task
}

fn lock_crop_to_aspect(c: &mut Crop, aspect: f32, img_w: f32, img_h: f32, keep_width: bool) {
    let (mut w, mut h) = if keep_width {
        (c.width, c.width / aspect)
    } else {
        (c.height * aspect, c.height)
    };
    let s = ((img_w - c.x) / w).min((img_h - c.y) / h).min(1.0);
    w = (w * s).round().max(1.0);
    h = (h * s).round().max(1.0);
    (c.width, c.height) = (w, h);
}

fn leave_a_tool_with_no_layer(state: &mut EditState, program: &ViewProgram) {
    let wants: fn(&ModifierKind) -> bool = match state.selected_tool {
        Tool::Draw | Tool::Erase | Tool::Shape => |k| matches!(k, ModifierKind::Drawing(_)),
        Tool::Text => |k| matches!(k, ModifierKind::Text(_)),
        _ => return,
    };
    if !program
        .modifiers
        .iter()
        .any(|m| m.enabled && wants(&m.kind))
    {
        state.selected_tool = Tool::Select;
    }
}

fn drop_untouched_tool_crop(state: &mut EditState, program: &mut ViewProgram) {
    if state.selected_tool == Tool::Crop {
        return;
    }
    let Some(i) = state.tool_crop.take() else {
        return;
    };
    let full = program
        .stage_input_size(i)
        .map(|(w, h)| (w as f32, h as f32));
    let untouched = program
        .modifiers
        .get(i)
        .and_then(|m| m.kind.as_crop())
        .zip(full)
        .is_some_and(|(c, (w, h))| c.x == 0.0 && c.y == 0.0 && c.width == w && c.height == h);
    if untouched {
        program.modifiers_mut().remove(i);
        program.mark_dirty();
        state.active = match state.active {
            Some(a) if a == i => None,
            Some(a) if a > i => Some(a - 1),
            other => other,
        };
    }
}

fn update_inner(
    state: &mut EditState,
    program: &mut ViewProgram,
    timed: bool,
    msg: EditMsg,
) -> Task<Message> {
    match msg {
        EditMsg::CancelCrop => {
            if state.selected_tool != Tool::Crop {
                return Task::none();
            }
            if let Some((i, before)) = state.crop_before.take()
                && let Some(crop) = program
                    .modifiers_mut()
                    .get_mut(i)
                    .and_then(|m| m.kind.as_crop_mut())
            {
                *crop = before;
                program.mark_dirty();
            }
            return update_inner(state, program, timed, EditMsg::SelectTool(Tool::Select));
        }
        EditMsg::SelectTool(tool) => {
            if tool == Tool::Erase
                && tool_target(&program.modifiers, state.active, |m| {
                    m.enabled && matches!(m.kind, ModifierKind::Drawing(_))
                })
                .is_none()
            {
                return Task::done(Message::Notify(Notification::info(
                    "Nothing to erase yet: the eraser works on Drawing strokes.",
                )));
            }
            let was_crop = state.selected_tool == Tool::Crop;
            let is_crop = tool == Tool::Crop;
            let is_text = tool == Tool::Text;
            let is_draw = matches!(tool, Tool::Draw | Tool::Erase | Tool::Shape);
            state.selected_tool = tool;
            program.crop_tool_active = is_crop;
            if is_crop {
                let existing = tool_target(&program.modifiers, state.active, |m| {
                    m.enabled && m.kind.as_crop().is_some()
                });
                if let Some(idx) = existing {
                    state.active = Some(idx);
                } else {
                    let idx = program.modifiers.len();
                    let (iw, ih) = program
                        .stage_input_size(idx)
                        .or_else(|| program.image_size())
                        .map(|(w, h)| (w as f32, h as f32))
                        .unwrap_or((1.0, 1.0));
                    program
                        .modifiers_mut()
                        .push(Modifier::new(ModifierKind::Crop(Crop {
                            x: 0.0,
                            y: 0.0,
                            width: iw,
                            height: ih,
                        })));
                    state.active = Some(idx);
                    state.tool_crop = Some(idx);
                    program.mark_dirty();
                }
                state.crop_before = state.active.and_then(|i| {
                    let crop = program.modifiers.get(i)?.kind.as_crop()?;
                    Some((i, crop.clone()))
                });
                program.fit();
            } else if was_crop {
                program.fit();
            }
            if is_text {
                if let Some(idx) = tool_target(&program.modifiers, state.active, |m| {
                    m.enabled && matches!(m.kind, ModifierKind::Text(_))
                }) {
                    state.active = Some(idx);
                } else {
                    let idx = program.modifiers.len();
                    program
                        .modifiers_mut()
                        .push(Modifier::new(ModifierKind::Text(Text::default())));
                    state.active = Some(idx);
                    program.mark_dirty();
                }
            }
            if is_draw {
                if let Some(idx) = tool_target(&program.modifiers, state.active, |m| {
                    m.enabled && matches!(m.kind, ModifierKind::Drawing(_))
                }) {
                    state.active = Some(idx);
                } else {
                    let idx = program.modifiers.len();
                    program
                        .modifiers_mut()
                        .push(Modifier::new(ModifierKind::Drawing(Drawing::default())));
                    state.active = Some(idx);
                    program.mark_dirty();
                }
            }
        }
        EditMsg::Add(t) => {
            let is_crop = matches!(t, ModifierType::Crop);
            let is_text = matches!(t, ModifierType::Text);
            let is_draw = matches!(t, ModifierType::Drawing);
            if matches!(t, ModifierType::Trim) {
                if program.modifiers.iter().any(|m| m.kind.as_trim().is_some()) {
                    return Task::done(Message::Notify(Notification::warning(
                        "Only one Trim modifier is allowed.",
                    )));
                }
                if !timed {
                    return Task::done(Message::Notify(Notification::warning(
                        "Trim only applies to animations and video.",
                    )));
                }
            }
            let kind = if is_crop {
                let (iw, ih) = program
                    .stage_input_size(program.modifiers.len())
                    .or_else(|| program.image_size())
                    .map(|(w, h)| (w as f32, h as f32))
                    .unwrap_or((1.0, 1.0));
                ModifierKind::Crop(Crop {
                    x: 0.0,
                    y: 0.0,
                    width: iw,
                    height: ih,
                })
            } else {
                ModifierKind::from(t)
            };
            program.modifiers_mut().push(Modifier::new(kind));
            let idx = program.modifiers.len() - 1;
            state.active = Some(idx);
            if is_text {
                state.selected_tool = Tool::Text;
                program.crop_tool_active = false;
            }
            if is_draw {
                state.selected_tool = Tool::Draw;
                program.crop_tool_active = false;
            }
            program.mark_dirty();
        }
        EditMsg::Remove(i) => {
            if i < program.modifiers.len() {
                program.mark_dirty();
                program.modifiers_mut().remove(i);
                state.active = match state.active {
                    Some(a) if a == i => None,
                    Some(a) if a > i => Some(a - 1),
                    other => other,
                };
            }
        }
        EditMsg::ToggleExpanded(i) => {
            if let Some(m) = program.modifiers_mut().get_mut(i) {
                m.expanded = !m.expanded;
            }
        }
        EditMsg::ResetModifier(i) => {
            if let Some(m) = program.modifiers_mut().get_mut(i)
                && m.kind.can_reset()
            {
                m.kind = m.kind.reset_kind();
                program.mark_dirty();
            }
        }
        EditMsg::ToggleEnabled(i) => {
            if let Some(m) = program.modifiers_mut().get_mut(i) {
                m.enabled = !m.enabled;
            }
            program.mark_dirty();
        }
        EditMsg::Update(i, param) => {
            let stroke_edit = matches!(
                param,
                ModifierParam::DrawingStrokeStart(..)
                    | ModifierParam::DrawingEraseStart(..)
                    | ModifierParam::DrawingShapeStart(..)
                    | ModifierParam::DrawingShapeEnd(..)
                    | ModifierParam::DrawingStrokeExtend(_)
            );
            let img_size = program.stage_input_size(i);
            let keep = match param {
                ModifierParam::CropWidth(_) => Some(true),
                ModifierParam::CropHeight(_) => Some(false),
                _ => None,
            };
            let aspect = program.crop_aspect(i);
            if let Some(m) = program.modifiers_mut().get_mut(i) {
                m.apply_param(param, img_size);
                if let (Some(keep_width), Some(a), Some((iw, ih)), Some(c)) =
                    (keep, aspect, img_size, m.kind.as_crop_mut())
                {
                    lock_crop_to_aspect(c, a, iw as f32, ih as f32, keep_width);
                }
            }
            if !stroke_edit {
                program.mark_dirty();
            }
        }
        EditMsg::SetActive(i) => {
            if i < program.modifiers.len() {
                state.active = Some(i);
            }
        }
        EditMsg::ClearActive => {
            state.active = None;
        }
        EditMsg::DragStart(i) => {
            state.dragging = Some(i);
            state.drag_hover = Some(i);
        }
        EditMsg::DragHover(i) => {
            if state.dragging.is_some() {
                state.drag_hover = Some(i);
            }
        }
        EditMsg::DragEnd => {
            let source = state.dragging.take();
            let target = state.drag_hover.take();
            if let (Some(src), Some(tgt)) = (source, target)
                && src != tgt
            {
                let m = program.modifiers_mut().remove(src);
                let insert_at = if tgt > src { tgt - 1 } else { tgt };
                program.modifiers_mut().insert(insert_at, m);
                program.mark_dirty();
                if let Some(active) = state.active {
                    state.active = Some(if active == src {
                        insert_at
                    } else {
                        let after_remove = if active > src { active - 1 } else { active };
                        if after_remove >= insert_at {
                            after_remove + 1
                        } else {
                            after_remove
                        }
                    });
                }
            }
        }
        EditMsg::SetCropRatio(i, ratio) => {
            program.crop_ratio = ratio;
            let aspect = program.crop_aspect(i);
            let size = program.crop_overlay_bounds(i);
            let rect = program.crop_overlay_rect(i);
            if let (Some(a), Some((iw, ih)), Some((x, y, w, h))) = (aspect, size, rect)
                && let Some(c) = program
                    .modifiers_mut()
                    .get_mut(i)
                    .and_then(|m| m.kind.as_crop_mut())
            {
                let [x, y, w, h] = fit_aspect([x, y, w, h], a, iw, ih);
                (c.x, c.y, c.width, c.height) = (x, y, w, h);
                program.mark_dirty();
            }
        }
        EditMsg::ResetCrop(i) => {
            program.crop_ratio = CropRatio::Free;
            if let Some((iw, ih)) = program.crop_overlay_bounds(i)
                && let Some(c) = program
                    .modifiers_mut()
                    .get_mut(i)
                    .and_then(|m| m.kind.as_crop_mut())
            {
                (c.x, c.y, c.width, c.height) = (0.0, 0.0, iw, ih);
                program.mark_dirty();
            }
        }
        EditMsg::AddTextAt(x, y) => {
            let idx = program.modifiers.len();
            program
                .modifiers_mut()
                .push(Modifier::new(ModifierKind::Text(Text {
                    x,
                    y,
                    ..Text::default()
                })));
            state.active = Some(idx);
            program.mark_dirty();
        }
        EditMsg::NudgeCrop(dx, dy) => {
            let Some(i) = program.crop_edit_target() else {
                return Task::none();
            };
            let (mut ix, mut iy) = (dx, dy);
            for _ in 0..program.rotation() % 4 {
                (ix, iy) = (iy, -ix);
            }
            if program.mirrored() {
                ix = -ix;
            }
            if let (Some((iw, ih)), Some((x, y, w, h))) =
                (program.crop_overlay_bounds(i), program.crop_overlay_rect(i))
                && let Some(c) = program
                    .modifiers_mut()
                    .get_mut(i)
                    .and_then(|m| m.kind.as_crop_mut())
            {
                c.x = (x + ix).clamp(0.0, (iw - w).max(0.0));
                c.y = (y + iy).clamp(0.0, (ih - h).max(0.0));
                (c.width, c.height) = (w, h);
                program.mark_dirty();
            }
        }
        EditMsg::SetCropRect(i, x, y, w, h) => {
            if let Some(m) = program.modifiers_mut().get_mut(i)
                && let Some(crop) = m.kind.as_crop_mut()
            {
                crop.x = x;
                crop.y = y;
                crop.width = w;
                crop.height = h;
            }
            program.mark_dirty();
        }
        EditMsg::PickColor(i, x, y) => {
            let Some([r, g, b, _]) = program.color_at(glam::vec2(x, y)) else {
                return Task::none();
            };
            let rgb = [r, g, b].map(|c| c as f32 / 255.0);
            return match program.modifiers.get(i).map(|m| &m.kind) {
                Some(ModifierKind::Drawing(_)) => {
                    state.pen.color = rgb;
                    Task::none()
                }
                Some(ModifierKind::Text(_)) => update_inner(
                    state,
                    program,
                    timed,
                    EditMsg::Update(i, ModifierParam::TextColor(rgb)),
                ),
                _ => Task::none(),
            };
        }
        EditMsg::PasteStack(stack, source) => {
            let _ = update_inner(state, program, timed, EditMsg::SelectTool(Tool::Select));
            state.active = None;
            state.tool_crop = None;
            state.crop_before = None;
            program.paste_stack(stack, source);
        }
        EditMsg::SetPen(pen) => state.pen = pen,
        EditMsg::Undo | EditMsg::Redo => {}
    }
    Task::none()
}

#[cfg(test)]
mod fit_on_resize_tests {
    use super::*;
    use crate::modifiers::kinds::{Resize, ResizeFilter, ResizeMode};
    use crate::wgpu::media::image_data::ImageData;
    use glam::Vec2;
    use iced::Rectangle;

    const SRC_W: u32 = 800;
    const SRC_H: u32 = 600;

    fn program_with_resize() -> ViewProgram {
        let mut p = ViewProgram::default();
        p.set_fit_enlarges(true);
        p.set_image(ImageData::new(
            vec![255u8; (SRC_W * SRC_H * 4) as usize],
            SRC_W,
            SRC_H,
        ));
        p.set_bounds(Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 800.0,
        });
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Resize(Resize {
                mode: ResizeMode::Percent,
                width: 100.0,
                height: 100.0,
                filter: ResizeFilter::Lanczos,
                lock_aspect: true,
            })));
        p.fit();
        p
    }

    #[test]
    fn a_huge_image_refits_across_the_whole_slider_range() {
        const HUGE: u32 = 30000;
        let mut p = ViewProgram::default();
        p.set_fit_enlarges(true);
        p.set_image(ImageData::new(Vec::new(), HUGE, HUGE));
        p.set_bounds(Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1600.0,
            height: 900.0,
        });
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Resize(Resize {
                mode: ResizeMode::Percent,
                width: 100.0,
                height: 100.0,
                filter: ResizeFilter::Lanczos,
                lock_aspect: true,
            })));
        p.fit();

        for pct in [100.0f32, 75.0, 50.0, 10.0, 1.0] {
            edit(&mut p, ModifierParam::ResizeWidth(pct));

            let spec = crate::modifiers::plan::chain_output_spec(
                crate::modifiers::plan::ImageSpec::new(HUGE, HUGE),
                &crate::modifiers::plan::plan_modifiers(&p.modifiers),
            );
            let doc = Vec2::new(spec.w as f32, spec.h as f32);
            let on_screen = doc * p.scale();

            assert!(
                p.scale().is_finite() && p.scale() > 0.0,
                "{pct}%: scale is {}",
                p.scale()
            );
            assert!(
                on_screen.x <= 1601.0 && on_screen.y <= 901.0,
                "{pct}%: doc {doc:?} renders {on_screen:?}, overflowing the \
                 1600x900 viewport"
            );
            assert!(
                on_screen.x >= 1599.0 || on_screen.y >= 899.0,
                "{pct}%: doc {doc:?} renders {on_screen:?}, touching neither \
                 edge of the 1600x900 viewport"
            );
        }
    }

    #[test]
    fn every_edit_that_changes_the_document_refits() {
        // Both families that can resize the document, not just Resize's own
        // params: a list holding one kind is what let the crop and toggle
        // paths ship without a refit.
        let cases: Vec<(&str, ModifierParam)> = vec![
            ("width", ModifierParam::ResizeWidth(37.0)),
            ("height", ModifierParam::ResizeHeight(37.0)),
            ("crop-width", ModifierParam::CropWidth(120.0)),
            ("crop-height", ModifierParam::CropHeight(90.0)),
            ("crop-x", ModifierParam::CropX(40.0)),
            ("crop-y", ModifierParam::CropY(30.0)),
        ];

        let doc_of = |p: &ViewProgram| -> Vec2 {
            let spec = crate::modifiers::plan::chain_output_spec(
                crate::modifiers::plan::ImageSpec::new(SRC_W, SRC_H),
                &crate::modifiers::plan::plan_modifiers(&p.modifiers),
            );
            Vec2::new(spec.w as f32, spec.h as f32)
        };

        for (label, param) in cases {
            let is_crop = label.starts_with("crop-");
            let mut p = if is_crop {
                program_with_crop()
            } else {
                program_with_resize()
            };
            let before_doc = doc_of(&p);
            let before_scale = p.scale();

            edit(&mut p, param);

            let after_doc = doc_of(&p);
            assert_ne!(
                after_doc, before_doc,
                "{label}: the document did not change, so this case proves \
                 nothing about refitting. Fix the case, do not skip it."
            );

            let on_screen = after_doc * p.scale();
            let filled = (on_screen.x / 1000.0).max(on_screen.y / 800.0);
            assert!(
                on_screen.x <= 1000.0 + 1.0 && on_screen.y <= 800.0 + 1.0 && filled > 0.99,
                "{label}: the document changed from {before_doc:?} to \
                 {after_doc:?} but the view was not refitted (scale stayed \
                 {before_scale}), so it now renders {on_screen:?} inside the \
                 1000x800 viewport"
            );
        }
    }

    fn edit(p: &mut ViewProgram, param: ModifierParam) {
        let _ = update(
            &mut EditState::default(),
            p,
            false,
            EditMsg::Update(0, param),
        );
    }

    #[test]
    fn a_second_crop_can_be_added_and_reframes_what_the_first_produced() {
        use crate::modifiers::plan::{ImageSpec, chain_output_spec, plan_modifiers};

        let mut p = program_with_resize();
        p.modifiers_mut().clear();
        let mut st = EditState::default();

        let _ = update(&mut st, &mut p, false, EditMsg::Add(ModifierType::Crop));
        let _ = update(
            &mut st,
            &mut p,
            false,
            EditMsg::SetCropRect(0, 0.0, 0.0, 400.0, 300.0),
        );
        let _ = update(&mut st, &mut p, false, EditMsg::Add(ModifierType::Crop));
        let _ = update(
            &mut st,
            &mut p,
            false,
            EditMsg::SetCropRect(1, 10.0, 20.0, 100.0, 80.0),
        );

        assert_eq!(
            p.modifiers
                .iter()
                .filter(|m| m.kind.as_crop().is_some())
                .count(),
            2,
            "the second crop was refused"
        );
        assert_eq!(
            chain_output_spec(ImageSpec::new(SRC_W, SRC_H), &plan_modifiers(&p.modifiers)),
            ImageSpec::new(100, 80),
            "the second crop takes 100x80 of the 400x300 the first produced"
        );
    }

    #[test]
    fn removing_or_hiding_the_last_layer_puts_the_tool_down() {
        for (tool, hide) in [
            (Tool::Draw, false),
            (Tool::Draw, true),
            (Tool::Text, false),
            (Tool::Text, true),
        ] {
            let mut p = program_with_resize();
            p.modifiers_mut().clear();
            let mut st = EditState::default();
            let _ = update(&mut st, &mut p, false, EditMsg::SelectTool(tool.clone()));
            assert_eq!(st.selected_tool, tool);

            let msg = if hide {
                EditMsg::ToggleEnabled(0)
            } else {
                EditMsg::Remove(0)
            };
            let _ = update(&mut st, &mut p, false, msg);
            assert_eq!(
                st.selected_tool,
                Tool::Select,
                "{tool:?} stayed selected after its only layer was {}, so \
                 the canvas silently ignores every click",
                if hide { "hidden" } else { "removed" }
            );
        }
    }

    #[test]
    fn escape_in_the_crop_tool_puts_the_crop_back() {
        let rect = |p: &ViewProgram| {
            let c = p.modifiers[0].kind.as_crop().expect("a crop");
            (c.x, c.y, c.width, c.height)
        };
        let mut p = program_with_crop();
        let mut st = EditState::default();
        let _ = update(
            &mut st,
            &mut p,
            false,
            EditMsg::SetCropRect(0, 10.0, 10.0, 100.0, 80.0),
        );
        let _ = update(&mut st, &mut p, false, EditMsg::SelectTool(Tool::Crop));
        let _ = update(
            &mut st,
            &mut p,
            false,
            EditMsg::SetCropRect(0, 0.0, 0.0, 5.0, 5.0),
        );

        let _ = update(&mut st, &mut p, false, EditMsg::CancelCrop);
        assert_eq!(
            rect(&p),
            (10.0, 10.0, 100.0, 80.0),
            "Escape kept the stray drag instead of the crop the tool opened with"
        );
        assert_eq!(st.selected_tool, Tool::Select);

        let mut p = program_with_resize();
        p.modifiers_mut().clear();
        let mut st = EditState::default();
        let _ = update(&mut st, &mut p, false, EditMsg::SelectTool(Tool::Crop));
        let _ = update(
            &mut st,
            &mut p,
            false,
            EditMsg::SetCropRect(0, 0.0, 0.0, 5.0, 5.0),
        );
        let _ = update(&mut st, &mut p, false, EditMsg::CancelCrop);
        assert!(
            p.modifiers.iter().all(|m| m.kind.as_crop().is_none()),
            "cancelling a crop the tool itself added left it in the stack"
        );
    }

    #[test]
    fn closing_the_crop_tool_untouched_leaves_no_crop_behind() {
        let crops = |p: &ViewProgram| {
            p.modifiers
                .iter()
                .filter(|m| m.kind.as_crop().is_some())
                .count()
        };
        let mut p = program_with_resize();
        p.modifiers_mut().clear();
        let mut st = EditState::default();

        let _ = update(&mut st, &mut p, false, EditMsg::SelectTool(Tool::Crop));
        assert_eq!(crops(&p), 1, "the tool needs a crop to show");
        let _ = update(&mut st, &mut p, false, EditMsg::SelectTool(Tool::Select));
        assert_eq!(
            crops(&p),
            0,
            "opening and closing the crop tool left a full-frame crop in the stack"
        );
        assert_eq!(st.active, None);

        let _ = update(&mut st, &mut p, false, EditMsg::SelectTool(Tool::Crop));
        let _ = update(
            &mut st,
            &mut p,
            false,
            EditMsg::SetCropRect(0, 10.0, 10.0, 100.0, 80.0),
        );
        let _ = update(&mut st, &mut p, false, EditMsg::SelectTool(Tool::Draw));
        assert_eq!(crops(&p), 1, "a crop the user dragged was thrown away");
    }

    #[test]
    fn the_crop_tool_edits_the_crop_that_is_selected() {
        let mut p = program_with_resize();
        p.modifiers_mut().clear();
        let mut st = EditState::default();
        let _ = update(&mut st, &mut p, false, EditMsg::Add(ModifierType::Crop));
        let _ = update(&mut st, &mut p, false, EditMsg::Add(ModifierType::Crop));
        let _ = update(&mut st, &mut p, false, EditMsg::SelectTool(Tool::Crop));
        assert_eq!(p.crop_edit_target(), Some(1));

        let _ = update(&mut st, &mut p, false, EditMsg::SetActive(0));
        assert_eq!(
            p.crop_edit_target(),
            Some(0),
            "the view must widen the crop the panel has selected, or the overlay \
             measures that crop against a picture it is not drawn on"
        );
    }

    #[test]
    fn a_crop_added_after_a_resize_starts_at_the_resized_size() {
        let mut p = program_with_resize();
        let mut st = EditState::default();
        let _ = update(
            &mut st,
            &mut p,
            false,
            EditMsg::Update(0, ModifierParam::ResizeWidth(50.0)),
        );
        let _ = update(&mut st, &mut p, false, EditMsg::Add(ModifierType::Crop));

        let crop = p.modifiers[1].kind.as_crop().expect("crop was added");
        assert_eq!(
            (crop.width, crop.height),
            (SRC_W as f32 * 0.5, SRC_H as f32 * 0.5),
            "a fresh crop spans the image it receives, not the source"
        );
    }

    #[test]
    fn an_edit_resolves_against_the_stage_input_not_the_source() {
        use crate::modifiers::plan::{ImageSpec, chain_output_spec, plan_modifiers};

        let mut p = program_with_resize();
        p.modifiers_mut()
            .push(Modifier::new(ModifierKind::Resize(Resize {
                mode: ResizeMode::Pixels,
                width: 800.0,
                height: 600.0,
                filter: ResizeFilter::Lanczos,
                lock_aspect: false,
            })));
        let _ = update(
            &mut EditState::default(),
            &mut p,
            false,
            EditMsg::Update(0, ModifierParam::ResizeWidth(50.0)),
        );

        let _ = update(
            &mut EditState::default(),
            &mut p,
            false,
            EditMsg::Update(1, ModifierParam::ResizeWidth(800.0)),
        );

        let doc = chain_output_spec(ImageSpec::new(SRC_W, SRC_H), &plan_modifiers(&p.modifiers));
        assert_eq!(
            doc.w, 400,
            "the second resize receives a 400px-wide image, so its width must \
             clamp to 400. Clamping against the 800px source instead lets it \
             ask for an upscale the panel presents as a limit, and the \
             document comes out {}px wide.",
            doc.w
        );
    }

    #[test]
    fn a_resize_from_a_zoomed_in_view_refits() {
        let mut p = program_with_resize();
        p.set_scale(4.0, Vec2::ZERO);

        edit(&mut p, ModifierParam::ResizeWidth(60.0));

        assert!(p.fit_active(), "the view is not in fit mode after a resize");
        assert!(
            p.scale() != 4.0,
            "the view stayed at {} after the document changed size; the user \
             still has to zoom to see what they just did",
            p.scale()
        );
    }

    #[test]
    fn a_downscale_refits_the_view() {
        let mut p = program_with_resize();
        let before = p.scale();

        edit(&mut p, ModifierParam::ResizeHeight(50.0));

        assert!(p.fit_active());
        assert!(
            p.scale() > before,
            "a half-size document should fill the viewport at a larger scale, \
             but the scale stayed at {}",
            p.scale()
        );
    }

    fn fits_the_viewport(p: &ViewProgram, bounds: Vec2) -> bool {
        use crate::modifiers::plan::{ImageSpec, chain_output_spec, plan_modifiers};
        let doc = chain_output_spec(ImageSpec::new(SRC_W, SRC_H), &plan_modifiers(&p.modifiers));
        let on_screen = Vec2::new(doc.w as f32, doc.h as f32) * p.scale();
        let filled = (on_screen.x / bounds.x).max(on_screen.y / bounds.y);
        on_screen.x <= bounds.x * 1.01 && on_screen.y <= bounds.y * 1.01 && filled > 0.99
    }

    fn program_with_crop() -> ViewProgram {
        let mut p = ViewProgram::default();
        p.set_fit_enlarges(true);
        p.set_image(ImageData::new(
            vec![255u8; (SRC_W * SRC_H * 4) as usize],
            SRC_W,
            SRC_H,
        ));
        p.set_bounds(Rectangle {
            x: 0.0,
            y: 0.0,
            width: 1000.0,
            height: 800.0,
        });
        p.modifiers_mut().push(Modifier::new(ModifierKind::Crop(
            crate::modifiers::kinds::Crop {
                x: 0.0,
                y: 0.0,
                width: SRC_W as f32,
                height: SRC_H as f32,
            },
        )));
        p.fit();
        p
    }

    #[test]
    fn editing_a_crop_refits_the_view() {
        let mut p = program_with_crop();
        edit(&mut p, ModifierParam::CropWidth(200.0));
        edit(&mut p, ModifierParam::CropHeight(150.0));

        assert!(
            fits_the_viewport(&p, Vec2::new(1000.0, 800.0)),
            "a 200x150 crop is not fitted to the viewport; scale is {} so the \
             document draws at {}x{} inside 1000x800",
            p.scale(),
            200.0 * p.scale(),
            150.0 * p.scale()
        );
    }

    #[test]
    fn dragging_the_crop_overlay_refits_the_view() {
        let mut p = program_with_crop();
        let _ = update(
            &mut EditState::default(),
            &mut p,
            false,
            EditMsg::SetCropRect(0, 0.0, 0.0, 200.0, 150.0),
        );

        assert!(
            fits_the_viewport(&p, Vec2::new(1000.0, 800.0)),
            "dragging the crop overlay left the view at scale {}",
            p.scale()
        );
    }

    #[test]
    fn dragging_a_crop_handle_keeps_the_zoom_the_user_set() {
        let mut state = EditState::default();
        let mut p = program_with_crop();
        let _ = update(&mut state, &mut p, false, EditMsg::SelectTool(Tool::Crop));
        p.set_scale(4.0, Vec2::new(500.0, 400.0));
        let zoomed = p.scale();

        for rect in [(0.0, 0.0, 200.0, 150.0), (10.0, 20.0, 300.0, 100.0)] {
            let _ = update(
                &mut state,
                &mut p,
                false,
                EditMsg::SetCropRect(0, rect.0, rect.1, rect.2, rect.3),
            );
            assert_eq!(
                p.scale(),
                zoomed,
                "dragging a crop handle to {rect:?} moved the view, so the \
                 corner the user zoomed in on is no longer under the cursor"
            );
        }
    }

    #[test]
    fn disabling_a_resize_refits_the_view() {
        let mut p = program_with_resize();
        edit(&mut p, ModifierParam::ResizeWidth(25.0));

        let _ = update(
            &mut EditState::default(),
            &mut p,
            false,
            EditMsg::ToggleEnabled(0),
        );

        assert!(
            fits_the_viewport(&p, Vec2::new(1000.0, 800.0)),
            "disabling the resize restored the 800x600 document but the view \
             stayed at scale {}, which was fitted to the 200x150 one",
            p.scale()
        );
    }

    #[test]
    fn removing_a_resize_refits_the_view() {
        let mut p = program_with_resize();
        edit(&mut p, ModifierParam::ResizeWidth(25.0));

        let _ = update(&mut EditState::default(), &mut p, false, EditMsg::Remove(0));

        assert!(
            fits_the_viewport(&p, Vec2::new(1000.0, 800.0)),
            "removing the resize restored the 800x600 document but the view \
             stayed at scale {}",
            p.scale()
        );
    }

    #[test]
    fn changing_the_filter_leaves_the_view_alone() {
        let mut p = program_with_resize();
        p.set_scale(4.0, Vec2::ZERO);

        edit(&mut p, ModifierParam::ResizeFilter(ResizeFilter::Nearest));

        assert_eq!(
            p.scale(),
            4.0,
            "changing the filter refit the view, which would fight a user who \
             zoomed in to compare filters"
        );
    }

    #[test]
    fn opening_the_crop_tool_refits_even_though_the_document_is_unchanged() {
        // The tool shows the uncropped extent, so the displayed size changes
        // while document_size() does not. The refit in SelectTool carries this
        // case; the document-size comparison in update cannot see it.
        let mut p = program_with_crop();
        let mut state = EditState::default();
        let _ = update(
            &mut state,
            &mut p,
            false,
            EditMsg::Update(0, ModifierParam::CropWidth(200.0)),
        );
        let cropped_scale = p.scale();

        let _ = update(&mut state, &mut p, false, EditMsg::SelectTool(Tool::Crop));

        assert_ne!(
            p.scale(),
            cropped_scale,
            "opening the crop tool switched the view to the uncropped extent \
             but left the scale fitted to the cropped one"
        );
    }

    #[test]
    fn a_size_preserving_edit_leaves_the_view_alone() {
        // Mode conversion restates the same document in other units and
        // lock_aspect only sets a flag, so neither may disturb a manual zoom.
        for (label, param) in [
            ("mode", ModifierParam::ResizeMode(ResizeMode::Pixels)),
            ("lock-aspect", ModifierParam::ResizeLockAspect(false)),
        ] {
            let mut p = program_with_resize();
            p.set_scale(4.0, Vec2::ZERO);

            edit(&mut p, param);

            assert_eq!(
                p.scale(),
                4.0,
                "{label}: the document kept its size but the view refit anyway, \
                 which would fight a user who zoomed in"
            );
        }
    }
}

#[cfg(test)]
mod tool_target_tests {
    use super::*;

    fn stack(kinds: Vec<ModifierKind>) -> ViewProgram {
        let mut program = ViewProgram::default();
        for kind in kinds {
            program.modifiers_mut().push(Modifier::new(kind));
        }
        program
    }

    fn select(program: &mut ViewProgram, active: Option<usize>, tool: Tool) -> Option<usize> {
        let mut state = EditState {
            active,
            ..EditState::default()
        };
        let _ = update(&mut state, program, false, EditMsg::SelectTool(tool));
        state.active
    }

    #[test]
    fn the_draw_tool_keeps_the_drawing_the_user_chose() {
        let mut program = stack(vec![
            ModifierKind::Drawing(Drawing::default()),
            ModifierKind::Text(Text::default()),
            ModifierKind::Drawing(Drawing::default()),
        ]);
        assert_eq!(select(&mut program, Some(0), Tool::Draw), Some(0));
        assert_eq!(select(&mut program, Some(1), Tool::Draw), Some(2));
    }

    #[test]
    fn the_text_tool_keeps_the_text_the_user_chose() {
        let mut program = stack(vec![
            ModifierKind::Text(Text::default()),
            ModifierKind::Drawing(Drawing::default()),
            ModifierKind::Text(Text::default()),
        ]);
        assert_eq!(select(&mut program, Some(0), Tool::Text), Some(0));
    }

    #[test]
    fn the_text_tool_never_types_into_a_disabled_layer() {
        let mut program = stack(vec![ModifierKind::Text(Text::default())]);
        program.modifiers_mut()[0].enabled = false;
        assert_eq!(select(&mut program, None, Tool::Text), Some(1));
        assert_eq!(program.modifiers.len(), 2);
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::wgpu::media::image_data::ImageData;
    use iced::Rectangle;

    fn program() -> ViewProgram {
        let mut p = ViewProgram::default();
        p.set_fit_enlarges(true);
        p.set_image(ImageData::new(vec![255u8; 400 * 300 * 4], 400, 300));
        p.set_bounds(Rectangle {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        });
        p.fit();
        p
    }

    fn run(st: &mut EditState, p: &mut ViewProgram, msgs: impl IntoIterator<Item = EditMsg>) {
        for msg in msgs {
            let _ = update(st, p, false, msg);
        }
    }

    fn exposure(p: &ViewProgram) -> Option<f32> {
        p.modifiers.first().and_then(|m| match &m.kind {
            ModifierKind::Exposure(e) => Some(e.exposure),
            _ => None,
        })
    }

    #[test]
    fn a_slider_drag_undoes_in_one_step_and_redo_puts_it_back() {
        let (mut st, mut p) = (EditState::default(), program());
        run(&mut st, &mut p, [EditMsg::Add(ModifierType::Exposure)]);
        run(
            &mut st,
            &mut p,
            [0.1, 0.2, 0.3, 0.4].map(|v| EditMsg::Update(0, ModifierParam::Exposure(v))),
        );
        assert_eq!(exposure(&p), Some(0.4));

        run(&mut st, &mut p, [EditMsg::Undo]);
        assert_eq!(
            exposure(&p),
            Some(0.0),
            "one undo should take back the whole drag"
        );
        run(&mut st, &mut p, [EditMsg::Undo]);
        assert!(p.modifiers.is_empty(), "the second undo takes back the add");
        run(&mut st, &mut p, [EditMsg::Undo]);
        assert!(p.modifiers.is_empty());

        run(&mut st, &mut p, [EditMsg::Redo, EditMsg::Redo]);
        assert_eq!(exposure(&p), Some(0.4));

        run(&mut st, &mut p, [EditMsg::Undo, EditMsg::ToggleEnabled(0)]);
        run(&mut st, &mut p, [EditMsg::Redo]);
        assert_eq!(exposure(&p), Some(0.0), "a new edit drops what was undone");
        assert!(!p.modifiers[0].enabled);
    }

    #[test]
    fn alt_click_picks_the_shown_color_into_the_brush_and_the_text() {
        use crate::modifiers::kinds::Exposure;
        let mut p = ViewProgram::default();
        p.set_fit_enlarges(true);
        let px: Vec<u8> = [40u8, 160, 90, 255].repeat(400 * 300);
        p.set_image(ImageData::new(px, 400, 300));
        p.set_bounds(Rectangle {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        });
        p.fit();
        for kind in [
            ModifierKind::Drawing(Drawing::default()),
            ModifierKind::Text(Text::default()),
        ] {
            p.modifiers_mut().push(Modifier::new(kind));
        }
        let text_color = |p: &ViewProgram| match &p.modifiers[1].kind {
            ModifierKind::Text(t) => [t.r, t.g, t.b],
            _ => unreachable!(),
        };
        let mut st = EditState::default();
        let untouched = stack_hash(&p.modifiers);
        run(&mut st, &mut p, [EditMsg::PickColor(0, 400.0, 300.0)]);
        let want = [40.0, 160.0, 90.0].map(|c: f32| c / 255.0);
        assert_eq!(
            st.pen.color, want,
            "the pen did not take the color under the cursor"
        );
        assert_eq!(
            stack_hash(&p.modifiers),
            untouched,
            "picking a pen color edited the layer"
        );
        let before = text_color(&p);
        run(&mut st, &mut p, [EditMsg::PickColor(1, 400.0, 300.0)]);
        assert_eq!(text_color(&p), want);
        run(&mut st, &mut p, [EditMsg::Undo]);
        assert_eq!(
            text_color(&p),
            before,
            "a text pick should undo like any edit"
        );

        run(&mut st, &mut p, [EditMsg::PickColor(0, -5.0, -5.0)]);
        assert_eq!(st.pen.color, want, "a pick off the image changed the color");

        p.modifiers_mut().insert(
            0,
            Modifier::new(ModifierKind::Exposure(Exposure { exposure: -2.0 })),
        );
        run(&mut st, &mut p, [EditMsg::PickColor(1, 400.0, 300.0)]);
        let picked = st.pen.color;
        assert!(
            picked[1] < want[1] * 0.5,
            "the pick read the file, not the edited picture on screen: {picked:?}"
        );
    }

    #[test]
    fn each_stroke_undoes_on_its_own() {
        let (mut st, mut p) = (EditState::default(), program());
        run(&mut st, &mut p, [EditMsg::SelectTool(Tool::Draw)]);
        let strokes = |p: &ViewProgram| match &p.modifiers[0].kind {
            ModifierKind::Drawing(d) => d.strokes.len(),
            _ => panic!("no drawing"),
        };
        for start in [[0.1, 0.1], [0.5, 0.5]] {
            run(
                &mut st,
                &mut p,
                [
                    EditMsg::Update(0, ModifierParam::DrawingStrokeStart(start, Pen::default())),
                    EditMsg::Update(0, ModifierParam::DrawingStrokeExtend([0.2, 0.2])),
                    EditMsg::Update(0, ModifierParam::DrawingStrokeExtend([0.3, 0.3])),
                ],
            );
        }
        assert_eq!(strokes(&p), 2);
        run(&mut st, &mut p, [EditMsg::Undo]);
        assert_eq!(
            strokes(&p),
            1,
            "undo took back more or less than the last stroke"
        );
        run(&mut st, &mut p, [EditMsg::Undo]);
        assert_eq!(strokes(&p), 0);
        run(&mut st, &mut p, [EditMsg::Undo]);
        assert_eq!(
            p.modifiers.len(),
            1,
            "opening the tool is not an edit, so undo should not remove its layer"
        );

        run(
            &mut st,
            &mut p,
            [[0.1, 0.1], [0.9, 0.9]].map(|at| {
                EditMsg::Update(0, ModifierParam::DrawingStrokeStart(at, Pen::default()))
            }),
        );
        run(&mut st, &mut p, [EditMsg::Undo]);
        assert_eq!(strokes(&p), 1, "two quick dots merged into one undo step");
    }

    #[test]
    fn undoing_a_crop_refits_and_undoing_a_layer_leaves_its_tool() {
        let (mut st, mut p) = (EditState::default(), program());
        run(
            &mut st,
            &mut p,
            [
                EditMsg::Add(ModifierType::Crop),
                EditMsg::SetCropRect(0, 0.0, 0.0, 100.0, 100.0),
                EditMsg::SelectTool(Tool::Select),
            ],
        );
        assert_eq!(p.effective_display_size(), glam::Vec2::new(100.0, 100.0));
        let cropped = p.scale();
        run(&mut st, &mut p, [EditMsg::Undo]);
        assert_eq!(p.effective_display_size(), glam::Vec2::new(400.0, 300.0));
        assert!(
            p.scale() < cropped,
            "the view kept the cropped fit after the crop was undone"
        );

        run(&mut st, &mut p, [EditMsg::Undo]);
        assert!(p.modifiers.is_empty());
        run(
            &mut st,
            &mut p,
            [EditMsg::Redo, EditMsg::SelectTool(Tool::Text)],
        );
        let len = p.modifiers.len();
        run(
            &mut st,
            &mut p,
            [EditMsg::Update(
                len - 1,
                ModifierParam::TextContent("hi".into()),
            )],
        );
        run(&mut st, &mut p, [EditMsg::Undo, EditMsg::Undo]);
        assert!(
            p.modifiers
                .iter()
                .all(|m| !matches!(m.kind, ModifierKind::Text(_))),
            "{:?}",
            p.modifiers
        );
        assert_eq!(
            st.selected_tool,
            Tool::Select,
            "the text tool stayed open with no text"
        );
        assert!(st.active.is_none_or(|a| a < p.modifiers.len()));
    }
}
