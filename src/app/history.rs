//! Undo and redo for the modifier stack, as whole-stack snapshots.
//!
//! The stack is an Arc'd Vec, so a snapshot is a pointer copy until something
//! edits it. Snapshotting the whole stack, rather than inverting each message,
//! means an edit nobody wrote an inverse for still undoes, including ones added
//! later.
//!
//! One gesture is one step. A slider drag, a crop drag, a text box being typed
//! into or dragged, and a brush stroke each send a stream of messages; each
//! names a Coalesce key, and a message whose key matches the previous one
//! within MERGE_WINDOW joins the step already recorded instead of starting a
//! new one. A stroke merges for as long as it lasts, since a slow stroke is
//! still one stroke, and its start always opens a new step so two strokes in a
//! row stay separate.
//!
//! A message that changes nothing records nothing. The check compares the
//! stack's content hash, not the Arc pointer: the pointer moves whenever
//! anything takes a mutable borrow, edit or not.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::modifiers::Modifier;

const CAPACITY: usize = 200;
const MERGE_WINDOW: Duration = Duration::from_millis(1000);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coalesce {
    Param(
        usize,
        std::mem::Discriminant<crate::modifiers::ModifierParam>,
    ),
    TextMove(usize),
    CropRect(usize),
    Nudge,
    StrokeStart(usize),
    Stroke(usize),
}

#[derive(Default)]
pub struct History {
    undo: Vec<Arc<Vec<Modifier>>>,
    redo: Vec<Arc<Vec<Modifier>>>,
    last: Option<(Coalesce, Instant)>,
}

pub fn stack_hash(stack: &[Modifier]) -> u64 {
    let mut h = DefaultHasher::new();
    stack.len().hash(&mut h);
    for m in stack {
        m.enabled.hash(&mut h);
        m.kind.hash_into(&mut h);
    }
    h.finish()
}

impl History {
    pub fn record(&mut self, before: Arc<Vec<Modifier>>, key: Option<Coalesce>, now: Instant) {
        self.redo.clear();
        let merge = match (key, self.last) {
            (
                Some(Coalesce::Stroke(i)),
                Some((Coalesce::StrokeStart(j) | Coalesce::Stroke(j), _)),
            ) => i == j,
            (Some(Coalesce::StrokeStart(_)), _) => false,
            (Some(k), Some((last, at))) => k == last && now.duration_since(at) <= MERGE_WINDOW,
            _ => false,
        };
        if !merge || self.undo.is_empty() {
            self.undo.push(before);
            if self.undo.len() > CAPACITY {
                self.undo.remove(0);
            }
        }
        self.last = key.map(|k| (k, now));
    }

    pub fn undo(&mut self, current: Arc<Vec<Modifier>>) -> Option<Arc<Vec<Modifier>>> {
        let prev = self.undo.pop()?;
        self.redo.push(current);
        self.last = None;
        Some(prev)
    }

    pub fn redo(&mut self, current: Arc<Vec<Modifier>>) -> Option<Arc<Vec<Modifier>>> {
        let next = self.redo.pop()?;
        self.undo.push(current);
        self.last = None;
        Some(next)
    }

    #[cfg(test)]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modifiers::kinds::Exposure;
    use crate::modifiers::{ModifierKind, ModifierParam};

    fn stack(e: f32) -> Arc<Vec<Modifier>> {
        Arc::new(vec![Modifier::new(ModifierKind::Exposure(Exposure {
            exposure: e,
        }))])
    }

    fn param() -> Option<Coalesce> {
        Some(Coalesce::Param(
            0,
            std::mem::discriminant(&ModifierParam::Exposure(0.0)),
        ))
    }

    #[test]
    fn a_drag_is_one_step_but_a_pause_starts_another() {
        let mut h = History::default();
        let t = Instant::now();
        h.record(stack(0.0), param(), t);
        h.record(stack(0.1), param(), t + Duration::from_millis(30));
        h.record(stack(0.2), param(), t + Duration::from_millis(60));
        assert_eq!(h.undo.len(), 1, "one drag became several steps");
        h.record(stack(0.3), param(), t + Duration::from_secs(5));
        assert_eq!(h.undo.len(), 2, "a later drag merged into the first");
    }

    #[test]
    fn each_stroke_is_its_own_step_however_long_it_takes() {
        let mut h = History::default();
        let t = Instant::now();
        h.record(stack(0.0), Some(Coalesce::StrokeStart(0)), t);
        h.record(
            stack(0.0),
            Some(Coalesce::Stroke(0)),
            t + Duration::from_secs(9),
        );
        h.record(
            stack(0.0),
            Some(Coalesce::StrokeStart(0)),
            t + Duration::from_secs(9),
        );
        assert_eq!(h.undo.len(), 2);
    }

    #[test]
    fn a_new_edit_after_undo_drops_the_redo_branch() {
        let mut h = History::default();
        let t = Instant::now();
        h.record(stack(0.0), None, t);
        let back = h.undo(stack(1.0)).unwrap();
        assert_eq!(stack_hash(&back), stack_hash(&stack(0.0)));
        assert!(h.can_redo());
        h.record(stack(0.0), None, t);
        assert!(!h.can_redo());
    }
}
