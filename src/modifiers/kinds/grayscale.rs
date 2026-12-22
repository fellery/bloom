//! Grayscale: blends each channel toward the luminance by the amount.

use std::collections::hash_map::DefaultHasher;
use std::hash::Hash;

use iced::Element;
use iced::widget::column;

use crate::app::{EditMsg, Message};
use crate::modifiers::gpu::{ModEntry, TileInfo, make_entry};
use crate::modifiers::{ModifierImpl, ModifierParam, ViewCtx, ids};
use crate::widgets::value_slider::Fmt;

use super::{LUMA, finish, hash_f32, value_row};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Grayscale {
    pub amount: f32,
}

impl Default for Grayscale {
    fn default() -> Self {
        Self { amount: 1.0 }
    }
}

impl ModifierImpl for Grayscale {
    fn name(&self) -> &'static str {
        "Grayscale"
    }

    fn has_effect(&self) -> bool {
        self.amount != 0.0
    }

    fn apply_param(&mut self, param: ModifierParam, _img_size: Option<(u32, u32)>) {
        if let ModifierParam::GrayscaleAmount(v) = param {
            self.amount = v;
        }
    }

    fn pack(&self, _tile: &TileInfo) -> Option<ModEntry> {
        Some(make_entry(ids::GRAYSCALE, &[self.amount]))
    }

    fn apply_cpu(&self, _w: u32, _h: u32, _uv: [f32; 2], mut c: [f32; 4]) -> [f32; 4] {
        let luma = c[0] * LUMA[0] + c[1] * LUMA[1] + c[2] * LUMA[2];
        for ch in c.iter_mut().take(3) {
            *ch += self.amount * (luma - *ch);
        }
        c
    }

    fn hash(&self, hasher: &mut DefaultHasher) {
        21u8.hash(hasher);
        hash_f32(self.amount, hasher);
    }

    fn view(&self, index: usize, _ctx: ViewCtx) -> Element<'_, Message> {
        finish(column![value_row(
            "Amount",
            self.amount,
            Some(Self::default().amount),
            0.0..=1.0,
            0.01,
            Fmt::num(2),
            move |v| EditMsg::Update(index, ModifierParam::GrayscaleAmount(v)).into(),
        )])
    }
}
