//! Temperature and tint: shifts red against blue, and green on its own.

use std::collections::hash_map::DefaultHasher;
use std::hash::Hash;

use iced::Element;
use iced::widget::column;

use crate::app::{EditMsg, Message};
use crate::modifiers::gpu::{ModEntry, TileInfo, make_entry};
use crate::modifiers::{ModifierImpl, ModifierParam, ViewCtx, ids};
use crate::widgets::value_slider::Fmt;

use super::{finish, hash_f32, value_row};

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Temperature {
    pub temperature: f32,
    pub tint: f32,
}

impl ModifierImpl for Temperature {
    fn name(&self) -> &'static str {
        "Temperature"
    }

    fn has_effect(&self) -> bool {
        self.temperature != 0.0 || self.tint != 0.0
    }

    fn apply_param(&mut self, param: ModifierParam, _img_size: Option<(u32, u32)>) {
        match param {
            ModifierParam::TemperatureTemp(v) => self.temperature = v,
            ModifierParam::TemperatureTint(v) => self.tint = v,
            _ => {}
        }
    }

    fn pack(&self, _tile: &TileInfo) -> Option<ModEntry> {
        Some(make_entry(ids::TEMPERATURE, &[self.temperature, self.tint]))
    }

    fn apply_cpu(&self, _w: u32, _h: u32, _uv: [f32; 2], mut c: [f32; 4]) -> [f32; 4] {
        c[0] += self.temperature;
        c[1] += self.tint;
        c[2] -= self.temperature;
        c
    }

    fn hash(&self, hasher: &mut DefaultHasher) {
        22u8.hash(hasher);
        hash_f32(self.temperature, hasher);
        hash_f32(self.tint, hasher);
    }

    fn view(&self, index: usize, _ctx: ViewCtx) -> Element<'_, Message> {
        finish(column![
            value_row(
                "Temp",
                self.temperature,
                Some(Self::default().temperature),
                -1.0..=1.0,
                0.01,
                Fmt::signed(2),
                move |v| EditMsg::Update(index, ModifierParam::TemperatureTemp(v)).into(),
            ),
            value_row(
                "Tint",
                self.tint,
                Some(Self::default().tint),
                -1.0..=1.0,
                0.01,
                Fmt::signed(2),
                move |v| EditMsg::Update(index, ModifierParam::TemperatureTint(v)).into(),
            ),
        ])
    }
}
