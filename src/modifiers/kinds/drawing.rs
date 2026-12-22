//! Drawing: the brush strokes of one drawing layer.
//!
//! A stroke is a list of points in normalized image coordinates, not a set of
//! pixels, so the same drawing rasters at whatever size the chain runs at.
//!
//! Each stroke records whether it erased, so switching back to the brush
//! leaves the erased gaps where they were and undoing an eraser stroke brings
//! the paint back.
//!
//! A shape is a stroke too, with two points: where the drag started and where
//! it is now. Dragging moves the second point instead of adding more, and Shift
//! squares a rectangle or ellipse, or snaps a line to 45 degrees, in pixels of
//! the layer rather than in uv, so a square stays square on a wide image.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use iced::widget::{button, column, row, text};
use iced::{Element, Length};

use crate::app::{EditMsg, Message};
use crate::modifiers::{InputRequest, ModifierImpl, ModifierParam, ViewCtx};
use crate::widgets::color_swatch::ColorSwatch;
use crate::widgets::value_slider::Fmt;

use super::{finish, hash_f32, picker_row, value_row};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum Shape {
    #[default]
    Free,
    Rect,
    Ellipse,
    Line,
    Arrow,
}

const SHAPES: [(Shape, &str); 4] = [
    (Shape::Rect, "Rect"),
    (Shape::Ellipse, "Ellipse"),
    (Shape::Line, "Line"),
    (Shape::Arrow, "Arrow"),
];

const FILLS: [(bool, &str); 2] = [(false, "Outline"), (true, "Filled")];

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Stroke {
    pub points: Vec<[f32; 2]>,
    pub size: f32,
    pub hardness: f32,
    pub opacity: f32,
    pub color: [f32; 3],
    pub erase: bool,
    #[serde(default)]
    pub shape: Shape,
    #[serde(default)]
    pub fill: bool,
}

fn constrain(shape: Shape, start: [f32; 2], end: [f32; 2], (w, h): (u32, u32)) -> [f32; 2] {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let (mut dx, mut dy) = ((end[0] - start[0]) * w, (end[1] - start[1]) * h);
    match shape {
        Shape::Rect | Shape::Ellipse => {
            let m = dx.abs().max(dy.abs());
            (dx, dy) = (m * dx.signum(), m * dy.signum());
        }
        Shape::Line | Shape::Arrow => {
            let step = std::f32::consts::FRAC_PI_4;
            let a = (dy.atan2(dx) / step).round() * step;
            let len = dx.hypot(dy);
            (dx, dy) = (len * a.cos(), len * a.sin());
        }
        Shape::Free => {}
    }
    [start[0] + dx / w, start[1] + dy / h]
}

impl Stroke {
    pub fn brush_sig(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        hash_f32(self.size, &mut hasher);
        hash_f32(self.hardness, &mut hasher);
        hash_f32(self.opacity, &mut hasher);
        for c in self.color {
            hash_f32(c, &mut hasher);
        }
        self.erase.hash(&mut hasher);
        self.shape.hash(&mut hasher);
        self.fill.hash(&mut hasher);
        hasher.finish()
    }

    pub fn points_sig(&self, n: usize) -> u64 {
        let mut hasher = DefaultHasher::new();
        for p in &self.points[..n.min(self.points.len())] {
            hash_f32(p[0], &mut hasher);
            hash_f32(p[1], &mut hasher);
        }
        hasher.finish()
    }

    fn hash_into(&self, hasher: &mut DefaultHasher) {
        (self.points.len() as u64).hash(hasher);
        self.points_sig(self.points.len()).hash(hasher);
        self.brush_sig().hash(hasher);
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Drawing {
    pub opacity: f32,
    pub size: f32,
    pub hardness: f32,
    pub color: [f32; 3],
    pub shape: Shape,
    pub fill: bool,
    pub strokes: Vec<Stroke>,
}

impl Default for Drawing {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            size: 20.0,
            hardness: 0.8,
            color: [1.0, 0.15, 0.15],
            shape: Shape::Rect,
            fill: false,
            strokes: Vec::new(),
        }
    }
}

