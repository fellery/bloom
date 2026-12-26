//! Rasterizing brush strokes into a cached layer composited over the image.
//!
//! The layer is capped at MAX_LAYER_SIDE (8192) on its longest edge and scaled
//! to fit, so a drawing on a very large image costs a bounded amount of memory
//! rather than one byte per source pixel.
//!
//! An eraser stroke is stamped like any other, but where it covers the layer
//! it scales the alpha already there down instead of painting over it, so it
//! removes earlier strokes and never the picture underneath. Its coverage still
//! goes through the stroke mask, so overlapping dabs erase no harder than one.
//!
//! Shapes are covered analytically rather than stamped with the brush, so
//! their edges are crisp at any size and hardness never applies to them. A
//! line or arrow is a band with round or flat ends, and an arrow adds a
//! triangle for its head. A rectangle or ellipse is either filled or drawn as
//! its outline: the shape minus the same shape inset by the width. That keeps
//! the outline inside the dragged box, so an outlined and a filled shape from
//! the same drag cover the same area. A rounded rectangle's inner edge has its
//! radius shrunk by the width, so the band stays even around the corner. The
//! corner radius is a percentage of half the shorter side, so 100 rounds the
//! short ends fully whatever the shape's size or the image's resolution.
//!
//! Shapes go into the same mask as strokes, so they composite, erase and undo
//! the same way. While a shape is dragged only its end point changes, and the
//! cache restores the base under its last box and redraws it there rather than
//! rebuilding the layer.
//!
//! Completed strokes are baked into a base buffer and never re-rasterized. Only
//! the stroke currently being drawn is redrawn each frame, and only within its
//! own dirty rect, so cost tracks what the user is doing rather than the
//! history behind it.

use crate::modifiers::cpu::{blend_over, f32_to_pixel, pixel_to_f32, smoothstep};
use crate::modifiers::kinds::{Cap, Drawing, Shape, Stroke};

pub const MAX_LAYER_SIDE: u32 = 8192;

/// The layer's size when its longest edge may be at most `max_side`.
pub fn layer_dims_within(full_w: u32, full_h: u32, max_side: u32) -> (u32, u32) {
    let side = full_w.max(full_h).max(1) as f32;
    let scale = (max_side.max(1) as f32 / side).min(1.0);
    (
        ((full_w as f32 * scale).round() as u32).max(1),
        ((full_h as f32 * scale).round() as u32).max(1),
    )
}

type Rect = [u32; 4];

fn union(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => Some([
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]),
        (r, None) | (None, r) => r,
    }
}

struct Brush {
    outer: f32,
    inner: f32,
    spacing: f32,
}

fn brush_for(stroke: &Stroke, scale: f32) -> Brush {
    let hardness = stroke.hardness.clamp(0.0, 1.0);
    let radius = (stroke.size * 0.5 * scale).max(0.5);
    let outer = radius + 0.5;
    let inner = if hardness >= 1.0 {
        outer
    } else {
        (radius * hardness).min(outer - 1.0).max(0.0)
    };
    let spacing = (outer * 0.25).max(0.35);
    Brush {
        outer,
        inner,
        spacing,
    }
}

fn rect_cov(l: f32, t: f32, r: f32, b: f32, px: f32, py: f32) -> f32 {
    let cx = (px + 0.5).min(r) - (px - 0.5).max(l);
    let cy = (py + 0.5).min(b) - (py - 0.5).max(t);
    cx.max(0.0) * cy.max(0.0)
}

fn round_rect_cov([l, t, r, b]: [f32; 4], radius: f32, px: f32, py: f32) -> f32 {
    let (hx, hy) = ((r - l) * 0.5, (b - t) * 0.5);
    let radius = radius.min(hx).min(hy);
    if radius <= 0.0 {
        return rect_cov(l, t, r, b, px, py);
    }
    let qx = (px - (l + hx)).abs() - (hx - radius);
    let qy = (py - (t + hy)).abs() - (hy - radius);
    let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
    (0.5 - d).clamp(0.0, 1.0)
}

fn ellipse_cov(c: [f32; 2], rx: f32, ry: f32, px: f32, py: f32) -> f32 {
    if rx < 0.25 || ry < 0.25 {
        return 0.0;
    }
    let (nx, ny) = ((px - c[0]) / rx, (py - c[1]) / ry);
    let k = nx.hypot(ny);
    let grad = (nx / rx).hypot(ny / ry);
    if grad <= 0.0 {
        return 1.0;
    }
    (0.5 - (k - 1.0) * k / grad).clamp(0.0, 1.0)
}

#[derive(Clone, Copy)]
struct Walk {
    last: Option<[f32; 2]>,
    since: f32,
}

#[derive(Clone, Copy, PartialEq)]
struct StrokeId {
    brush: u64,
    n_points: usize,
    points: u64,
}

impl StrokeId {
    fn of(s: &Stroke) -> Self {
        Self {
            brush: s.brush_sig(),
            n_points: s.points.len(),
            points: s.points_sig(s.points.len()),
        }
    }
}

struct ActiveStroke {
    id: StrokeId,
    color: [f32; 3],
    opacity: f32,
    erase: bool,
    walk: Walk,
    bbox: Option<Rect>,
}

