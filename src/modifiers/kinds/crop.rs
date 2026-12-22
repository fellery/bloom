//! Crop: selects a rectangle of its input and outputs only that.
//!
//! The rect is stored in the pixels of the stage the crop sits at, so a crop
//! placed after a resize is measured in the resized image. That is what lets a
//! stack crop, apply an effect, and crop again: the second crop names a region
//! of what the first one produced, which a fraction of the final document
//! cannot express.
//!
//! rect_in resolves the stored rect against the stage's real input, so a crop
//! that outlives an upstream size change still names a region that exists.
//! output_spec is that rect's extent, which is how the planner learns the
//! document shrank.

use std::collections::hash_map::DefaultHasher;
use std::hash::Hash;

use iced::Element;
use iced::widget::{button, column, text};

use crate::app::{EditMsg, Message};
use crate::modifiers::plan::ImageSpec;
use crate::modifiers::{ModifierImpl, ModifierParam, StageTransform, ViewCtx};
use crate::widgets::value_slider::Fmt;

use super::{finish, hash_f32, picker_row, value_row};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CropRatio {
    #[default]
    Free,
    Original,
    Square,
    FourFive,
    SixteenNine,
}

impl CropRatio {
    pub fn aspect(self, img_w: f32, img_h: f32, swapped: bool) -> Option<f32> {
        let on_screen = match self {
            CropRatio::Free => return None,
            CropRatio::Original => return Some(img_w.max(1.0) / img_h.max(1.0)),
            CropRatio::Square => 1.0,
            CropRatio::FourFive => 4.0 / 5.0,
            CropRatio::SixteenNine => 16.0 / 9.0,
        };
        Some(if swapped { 1.0 / on_screen } else { on_screen })
    }
}

const RATIOS: [(CropRatio, &str); 5] = [
    (CropRatio::Free, "Free"),
    (CropRatio::Original, "Orig"),
    (CropRatio::Square, "1:1"),
    (CropRatio::FourFive, "4:5"),
    (CropRatio::SixteenNine, "16:9"),
];

pub fn fit_aspect(rect: [f32; 4], aspect: f32, img_w: f32, img_h: f32) -> [f32; 4] {
    let [x, y, w, h] = rect;
    let (mut nw, mut nh) = if w / h.max(1.0) > aspect {
        (h * aspect, h)
    } else {
        (w, w / aspect)
    };
    nw = nw.round().clamp(1.0, img_w);
    nh = nh.round().clamp(1.0, img_h);
    let nx = (x + (w - nw) * 0.5).round().clamp(0.0, img_w - nw);
    let ny = (y + (h - nh) * 0.5).round().clamp(0.0, img_h - nh);
    [nx, ny, nw, nh]
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Crop {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Default for Crop {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: f32::MAX,
            height: f32::MAX,
        }
    }
}

impl Crop {
    pub fn rect_in(&self, input: ImageSpec) -> (f32, f32, f32, f32) {
        let (iw, ih) = (input.w as f32, input.h as f32);
        let x = self.x.max(0.0).min((iw - 1.0).max(0.0));
        let y = self.y.max(0.0).min((ih - 1.0).max(0.0));
        let w = self.width.max(1.0).min(iw - x);
        let h = self.height.max(1.0).min(ih - y);
        (x, y, w, h)
    }
}