impl Drawing {
    fn start_stroke(&mut self, points: Vec<[f32; 2]>, erase: bool, shape: Shape) {
        self.strokes.push(Stroke {
            points,
            size: self.size,
            hardness: self.hardness,
            opacity: self.opacity,
            color: self.color,
            erase,
            shape,
            fill: self.fill && matches!(shape, Shape::Rect | Shape::Ellipse),
        });
    }

    pub fn strokes_sig(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        (self.strokes.len() as u64).hash(&mut hasher);
        for s in &self.strokes {
            s.hash_into(&mut hasher);
        }
        hasher.finish()
    }
}

impl ModifierImpl for Drawing {
    fn name(&self) -> &'static str {
        "Drawing"
    }

    fn has_effect(&self) -> bool {
        self.strokes
            .iter()
            .any(|s| !s.points.is_empty() && s.opacity > 0.0)
    }

    fn input_request(&self) -> InputRequest {
        InputRequest::Neighborhood {
            radius_px: 0.0,
            separable: false,
        }
    }

    fn apply_param(&mut self, param: ModifierParam, img_size: Option<(u32, u32)>) {
        match param {
            ModifierParam::DrawingOpacity(v) => self.opacity = v,
            ModifierParam::DrawingSize(v) => self.size = v,
            ModifierParam::DrawingHardness(v) => self.hardness = v,
            ModifierParam::DrawingColor(rgb) => self.color = rgb,
            ModifierParam::DrawingShape(s) => self.shape = s,
            ModifierParam::DrawingFill(on) => self.fill = on,
            ModifierParam::DrawingStrokeStart(p) => self.start_stroke(vec![p], false, Shape::Free),
            ModifierParam::DrawingEraseStart(p) => self.start_stroke(vec![p], true, Shape::Free),
            ModifierParam::DrawingShapeStart(p) => self.start_stroke(vec![p, p], false, self.shape),
            ModifierParam::DrawingShapeEnd(p, square) => {
                if let Some(s) = self.strokes.last_mut()
                    && s.shape != Shape::Free
                    && let [start, end] = s.points[..]
                {
                    let p = match img_size {
                        Some(size) if square => constrain(s.shape, start, p, size),
                        _ => p,
                    };
                    if p != end {
                        s.points[1] = p;
                    }
                }
            }
            ModifierParam::DrawingStrokeExtend(p) => {
                if let Some(s) = self.strokes.last_mut() {
                    s.points.push(p);
                }
            }
            ModifierParam::DrawingUndoStroke => {
                self.strokes.pop();
            }
            ModifierParam::DrawingClear => self.strokes.clear(),
            _ => {}
        }
    }

    fn hash(&self, hasher: &mut DefaultHasher) {
        19u8.hash(hasher);
        hash_f32(self.opacity, hasher);
        hash_f32(self.size, hasher);
        hash_f32(self.hardness, hasher);
        for c in self.color {
            hash_f32(c, hasher);
        }
        self.shape.hash(hasher);
        self.fill.hash(hasher);
        self.strokes_sig().hash(hasher);
    }

    fn view(&self, index: usize, _ctx: ViewCtx) -> Element<'_, Message> {
        let small_button = |label: &'static str, msg: Message, enabled: bool| {
            let b = button(text(label).size(10))
                .padding([2, 8])
                .style(crate::styles::modifier_add_button_style);
            if enabled { b.on_press(msg) } else { b }
        };
        let has_strokes = !self.strokes.is_empty();

        finish(column![
            value_row(
                "Opacity",
                self.opacity,
                Some(Self::default().opacity),
                0.0..=1.0,
                0.01,
                Fmt::num(2),
                move |v| EditMsg::Update(index, ModifierParam::DrawingOpacity(v)).into(),
            ),
            value_row(
                "Size",
                self.size,
                Some(Self::default().size),
                1.0..=65536.0,
                0.5,
                Fmt::num(0).suffix("px"),
                move |v| EditMsg::Update(index, ModifierParam::DrawingSize(v)).into()
            ),
            value_row(
                "Hardness",
                self.hardness,
                Some(Self::default().hardness),
                0.0..=1.0,
                0.01,
                Fmt::num(2),
                move |v| EditMsg::Update(index, ModifierParam::DrawingHardness(v)).into(),
            ),
            row![
                text("Color").size(10).width(Length::Fixed(58.0)),
                iced::widget::container(ColorSwatch::new(
                    self.color[0],
                    self.color[1],
                    self.color[2],
                    move |rgb| EditMsg::Update(index, ModifierParam::DrawingColor(rgb)).into()
                ))
                .center_x(Length::Fill),
            ]
            .width(Length::Fill)
            .align_y(iced::alignment::Vertical::Center)
            .spacing(4),
            picker_row("Shape", &SHAPES, self.shape, move |s| {
                EditMsg::Update(index, ModifierParam::DrawingShape(s)).into()
            }),
            picker_row("Fill", &FILLS, self.fill, move |on| {
                EditMsg::Update(index, ModifierParam::DrawingFill(on)).into()
            }),
            row![
                small_button(
                    "Undo Stroke",
                    EditMsg::Update(index, ModifierParam::DrawingUndoStroke).into(),
                    has_strokes,
                ),
                small_button(
                    "Clear",
                    EditMsg::Update(index, ModifierParam::DrawingClear).into(),
                    has_strokes,
                ),
            ]
            .spacing(4),
        ])
    }
}