pub struct DrawingLayerCache {
    pub w: u32,
    pub h: u32,
    full: (u32, u32),
    sx: f32,
    sy: f32,
    base: Vec<u8>,
    mask: Vec<u8>,
    layer: Vec<u8>,
    completed: Vec<StrokeId>,
    active: Option<ActiveStroke>,
}

impl DrawingLayerCache {
    pub fn new(full_w: u32, full_h: u32) -> Self {
        Self::within(full_w, full_h, MAX_LAYER_SIDE)
    }

    /// A layer no longer than `max_side` on either edge; the GPU passes its
    /// device's texture limit, which can be below MAX_LAYER_SIDE.
    pub fn within(full_w: u32, full_h: u32, max_side: u32) -> Self {
        let (w, h) = layer_dims_within(full_w, full_h, max_side.min(MAX_LAYER_SIDE));
        let n = w as usize * h as usize;
        Self {
            w,
            h,
            full: (full_w, full_h),
            sx: w as f32 / full_w.max(1) as f32,
            sy: h as f32 / full_h.max(1) as f32,
            base: vec![0; n * 4],
            mask: vec![0; n],
            layer: vec![0; n * 4],
            completed: Vec::new(),
            active: None,
        }
    }

    pub fn is_for(&self, full_w: u32, full_h: u32) -> bool {
        self.full == (full_w, full_h)
    }

    pub fn layer_data(&self) -> &[u8] {
        &self.layer
    }

