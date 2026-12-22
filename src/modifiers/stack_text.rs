//! The edit stack as text, for copying edits between images and instances.
//!
//! The text is TOML with a version key first, so a paste can tell Bloom edits
//! from any other text on the clipboard by its opening line. It also records
//! the size of the image the stack was built on. Crops are stored in that
//! image's pixels, so a paste onto a different size rescales each crop by the
//! share of its stage it covered, the same rule as moving to the next image.
//!
//! Every modifier deserializes with defaults for missing fields, so text from
//! an older build still pastes after a modifier gains a setting. Whether a card
//! is expanded is a view state and is not copied.

use serde::{Deserialize, Serialize};

use super::Modifier;

pub const HEADER: &str = "bloom_stack";
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct StackText {
    bloom_stack: u32,
    source: [u32; 2],
    modifier: Vec<Modifier>,
}

pub fn to_text(stack: &[Modifier], source: (u32, u32)) -> Result<String, String> {
    toml::to_string(&StackText {
        bloom_stack: VERSION,
        source: [source.0, source.1],
        modifier: stack.to_vec(),
    })
    .map_err(|e| e.to_string())
}

pub fn is_stack_text(text: &str) -> bool {
    text.trim_start().starts_with(HEADER)
}

pub fn from_text(text: &str) -> Result<(Vec<Modifier>, (u32, u32)), String> {
    let parsed: StackText = toml::from_str(text).map_err(|e| e.to_string())?;
    if parsed.bloom_stack != VERSION {
        return Err(format!(
            "these edits come from a newer Bloom (format {})",
            parsed.bloom_stack
        ));
    }
    let [w, h] = parsed.source;
    Ok((parsed.modifier, (w.max(1), h.max(1))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modifiers::kinds::{Drawing, Stroke, Text, Trim};
    use crate::modifiers::{ModifierKind, ModifierType};
    use std::time::Duration;

    fn sig(stack: &[Modifier]) -> Vec<(bool, u64)> {
        use std::hash::Hasher;
        stack
            .iter()
            .map(|m| {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                m.kind.hash_into(&mut h);
                (m.enabled, h.finish())
            })
            .collect()
    }

    #[test]
    fn every_modifier_survives_a_round_trip() {
        let mut stack: Vec<Modifier> = ModifierType::ALL
            .iter()
            .map(|t| Modifier::new(ModifierKind::from(t.clone())))
            .collect();
        stack[1].enabled = false;
        stack.push(Modifier::new(ModifierKind::Drawing(Drawing {
            strokes: vec![Stroke {
                cap: Default::default(),
                radius: 0.0,
                shape: Default::default(),
                fill: false,
                points: vec![[0.1, 0.2], [0.3, 0.4]],
                size: 12.0,
                hardness: 0.5,
                opacity: 0.8,
                color: [0.1, 0.2, 0.3],
                erase: true,
            }],
        })));
        stack.push(Modifier::new(ModifierKind::Text(Text {
            content: "two \"quoted\"\nlines".into(),
            rotation: 12.5,
            ..Text::default()
        })));
        stack.push(Modifier::new(ModifierKind::Trim(Trim {
            start: Duration::from_millis(250),
            end: Some(Duration::from_secs(3)),
        })));

        let text = to_text(&stack, (640, 480)).unwrap();
        assert!(is_stack_text(&text), "{text}");
        let (back, source) = from_text(&text).unwrap();
        assert_eq!(source, (640, 480));
        assert_eq!(sig(&back), sig(&stack), "{text}");
    }

    #[test]
    fn missing_settings_take_their_defaults_and_newer_formats_are_refused() {
        let (stack, _) = from_text(
            "bloom_stack = 1\nsource = [10, 10]\n[[modifier]]\n[modifier.kind.Exposure]\n",
        )
        .unwrap();
        assert!(stack[0].enabled);
        assert!(matches!(&stack[0].kind, ModifierKind::Exposure(e) if e.exposure == 0.0));

        assert!(from_text("bloom_stack = 2\nsource = [1, 1]\nmodifier = []\n").is_err());
        assert!(!is_stack_text("C:\\photos\\cat.png"));
    }
}