#[cfg(test)]
mod shape_tests {
    use super::*;

    fn drag(d: &mut Drawing, from: [f32; 2], to: [f32; 2], square: bool, size: (u32, u32)) {
        d.apply_param(ModifierParam::DrawingShapeStart(from), Some(size));
        d.apply_param(ModifierParam::DrawingShapeEnd(to, square), Some(size));
    }

    #[test]
    fn shift_squares_a_rect_in_pixels_not_uv() {
        let mut d = Drawing {
            fill: true,
            ..Drawing::default()
        };
        drag(&mut d, [0.1, 0.1], [0.3, 0.5], true, (400, 200));
        let s = &d.strokes[0];
        let (w, h) = (
            (s.points[1][0] - s.points[0][0]) * 400.0,
            (s.points[1][1] - s.points[0][1]) * 200.0,
        );
        assert!((w - h).abs() < 1e-3, "{w} x {h} px is not square");
        assert!(s.fill);
        assert_eq!(s.shape, Shape::Rect);

        drag(&mut d, [0.5, 0.5], [0.3, 0.6], false, (400, 200));
        assert_eq!(d.strokes[1].points[1], [0.3, 0.6], "no Shift still snapped");
    }

    #[test]
    fn shift_snaps_a_line_to_45_degrees() {
        let mut d = Drawing {
            shape: Shape::Line,
            fill: true,
            ..Drawing::default()
        };
        drag(&mut d, [0.5, 0.5], [0.9, 0.52], true, (100, 100));
        let p = d.strokes[0].points[1];
        assert!(
            (p[1] - 0.5).abs() < 1e-4,
            "a nearly flat line stayed tilted: {p:?}"
        );
        drag(&mut d, [0.5, 0.5], [0.7, 0.68], true, (100, 100));
        let p = d.strokes[1].points[1];
        assert!(
            ((p[0] - 0.5) - (p[1] - 0.5)).abs() < 1e-4,
            "{p:?} is not diagonal"
        );
        assert!(!d.strokes[0].fill, "a line took the fill setting");
    }

    #[test]
    fn a_shape_end_leaves_a_freehand_stroke_alone() {
        let mut d = Drawing::default();
        d.apply_param(ModifierParam::DrawingStrokeStart([0.1, 0.1]), None);
        d.apply_param(ModifierParam::DrawingShapeEnd([0.9, 0.9], false), None);
        assert_eq!(d.strokes[0].points, [[0.1, 0.1]]);
    }
}