    pub fn view(&self) -> LayerView<'_> {
        LayerView {
            data: &self.layer,
            w: self.w,
            h: self.h,
            sx: self.sx,
            sy: self.sy,
        }
    }

    pub fn sync(&mut self, d: &Drawing) -> Option<Rect> {
        let n = d.strokes.len();
        let nb = self.completed.len();
        let prefix_ok = n >= nb
            && self
                .completed
                .iter()
                .zip(&d.strokes)
                .all(|(id, s)| *id == StrokeId::of(s));
        if !prefix_ok {
            return self.rebuild(d);
        }

        let mut dirty: Option<Rect> = None;
        loop {
            let idx = self.completed.len();
            if idx >= n {
                if self.active.is_some() {
                    return self.rebuild(d);
                }
                return dirty;
            }
            let s = &d.strokes[idx];
            let last = idx == n - 1;
            match &self.active {
                Some(act) => {
                    let same_brush = act.id.brush == s.brush_sig();
                    if same_brush && s.shape != Shape::Free {
                        if act.id != StrokeId::of(s) {
                            dirty = union(dirty, self.redraw_active(s));
                        }
                    } else {
                        let extends = same_brush
                            && s.points.len() >= act.id.n_points
                            && s.points_sig(act.id.n_points) == act.id.points;
                        if !extends {
                            return self.rebuild(d);
                        }
                        if s.points.len() > act.id.n_points {
                            dirty = union(dirty, self.extend_active(s));
                        }
                    }
                    if last {
                        return dirty;
                    }
                    self.flatten();
                }
                None => {
                    dirty = union(dirty, self.start_active(s));
                    if last {
                        return dirty;
                    }
                    self.flatten();
                }
            }
        }
    }

    fn rebuild(&mut self, d: &Drawing) -> Option<Rect> {
        self.base.fill(0);
        self.mask.fill(0);
        self.layer.fill(0);
        self.completed.clear();
        self.active = None;
        let n = d.strokes.len();
        for (i, s) in d.strokes.iter().enumerate() {
            self.start_active(s);
            if i != n - 1 {
                self.flatten();
            }
        }
        Some([0, 0, self.w, self.h])
    }

    fn flatten(&mut self) {
        let Some(act) = self.active.take() else {
            return;
        };
        if let Some([x0, y0, x1, y1]) = act.bbox {
            for y in y0..y1 {
                let row = (y * self.w + x0) as usize;
                self.base[row * 4..(row + (x1 - x0) as usize) * 4]
                    .copy_from_slice(&self.layer[row * 4..(row + (x1 - x0) as usize) * 4]);
                self.mask[row..row + (x1 - x0) as usize].fill(0);
            }
        }
        self.completed.push(act.id);
    }

    fn start_active(&mut self, s: &Stroke) -> Option<Rect> {
        let mut act = ActiveStroke {
            id: StrokeId::of(s),
            color: s.color,
            opacity: s.opacity,
            erase: s.erase,
            walk: Walk {
                last: None,
                since: 0.0,
            },
            bbox: None,
        };
        let stamped = if s.shape == Shape::Free {
            self.stamp_points(&mut act, s, 0)
        } else {
            self.stamp_shape(s)
        };
        self.composite(&act, stamped);
        act.bbox = union(act.bbox, stamped);
        self.active = Some(act);
        stamped
    }

    fn redraw_active(&mut self, s: &Stroke) -> Option<Rect> {
        let mut act = self.active.take().unwrap();
        if let Some([x0, y0, x1, y1]) = act.bbox {
            for y in y0..y1 {
                let row = (y * self.w + x0) as usize;
                self.mask[row..row + (x1 - x0) as usize].fill(0);
            }
        }
        let stamped = self.stamp_shape(s);
        let area = union(act.bbox, stamped);
        self.composite(&act, area);
        act.bbox = stamped;
        act.id = StrokeId::of(s);
        self.active = Some(act);
        area
    }

    fn stamp_shape(&mut self, s: &Stroke) -> Option<Rect> {
        let (Some(a), Some(b)) = (s.points.first(), s.points.last()) else {
            return None;
        };
        let (w, h) = (self.w as f32, self.h as f32);
        let a = [a[0] * w, a[1] * h];
        let b = [b[0] * w, b[1] * h];
        let scale = self.sx.min(self.sy);
        let hw = (s.size * 0.5 * scale).max(0.5);
        let round = s.cap == Cap::Round;
        match s.shape {
            Shape::Free => None,
            Shape::Line => self.fill_segment(a, b, hw, round),
            Shape::Arrow => {
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                let len = dx.hypot(dy);
                if len <= 0.0 {
                    return self.fill_segment(a, b, hw, round);
                }
                let (ux, uy) = (dx / len, dy / len);
                let head = ((hw + 0.5) * 5.0).max(6.0).min(len * 0.6);
                let base = [b[0] - ux * head, b[1] - uy * head];
                let half = head * 0.5;
                let left = [base[0] - uy * half, base[1] + ux * half];
                let right = [base[0] + uy * half, base[1] - ux * half];
                let shaft_end = [b[0] - ux * head * 0.5, b[1] - uy * head * 0.5];
                union(
                    self.fill_segment(a, shaft_end, hw, round),
                    self.fill_triangle(b, left, right),
                )
            }
            Shape::Rect | Shape::Ellipse => {
                let width = (!s.fill).then(|| (s.size * scale).max(1.0));
                if s.shape == Shape::Rect {
                    self.fill_rect(a, b, width, s.radius.clamp(0.0, 100.0) / 100.0)
                } else {
                    self.fill_ellipse(a, b, width)
                }
            }
        }
    }

    fn fill_segment(&mut self, a: [f32; 2], b: [f32; 2], hw: f32, round: bool) -> Option<Rect> {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len = dx.hypot(dy);
        if len <= 0.0 && !round {
            return None;
        }
        let (ux, uy) = if len > 0.0 {
            (dx / len, dy / len)
        } else {
            (1.0, 0.0)
        };
        let pad = hw + 1.0;
        let rect = self.cover_box(
            a[0].min(b[0]) - pad,
            a[1].min(b[1]) - pad,
            a[0].max(b[0]) + pad,
            a[1].max(b[1]) + pad,
        );
        self.fill_with(rect, |px, py| {
            let (rx, ry) = (px - a[0], py - a[1]);
            let t = rx * ux + ry * uy;
            let n = (rx * uy - ry * ux).abs();
            if round {
                let tc = t.clamp(0.0, len);
                let d = (t - tc).hypot(n);
                hw - d + 0.5
            } else {
                let across = (hw - n + 0.5).clamp(0.0, 1.0);
                let along = (t.min(len - t) + 0.5).clamp(0.0, 1.0);
                across * along
            }
        })
    }

    fn cover_box(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Option<Rect> {
        let x0 = x0.floor().max(0.0) as u32;
        let y0 = y0.floor().max(0.0) as u32;
        let x1 = (x1.ceil().max(0.0) as u32).min(self.w);
        let y1 = (y1.ceil().max(0.0) as u32).min(self.h);
        (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
    }

    fn fill_with(&mut self, rect: Option<Rect>, cov: impl Fn(f32, f32) -> f32) -> Option<Rect> {
        let [x0, y0, x1, y1] = rect?;
        for y in y0..y1 {
            for x in x0..x1 {
                let c = cov(x as f32 + 0.5, y as f32 + 0.5).clamp(0.0, 1.0);
                let m = (c * 255.0 + 0.5) as u8;
                let i = (y * self.w + x) as usize;
                self.mask[i] = self.mask[i].max(m);
            }
        }
        rect
    }

    fn fill_rect(
        &mut self,
        a: [f32; 2],
        b: [f32; 2],
        width: Option<f32>,
        round: f32,
    ) -> Option<Rect> {
        let (l, r) = (a[0].min(b[0]), a[0].max(b[0]));
        let (t, bt) = (a[1].min(b[1]), a[1].max(b[1]));
        let radius = round * 0.5 * (r - l).min(bt - t);
        let rect = self.cover_box(l, t, r, bt);
        self.fill_with(rect, |px, py| {
            let outer = round_rect_cov([l, t, r, bt], radius, px, py);
            match width {
                Some(w) => {
                    outer - round_rect_cov([l + w, t + w, r - w, bt - w], radius - w, px, py)
                }
                None => outer,
            }
        })
    }

    fn fill_ellipse(&mut self, a: [f32; 2], b: [f32; 2], width: Option<f32>) -> Option<Rect> {
        let c = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
        let (rx, ry) = (((b[0] - a[0]) * 0.5).abs(), ((b[1] - a[1]) * 0.5).abs());
        let rect = self.cover_box(
            c[0] - rx - 1.0,
            c[1] - ry - 1.0,
            c[0] + rx + 1.0,
            c[1] + ry + 1.0,
        );
        self.fill_with(rect, |px, py| {
            let outer = ellipse_cov(c, rx, ry, px, py);
            match width {
                Some(w) => outer - ellipse_cov(c, rx - w, ry - w, px, py),
                None => outer,
            }
        })
    }

    fn fill_triangle(&mut self, p0: [f32; 2], p1: [f32; 2], p2: [f32; 2]) -> Option<Rect> {
        let xs = [p0[0], p1[0], p2[0]];
        let ys = [p0[1], p1[1], p2[1]];
        let min = |v: [f32; 3]| v[0].min(v[1]).min(v[2]);
        let max = |v: [f32; 3]| v[0].max(v[1]).max(v[2]);
        let rect = self.cover_box(min(xs) - 1.0, min(ys) - 1.0, max(xs) + 1.0, max(ys) + 1.0);
        let area = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p1[1] - p0[1]) * (p2[0] - p0[0]);
        if area == 0.0 {
            return None;
        }
        let sign = area.signum();
        let edges = [(p0, p1), (p1, p2), (p2, p0)];
        self.fill_with(rect, |px, py| {
            let inside = edges
                .iter()
                .map(|(a, b)| {
                    let (ex, ey) = (b[0] - a[0], b[1] - a[1]);
                    let len = ex.hypot(ey).max(1e-6);
                    sign * (ex * (py - a[1]) - ey * (px - a[0])) / len
                })
                .fold(f32::INFINITY, f32::min);
            inside + 0.5
        })
    }

    fn extend_active(&mut self, s: &Stroke) -> Option<Rect> {
        let mut act = self.active.take().unwrap();
        let from = act.id.n_points;
        let stamped = self.stamp_points(&mut act, s, from);
        self.composite(&act, stamped);
        act.bbox = union(act.bbox, stamped);
        act.id.n_points = s.points.len();
        act.id.points = s.points_sig(s.points.len());
        self.active = Some(act);
        stamped
    }

    fn stamp_points(&mut self, act: &mut ActiveStroke, s: &Stroke, from: usize) -> Option<Rect> {
        let brush = brush_for(s, self.sx.min(self.sy));
        let mut stamped: Option<Rect> = None;
        for p in &s.points[from..] {
            let p = [p[0] * self.w as f32, p[1] * self.h as f32];
            stamped = union(stamped, self.walk_to(&mut act.walk, p, &brush));
        }
        stamped
    }

    fn walk_to(&mut self, walk: &mut Walk, p: [f32; 2], brush: &Brush) -> Option<Rect> {
        let mut stamped = None;
        match walk.last {
            None => {
                stamped = self.stamp_dab(p, brush);
                walk.since = 0.0;
            }
            Some(a) => {
                let dx = p[0] - a[0];
                let dy = p[1] - a[1];
                let len = (dx * dx + dy * dy).sqrt();
                if len <= 0.0 {
                    return None;
                }
                let offset = brush.spacing - walk.since;
                if offset <= len {
                    let mut t = offset;
                    let mut last_t = 0.0;
                    while t <= len {
                        let q = [a[0] + dx * t / len, a[1] + dy * t / len];
                        stamped = union(stamped, self.stamp_dab(q, brush));
                        last_t = t;
                        t += brush.spacing;
                    }
                    walk.since = len - last_t;
                } else {
                    walk.since += len;
                }
            }
        }
        walk.last = Some(p);
        stamped
    }

    fn stamp_dab(&mut self, c: [f32; 2], brush: &Brush) -> Option<Rect> {
        let r = brush.outer;
        let x0 = (c[0] - r).floor().max(0.0) as u32;
        let y0 = (c[1] - r).floor().max(0.0) as u32;
        let x1 = (((c[0] + r).ceil()).max(0.0) as u32).min(self.w);
        let y1 = (((c[1] + r).ceil()).max(0.0) as u32).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        for y in y0..y1 {
            let py = y as f32 + 0.5 - c[1];
            for x in x0..x1 {
                let px = x as f32 + 0.5 - c[0];
                let d = (px * px + py * py).sqrt();
                if d >= r {
                    continue;
                }
                let cov = 1.0 - smoothstep(brush.inner, r, d);
                let m = (cov * 255.0 + 0.5) as u8;
                let i = (y * self.w + x) as usize;
                self.mask[i] = self.mask[i].max(m);
            }
        }
        Some([x0, y0, x1, y1])
    }

    fn composite(&mut self, act: &ActiveStroke, rect: Option<Rect>) {
        let Some([x0, y0, x1, y1]) = rect else {
            return;
        };
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * self.w + x) as usize;
                let o = i * 4;
                let a = self.mask[i] as f32 / 255.0 * act.opacity;
                if a <= 0.0 {
                    self.layer[o..o + 4].copy_from_slice(&self.base[o..o + 4]);
                } else if act.erase {
                    let mut px = pixel_to_f32(&self.base[o..o + 4]);
                    px[3] *= 1.0 - a;
                    self.layer[o..o + 4].copy_from_slice(&f32_to_pixel(px));
                } else {
                    let dst = pixel_to_f32(&self.base[o..o + 4]);
                    let src = [act.color[0], act.color[1], act.color[2], a];
                    self.layer[o..o + 4].copy_from_slice(&f32_to_pixel(blend_over(dst, src)));
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub struct LayerView<'a> {
    data: &'a [u8],
    w: u32,
    h: u32,
    sx: f32,
    sy: f32,
}

impl LayerView<'_> {
    pub fn sample(&self, fx: f32, fy: f32) -> Option<[f32; 4]> {
        let gx = (fx * self.sx - 0.5).clamp(0.0, self.w as f32 - 1.0);
        let gy = (fy * self.sy - 0.5).clamp(0.0, self.h as f32 - 1.0);
        let x0 = gx.floor() as usize;
        let y0 = gy.floor() as usize;
        let x1 = (x0 + 1).min(self.w as usize - 1);
        let y1 = (y0 + 1).min(self.h as usize - 1);
        let tx = gx - x0 as f32;
        let ty = gy - y0 as f32;

        let w = self.w as usize;
        let at = |x: usize, y: usize, k: usize| self.data[(y * w + x) * 4 + k] as f32 / 255.0;
        let mut c = [0.0f32; 4];
        if tx == 0.0 && ty == 0.0 {
            for (k, v) in c.iter_mut().enumerate() {
                *v = at(x0, y0, k);
            }
        } else {
            // Filter premultiplied, or empty texels' black bleeds into strokes.
            let taps = [
                (x0, y0, (1.0 - tx) * (1.0 - ty)),
                (x1, y0, tx * (1.0 - ty)),
                (x0, y1, (1.0 - tx) * ty),
                (x1, y1, tx * ty),
            ];
            for (x, y, wt) in taps {
                let a = at(x, y, 3) * wt;
                for (k, v) in c.iter_mut().enumerate().take(3) {
                    *v += at(x, y, k) * a;
                }
                c[3] += a;
            }
            let a = c[3];
            if a > 0.0 {
                for v in c.iter_mut().take(3) {
                    *v /= a;
                }
            }
        }
        if c[3] <= 0.0 { None } else { Some(c) }
    }
}