impl ModifierImpl for Crop {
    fn name(&self) -> &'static str {
        "Crop"
    }

    fn output_spec(&self, input: ImageSpec) -> ImageSpec {
        let (_, _, w, h) = self.rect_in(input);
        ImageSpec::new(w.round() as u32, h.round() as u32)
    }

    fn changes_geometry(&self) -> bool {
        true
    }

    fn stage_transform(&self, input: ImageSpec) -> StageTransform {
        let (x, y, _, _) = self.rect_in(input);
        StageTransform::Translate { x, y }
    }

    fn apply_param(&mut self, param: ModifierParam, img_size: Option<(u32, u32)>) {
        match param {
            ModifierParam::CropX(v) => {
                let right = self.x + self.width;
                self.x = v.round().clamp(0.0, right - 1.0);
                self.width = (right - self.x).max(1.0);
            }
            ModifierParam::CropY(v) => {
                let bottom = self.y + self.height;
                self.y = v.round().clamp(0.0, bottom - 1.0);
                self.height = (bottom - self.y).max(1.0);
            }
            ModifierParam::CropWidth(v) => {
                self.width = v.round().max(1.0);
                if let Some((iw, _)) = img_size {
                    self.width = self.width.min(iw as f32 - self.x);
                }
            }
            ModifierParam::CropHeight(v) => {
                self.height = v.round().max(1.0);
                if let Some((_, ih)) = img_size {
                    self.height = self.height.min(ih as f32 - self.y);
                }
            }
            _ => {}
        }
    }

    fn hash(&self, hasher: &mut DefaultHasher) {
        17u8.hash(hasher);
        hash_f32(self.x, hasher);
        hash_f32(self.y, hasher);
        hash_f32(self.width, hasher);
        hash_f32(self.height, hasher);
    }

    fn view(&self, index: usize, ctx: ViewCtx) -> Element<'_, Message> {
        let (cx, cy, cw, ch) = (self.x, self.y, self.width, self.height);
        let (iw, ih) = ctx
            .image_size
            .map(|(w, h)| (w as f32, h as f32))
            .unwrap_or((cx + cw, cy + ch));
        let swapped = ctx.rotation % 2 == 1;
        let (vis_w, vis_h) = if swapped { (ch, cw) } else { (cw, ch) };
        let (vis_w_max, vis_h_max) = if swapped { (ih, iw) } else { (iw, ih) };
        let w_msg = move |v| {
            EditMsg::Update(
                index,
                if swapped {
                    ModifierParam::CropHeight(v)
                } else {
                    ModifierParam::CropWidth(v)
                },
            )
            .into()
        };
        let h_msg = move |v| {
            EditMsg::Update(
                index,
                if swapped {
                    ModifierParam::CropWidth(v)
                } else {
                    ModifierParam::CropHeight(v)
                },
            )
            .into()
        };
        let full = (cx, cy, cw, ch) == (0.0, 0.0, iw, ih);
        let mut reset = button(text("Reset").size(10))
            .padding([2, 8])
            .style(crate::styles::modifier_add_button_style);
        if !full || ctx.crop_ratio != CropRatio::Free {
            reset = reset.on_press(EditMsg::ResetCrop(index).into());
        }
        finish(column![
            picker_row("Ratio", &RATIOS, ctx.crop_ratio, move |r| {
                EditMsg::SetCropRatio(index, r).into()
            }),
            value_row(
                "X",
                cx,
                None,
                0.0..=(iw - 1.0).max(0.0),
                1.0,
                Fmt::num(0),
                move |v| EditMsg::Update(index, ModifierParam::CropX(v)).into(),
            ),
            value_row(
                "Y",
                cy,
                None,
                0.0..=(ih - 1.0).max(0.0),
                1.0,
                Fmt::num(0),
                move |v| EditMsg::Update(index, ModifierParam::CropY(v)).into(),
            ),
            value_row(
                "Width",
                vis_w,
                None,
                1.0..=vis_w_max.max(1.0),
                1.0,
                Fmt::num(0),
                w_msg
            ),
            value_row(
                "Height",
                vis_h,
                None,
                1.0..=vis_h_max.max(1.0),
                1.0,
                Fmt::num(0),
                h_msg
            ),
            reset,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ratio_takes_the_largest_centered_rect_of_that_shape() {
        assert_eq!(
            fit_aspect([0.0, 0.0, 400.0, 300.0], 1.0, 400.0, 300.0),
            [50.0, 0.0, 300.0, 300.0]
        );
        assert_eq!(
            fit_aspect([0.0, 0.0, 400.0, 300.0], 16.0 / 9.0, 400.0, 300.0),
            [0.0, 38.0, 400.0, 225.0]
        );
    }

    #[test]
    fn a_ratio_is_the_shape_on_screen_so_a_quarter_turn_inverts_it() {
        assert_eq!(CropRatio::FourFive.aspect(400.0, 300.0, false), Some(0.8));
        assert_eq!(CropRatio::FourFive.aspect(400.0, 300.0, true), Some(1.25));
        assert_eq!(
            CropRatio::Original.aspect(400.0, 300.0, true),
            Some(400.0 / 300.0),
            "the original shape is the image's own, whichever way it is turned"
        );
        assert_eq!(CropRatio::Free.aspect(400.0, 300.0, false), None);
    }
}
