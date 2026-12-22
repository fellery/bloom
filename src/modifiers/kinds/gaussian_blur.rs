//! Gaussian blur: separable, so it runs as a horizontal pass then a vertical one.

use std::collections::hash_map::DefaultHasher;
use std::hash::Hash;

use iced::Element;
use iced::widget::column;

use crate::app::{EditMsg, Message};
use crate::modifiers::{InputRequest, ModifierImpl, ModifierParam, ViewCtx};

use super::{finish, hash_f32, number_row};

const MAX_RADIUS: f32 = 500.0;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GaussianBlur {
    pub radius: f32,
}

impl Default for GaussianBlur {
    fn default() -> Self {
        Self { radius: 5.0 }
    }
}

impl ModifierImpl for GaussianBlur {
    fn name(&self) -> &'static str {
        "Gaussian Blur"
    }

    fn has_effect(&self) -> bool {
        self.radius > 0.0
    }

    fn input_request(&self) -> InputRequest {
        InputRequest::Neighborhood {
            radius_px: self.radius,
            separable: true,
        }
    }

    fn apply_param(&mut self, param: ModifierParam, _img_size: Option<(u32, u32)>) {
        if let ModifierParam::GaussianBlurRadius(v) = param {
            self.radius = v.clamp(0.0, MAX_RADIUS);
        }
    }

    fn hash(&self, hasher: &mut DefaultHasher) {
        7u8.hash(hasher);
        hash_f32(self.radius, hasher);
    }

    fn view(&self, index: usize, _ctx: ViewCtx) -> Element<'_, Message> {
        finish(column![number_row(
            "Radius",
            self.radius,
            0.0,
            0.5,
            "px",
            move |v| EditMsg::Update(index, ModifierParam::GaussianBlurRadius(v)).into(),
        )])
    }
}