pub struct DrawingRaster {
    data: Vec<u8>,
    w: u32,
    h: u32,
    sx: f32,
    sy: f32,
}

impl DrawingRaster {
    pub fn build(d: &Drawing, full_w: u32, full_h: u32) -> Option<Self> {
        if !d
            .strokes
            .iter()
            .any(|s| !s.points.is_empty() && s.opacity > 0.0)
        {
            return None;
        }
        let mut cache = DrawingLayerCache::new(full_w, full_h);
        cache.sync(d);
        Some(Self {
            data: cache.layer,
            w: cache.w,
            h: cache.h,
            sx: cache.sx,
            sy: cache.sy,
        })
    }

    pub fn view(&self) -> LayerView<'_> {
        LayerView {
            data: &self.data,
            w: self.w,
            h: self.h,
            sx: self.sx,
            sy: self.sy,
        }
    }
}

pub fn build_layers(
    modifiers: &[crate::modifiers::Modifier],
    full_w: u32,
    full_h: u32,
) -> Vec<Option<DrawingRaster>> {
    use crate::modifiers::ModifierKind;

    let needs = modifiers
        .iter()
        .any(|m| m.has_visible_effect() && matches!(m.kind, ModifierKind::Drawing(_)));
    if !needs {
        return Vec::new();
    }

    let inputs = crate::modifiers::plan::stage_inputs(
        crate::modifiers::plan::ImageSpec::new(full_w, full_h),
        modifiers,
    );
    modifiers
        .iter()
        .zip(inputs)
        .map(|(m, stage)| {
            if m.has_visible_effect()
                && let ModifierKind::Drawing(d) = &m.kind
            {
                DrawingRaster::build(d, stage.w, stage.h)
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modifiers::kinds::Cap;

    fn stroke(points: Vec<[f32; 2]>, size: f32, opacity: f32, color: [f32; 3]) -> Stroke {
        Stroke {
            cap: Default::default(),
            radius: 0.0,
            shape: Default::default(),
            fill: false,
            erase: false,
            points,
            size,
            hardness: 0.7,
            opacity,
            color,
        }
    }

    #[test]
    fn sampling_between_a_stroke_and_empty_texels_keeps_the_stroke_color() {
        let data = [255u8, 255, 255, 255, 0, 0, 0, 0];
        let view = LayerView {
            data: &data,
            w: 2,
            h: 1,
            sx: 1.0,
            sy: 1.0,
        };
        let c = view.sample(1.0, 0.5).expect("half covered");
        assert!((c[3] - 0.5).abs() < 1e-6, "alpha {c:?}");
        assert!(c[0] > 0.999, "empty texels darkened the stroke: {c:?}");
    }

    #[test]
    fn single_dab_covers_center_not_corner() {
        let d = Drawing {
            strokes: vec![stroke(vec![[0.5, 0.5]], 20.0, 1.0, [1.0, 0.0, 0.0])],
        };
        let r = DrawingRaster::build(&d, 100, 100).expect("raster");
        let center = r.view().sample(50.0, 50.0).expect("coverage at center");
        assert!(center[3] > 0.9);
        assert!(center[0] > 0.9 && center[1] < 0.1);
        assert!(r.view().sample(2.0, 2.0).is_none());
    }

    #[test]
    fn tiny_brush_line_has_no_gaps() {
        for (img_w, img_h, size) in [(200u32, 100u32, 1.0f32), (200, 100, 2.0), (400, 200, 4.0)] {
            let d = Drawing {
                strokes: vec![stroke(
                    vec![[0.1, 0.5], [0.9, 0.5]],
                    size,
                    1.0,
                    [1.0, 1.0, 1.0],
                )],
            };
            let r = DrawingRaster::build(&d, img_w, img_h).expect("raster");
            let y = img_h as f32 * 0.5 + 0.5;
            let x0 = (img_w as f32 * 0.15) as u32;
            let x1 = (img_w as f32 * 0.85) as u32;
            for x in x0..x1 {
                let a = r
                    .view()
                    .sample(x as f32 + 0.5, y)
                    .map(|c| c[3])
                    .unwrap_or(0.0);
                assert!(
                    a > 0.25,
                    "gap at x={x} for size {size} on {img_w}x{img_h} (alpha {a})"
                );
            }
        }
    }

    #[test]
    fn tiny_brush_survives_layer_downscale() {
        let d = Drawing {
            strokes: vec![stroke(
                vec![[0.2, 0.5], [0.8, 0.5]],
                6.0,
                1.0,
                [1.0, 1.0, 1.0],
            )],
        };
        let (img_w, img_h) = (40000u32, 20000u32);
        let r = DrawingRaster::build(&d, img_w, img_h).expect("raster");
        let y = img_h as f32 * 0.5;
        let step = (img_w as f32 * 0.6 / 200.0) as u32;
        for i in 0..200u32 {
            let x = (img_w as f32 * 0.2) as u32 + i * step;
            let a = r
                .view()
                .sample(x as f32 + 0.5, y + 0.5)
                .map(|c| c[3])
                .unwrap_or(0.0);
            assert!(a > 0.1, "gap at x={x} on downscaled layer (alpha {a})");
        }
    }

    #[test]
    fn opacity_scales_alpha() {
        let mk = |op: f32| Drawing {
            strokes: vec![stroke(vec![[0.5, 0.5]], 20.0, op, [1.0, 1.0, 1.0])],
        };
        let full = DrawingRaster::build(&mk(1.0), 100, 100).unwrap();
        let half = DrawingRaster::build(&mk(0.5), 100, 100).unwrap();
        let fa = full.view().sample(50.0, 50.0).unwrap()[3];
        let ha = half.view().sample(50.0, 50.0).unwrap()[3];
        assert!(fa > 0.9);
        assert!((ha - fa * 0.5).abs() < 0.02);
    }

    #[test]
    fn incremental_sync_matches_fresh_build() {
        let pts_a: Vec<[f32; 2]> = (0..40)
            .map(|i| {
                let t = i as f32 / 39.0;
                [0.1 + 0.8 * t, 0.3 + 0.35 * (t * 9.0).sin() * 0.4]
            })
            .collect();
        let pts_b: Vec<[f32; 2]> = (0..25)
            .map(|i| {
                let t = i as f32 / 24.0;
                [0.8 - 0.6 * t, 0.8 - 0.5 * t]
            })
            .collect();

        let mut cache = DrawingLayerCache::new(300, 200);
        let mut d = Drawing::default();

        for (pts, color, erase) in [
            (&pts_a, [0.2, 0.9, 0.4], false),
            (&pts_b, [0.9, 0.3, 0.1], true),
            (&pts_a, [0.1, 0.1, 0.8], false),
        ] {
            d.strokes.push(Stroke {
                cap: Default::default(),
                radius: 0.0,
                shape: Default::default(),
                fill: false,
                erase,
                points: vec![pts[0]],
                size: 14.0,
                hardness: 0.5,
                opacity: 0.6,
                color,
            });
            cache.sync(&d);
            for p in &pts[1..] {
                d.strokes.last_mut().unwrap().points.push(*p);
                cache.sync(&d);
            }
        }

        let fresh = DrawingRaster::build(&d, 300, 200).expect("raster");
        assert_eq!(cache.layer_data(), &fresh.data[..]);
    }

    #[test]
    fn an_eraser_stroke_removes_paint_by_its_opacity() {
        let paint = stroke(vec![[0.1, 0.5], [0.9, 0.5]], 20.0, 1.0, [1.0, 0.0, 0.0]);
        let eraser = |opacity: f32| Stroke {
            erase: true,
            ..stroke(vec![[0.5, 0.2], [0.5, 0.8]], 20.0, opacity, [0.0, 1.0, 0.0])
        };
        let alpha = |strokes: Vec<Stroke>, x: f32| {
            let d = Drawing { strokes };
            let r = DrawingRaster::build(&d, 100, 100).unwrap();
            r.view().sample(x, 50.0).map_or(0.0, |c| c[3])
        };
        assert_eq!(alpha(vec![paint.clone(), eraser(1.0)], 50.0), 0.0);
        assert!(alpha(vec![paint.clone(), eraser(1.0)], 20.0) > 0.9);
        let half = alpha(vec![paint.clone(), eraser(0.5)], 50.0);
        assert!((half - 0.5).abs() < 0.02, "half an eraser left {half}");
        assert!(
            alpha(vec![eraser(1.0), paint], 50.0) > 0.9,
            "an eraser only removes what was painted before it"
        );
    }

    #[test]
    fn a_stroke_that_turns_into_an_eraser_is_redrawn() {
        let paint = stroke(vec![[0.1, 0.5], [0.9, 0.5]], 20.0, 1.0, [1.0, 0.0, 0.0]);
        let across = stroke(vec![[0.5, 0.2], [0.5, 0.8]], 20.0, 1.0, [1.0, 0.0, 0.0]);
        let mut d = Drawing {
            strokes: vec![paint, across.clone()],
        };
        let mut cache = DrawingLayerCache::new(100, 100);
        cache.sync(&d);
        d.strokes[1] = Stroke {
            erase: true,
            ..across
        };
        cache.sync(&d);
        let fresh = DrawingRaster::build(&d, 100, 100).unwrap();
        assert_eq!(cache.layer_data(), &fresh.data[..]);
    }

    #[test]
    fn undo_falls_back_to_rebuild() {
        let mut cache = DrawingLayerCache::new(200, 200);
        let s1 = stroke(vec![[0.3, 0.3], [0.5, 0.5]], 16.0, 1.0, [1.0, 0.0, 0.0]);
        let s2 = stroke(vec![[0.7, 0.7], [0.6, 0.2]], 16.0, 0.5, [0.0, 0.0, 1.0]);
        let mut d = Drawing {
            strokes: vec![s1.clone()],
        };
        cache.sync(&d);
        d.strokes.push(s2);
        cache.sync(&d);
        d.strokes.pop();
        cache.sync(&d);

        let fresh = DrawingRaster::build(&d, 200, 200).expect("raster");
        assert_eq!(cache.layer_data(), &fresh.data[..]);
    }

    fn shape(kind: Shape, fill: bool, a: [f32; 2], b: [f32; 2]) -> Stroke {
        Stroke {
            shape: kind,
            fill,
            hardness: 1.0,
            ..stroke(vec![a, b], 4.0, 1.0, [0.0, 0.0, 1.0])
        }
    }

    fn alpha_at(strokes: Vec<Stroke>, x: f32, y: f32) -> f32 {
        let d = Drawing { strokes };
        let r = DrawingRaster::build(&d, 100, 100).unwrap();
        r.view().sample(x, y).map_or(0.0, |c| c[3])
    }

    #[test]
    fn a_filled_rect_covers_its_inside_with_soft_edges() {
        let r = || vec![shape(Shape::Rect, true, [0.2, 0.3], [0.605, 0.7])];
        assert_eq!(alpha_at(r(), 40.5, 50.5), 1.0);
        assert_eq!(alpha_at(r(), 10.5, 50.5), 0.0);
        assert_eq!(alpha_at(r(), 40.5, 80.5), 0.0);
        let edge = alpha_at(r(), 60.5, 50.5);
        assert!((edge - 0.5).abs() < 0.02, "a half-covered pixel got {edge}");
    }

    #[test]
    fn an_outlined_rect_has_square_corners_inside_the_box_it_was_dragged_to() {
        let r = |fill| vec![shape(Shape::Rect, fill, [0.2, 0.2], [0.8, 0.8])];
        assert_eq!(alpha_at(r(false), 20.5, 20.5), 1.0, "the corner is rounded");
        assert_eq!(alpha_at(r(false), 79.5, 79.5), 1.0, "the corner is rounded");
        for fill in [false, true] {
            assert_eq!(
                alpha_at(r(fill), 19.5, 50.5),
                0.0,
                "fill {fill} spilled left"
            );
            assert_eq!(
                alpha_at(r(fill), 80.5, 50.5),
                0.0,
                "fill {fill} spilled right"
            );
        }
        assert_eq!(
            alpha_at(r(false), 23.5, 50.5),
            1.0,
            "the outline is not 4px wide"
        );
        assert_eq!(
            alpha_at(r(false), 24.5, 50.5),
            0.0,
            "the outline is not 4px wide"
        );
    }

    #[test]
    fn rounded_corners_cut_the_corner_and_keep_the_outline_even() {
        let r = |fill| {
            vec![Stroke {
                radius: 100.0 * 20.0 / 30.0,
                ..shape(Shape::Rect, fill, [0.2, 0.2], [0.8, 0.8])
            }]
        };
        for fill in [false, true] {
            assert_eq!(
                alpha_at(r(fill), 21.5, 21.5),
                0.0,
                "fill {fill} kept a square corner"
            );
            assert_eq!(
                alpha_at(r(fill), 20.5, 50.5),
                1.0,
                "fill {fill} lost its straight edge"
            );
        }
        assert_eq!(alpha_at(r(true), 30.5, 30.5), 1.0);
        let d = std::f32::consts::FRAC_1_SQRT_2;
        let on_arc = |inset: f32| 40.0 - (20.0 - inset) * d;
        let x = on_arc(2.0);
        assert!(
            alpha_at(r(false), x, x) > 0.9,
            "the band thins around the corner"
        );
        let x = on_arc(6.0);
        assert_eq!(
            alpha_at(r(false), x, x),
            0.0,
            "the band thickens around the corner"
        );
    }

    #[test]
    fn an_outlined_rect_and_ellipse_leave_their_middle_clear() {
        for kind in [Shape::Rect, Shape::Ellipse] {
            let s = || vec![shape(kind, false, [0.2, 0.2], [0.8, 0.8])];
            assert_eq!(alpha_at(s(), 50.5, 50.5), 0.0, "{kind:?} filled its middle");
            let left = alpha_at(s(), 20.5, 50.5);
            assert!(left > 0.9, "{kind:?} outline missing on the left: {left}");
        }
        let ring = || vec![shape(Shape::Ellipse, false, [0.2, 0.2], [0.8, 0.8])];
        assert_eq!(
            alpha_at(ring(), 22.5, 22.5),
            0.0,
            "an ellipse reached its corner"
        );
    }

    #[test]
    fn a_filled_ellipse_is_round() {
        let e = || vec![shape(Shape::Ellipse, true, [0.2, 0.2], [0.8, 0.8])];
        assert_eq!(alpha_at(e(), 50.5, 50.5), 1.0);
        assert_eq!(alpha_at(e(), 50.5, 21.5), 1.0);
        assert_eq!(
            alpha_at(e(), 23.5, 23.5),
            0.0,
            "the corner of its box got paint"
        );
        let edge = alpha_at(e(), 50.5, 20.0);
        assert!(edge > 0.2 && edge < 0.8, "no soft edge: {edge}");
    }

    #[test]
    fn an_arrow_has_a_head_wider_than_its_shaft() {
        let a = || vec![shape(Shape::Arrow, false, [0.1, 0.5], [0.9, 0.5])];
        assert!(alpha_at(a(), 30.5, 50.5) > 0.9, "no shaft");
        assert_eq!(alpha_at(a(), 30.5, 56.5), 0.0, "the shaft is too wide");
        assert!(alpha_at(a(), 80.5, 53.5) > 0.9, "no head beside the tip");
        assert!(
            alpha_at(a(), 86.5, 50.5) > 0.9,
            "the head stops short of the tip"
        );
        assert_eq!(
            alpha_at(a(), 92.5, 50.5),
            0.0,
            "the head overshoots the tip"
        );
    }

    #[test]
    fn flat_ends_stop_at_the_end_point_and_round_ones_go_past_it() {
        let line = |kind, cap| {
            vec![Stroke {
                cap,
                ..shape(kind, false, [0.2, 0.5], [0.8, 0.5])
            }]
        };
        for kind in [Shape::Line, Shape::Arrow] {
            assert!(
                alpha_at(line(kind, Cap::Round), 18.5, 50.5) > 0.9,
                "{kind:?}"
            );
            assert_eq!(alpha_at(line(kind, Cap::Flat), 19.5, 50.5), 0.0, "{kind:?}");
            assert_eq!(alpha_at(line(kind, Cap::Flat), 20.5, 50.5), 1.0, "{kind:?}");
        }
        assert_eq!(alpha_at(line(Shape::Line, Cap::Flat), 79.5, 50.5), 1.0);
        assert_eq!(alpha_at(line(Shape::Line, Cap::Flat), 81.5, 50.5), 0.0);
        assert_eq!(
            alpha_at(line(Shape::Line, Cap::Flat), 50.5, 51.5),
            1.0,
            "too thin"
        );
        assert_eq!(
            alpha_at(line(Shape::Line, Cap::Flat), 50.5, 52.5),
            0.0,
            "too thick"
        );
    }

    #[test]
    fn a_line_is_a_straight_stroke_between_its_ends() {
        let l = || vec![shape(Shape::Line, true, [0.1, 0.1], [0.9, 0.9])];
        assert!(alpha_at(l(), 50.5, 50.5) > 0.9);
        assert_eq!(
            alpha_at(l(), 30.5, 70.5),
            0.0,
            "a filled line filled something"
        );
    }

    #[test]
    fn dragging_a_shape_redraws_only_its_box_and_matches_a_fresh_build() {
        let under = stroke(vec![[0.1, 0.5], [0.9, 0.5]], 10.0, 1.0, [1.0, 0.0, 0.0]);
        let mut d = Drawing {
            strokes: vec![under, shape(Shape::Rect, true, [0.3, 0.3], [0.3, 0.3])],
        };
        let mut cache = DrawingLayerCache::new(200, 200);
        cache.sync(&d);
        for end in [[0.7, 0.7], [0.5, 0.45], [0.35, 0.6]] {
            d.strokes[1].points[1] = end;
            let dirty = cache.sync(&d).expect("the drag changed nothing");
            assert_ne!(dirty, [0, 0, 200, 200], "moving a shape rebuilt the layer");
            let fresh = DrawingRaster::build(&d, 200, 200).unwrap();
            assert_eq!(
                cache.layer_data(),
                &fresh.data[..],
                "after dragging to {end:?}"
            );
        }
    }
}
