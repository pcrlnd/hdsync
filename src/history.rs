//! Undo history of the cut and delay state: snapshots taken before each change, with consecutive changes of
//! the same kind merged into one step while they are part of one gesture.

use crate::i18n::{tr, trf};
use std::time::{Duration, Instant};

/// Most steps kept.
pub const LIMIT: usize = 200;
/// Changes of the same kind closer together than this are one step.
pub const MERGE: Duration = Duration::from_secs(1);

/// What a step did (also the text of "Undo ..." / "Redo ...").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Moved or searched segment `n` (0-based) by hand: keys, drag.
    Move(usize),
    /// Reset the delay of segment `n`.
    Reset(usize),
    /// Changed the settings of the gap at cut `n`.
    Gap(usize),
    /// Changed the gain or compressor of the original's fills.
    OriginalFx,
    /// Changed the pitch of the second track.
    Pitch,
    Cut,
    Delete,
    /// Deleted segment `n` (0-based), leaving a gap.
    DeleteSegment(usize),
    /// Deleted segment `n` (0-based) and moved the later ones earlier.
    DeleteSegmentClose(usize),
    Align,
    Search,
    ClearCuts,
    /// Moved the delays and cuts onto the frames of the second track (frame-based editing).
    SnapToFrames,
    /// Made the original's gain and compressor neutral because fills are copied from its frames.
    CopyFillsFromOriginal,
}

impl Kind {
    pub fn label(self) -> String {
        match self {
            Kind::Move(k) => trf!("move segment {number}", number = k + 1),
            Kind::Reset(k) => trf!("reset delay of segment {number}", number = k + 1),
            Kind::Gap(j) => trf!("change gap {number}", number = j + 1),
            Kind::OriginalFx => tr("change original gain/compressor").to_owned(),
            Kind::Pitch => tr("change pitch").to_owned(),
            Kind::Cut => tr("cut##undo step").to_owned(),
            Kind::Delete => tr("remove cut").to_owned(),
            Kind::DeleteSegment(k) => trf!("delete segment {number}", number = k + 1),
            Kind::DeleteSegmentClose(k) => trf!("delete segment {number} and close the gap", number = k + 1),
            Kind::Align => tr("line up with previous segment").to_owned(),
            Kind::Search => tr("search##undo step").to_owned(),
            Kind::ClearCuts => tr("clear cut points").to_owned(),
            Kind::SnapToFrames => tr("snap to frames").to_owned(),
            Kind::CopyFillsFromOriginal => tr("copy fills from original").to_owned(),
        }
    }
}

struct Step<T> {
    /// The state to go back to (undo stack) or forward to (redo stack).
    state: T,
    kind: Kind,
}

/// The group the last recorded change belongs to.
struct Group {
    kind: Kind,
    at: Instant,
    /// Merges whatever the time (a drag in progress).
    held: bool,
}

pub struct History<T> {
    undo: Vec<Step<T>>,
    redo: Vec<Step<T>>,
    group: Option<Group>,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self { undo: Vec::new(), redo: Vec::new(), group: None }
    }
}

impl<T: Clone + PartialEq> History<T> {
    /// Call with the state *before* a change. A change of the same kind as the previous one, less than
    /// `MERGE` after it (or any time after it while `held`, e.g. during a drag), joins the previous step.
    pub fn record(&mut self, kind: Kind, now: Instant, before: &T, held: bool) {
        if let Some(g) = &mut self.group {
            if g.kind == kind && (g.held || now.saturating_duration_since(g.at) < MERGE) {
                g.at = now;
                g.held = g.held || held;
                return;
            }
        }
        self.push(kind, before);
        self.group = Some(Group { kind, at: now, held });
    }

    /// A change that is always a step of its own.
    pub fn record_new(&mut self, kind: Kind, before: &T) {
        self.push(kind, before);
        self.group = None;
    }

    fn push(&mut self, kind: Kind, before: &T) {
        self.redo.clear();
        self.undo.push(Step { state: before.clone(), kind });
        if self.undo.len() > LIMIT {
            self.undo.remove(0);
        }
    }

    /// Ends the current group: the next change is a new step (end of a drag, a different action).
    pub fn break_group(&mut self) {
        self.group = None;
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.group = None;
    }

    pub fn undo_kind(&self) -> Option<Kind> {
        self.undo.last().map(|s| s.kind)
    }

    pub fn redo_kind(&self) -> Option<Kind> {
        self.redo.last().map(|s| s.kind)
    }

    /// Steps back from `current`; returns the state to restore. Steps that would change nothing are skipped.
    pub fn undo(&mut self, current: &T) -> Option<(T, Kind)> {
        self.group = None;
        while let Some(step) = self.undo.pop() {
            if step.state == *current {
                continue;
            }
            self.redo.push(Step { state: current.clone(), kind: step.kind });
            return Some((step.state, step.kind));
        }
        None
    }

    /// Steps forward from `current`; returns the state to restore.
    pub fn redo(&mut self, current: &T) -> Option<(T, Kind)> {
        self.group = None;
        while let Some(step) = self.redo.pop() {
            if step.state == *current {
                continue;
            }
            self.undo.push(Step { state: current.clone(), kind: step.kind });
            return Some((step.state, step.kind));
        }
        None
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64, base: Instant) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn undo_and_redo_walk_the_states() {
        let mut h = History::<i32>::default();
        h.record_new(Kind::Cut, &0);
        h.record_new(Kind::Delete, &1);
        assert_eq!(h.undo_kind(), Some(Kind::Delete));
        assert_eq!(h.undo(&2), Some((1, Kind::Delete)));
        assert_eq!(h.undo(&1), Some((0, Kind::Cut)));
        assert_eq!(h.undo(&0), None);
        assert_eq!(h.redo_kind(), Some(Kind::Cut));
        assert_eq!(h.redo(&0), Some((1, Kind::Cut)));
        assert_eq!(h.redo(&1), Some((2, Kind::Delete)));
        assert_eq!(h.redo(&2), None);
        assert!(h.can_undo() && !h.can_redo());
    }

    #[test]
    fn a_new_change_clears_redo() {
        let mut h = History::<i32>::default();
        h.record_new(Kind::Cut, &0);
        h.undo(&1);
        assert!(h.can_redo());
        h.record_new(Kind::Align, &0);
        assert!(!h.can_redo());
    }

    #[test]
    fn same_kind_within_a_second_is_one_step() {
        let t = Instant::now();
        let mut h = History::<i32>::default();
        h.record(Kind::Move(1), at(0, t), &0, false);
        h.record(Kind::Move(1), at(500, t), &1, false);
        h.record(Kind::Move(1), at(1200, t), &2, false); // 700 ms after the previous one
        assert_eq!(h.undo(&3), Some((0, Kind::Move(1))));
        assert_eq!(h.undo(&0), None);
    }

    #[test]
    fn pause_or_other_kind_starts_a_new_step() {
        let t = Instant::now();
        let mut h = History::<i32>::default();
        h.record(Kind::Move(1), at(0, t), &0, false);
        h.record(Kind::Move(1), at(1500, t), &1, false);
        h.record(Kind::Move(2), at(1600, t), &2, false);
        h.record(Kind::Gap(0), at(1700, t), &3, false);
        assert_eq!(h.undo(&4), Some((3, Kind::Gap(0))));
        assert_eq!(h.undo(&3), Some((2, Kind::Move(2))));
        assert_eq!(h.undo(&2), Some((1, Kind::Move(1))));
        assert_eq!(h.undo(&1), Some((0, Kind::Move(1))));
    }

    #[test]
    fn held_gestures_merge_until_broken() {
        let t = Instant::now();
        let mut h = History::<i32>::default();
        h.record(Kind::Gap(0), at(0, t), &0, true);
        h.record(Kind::Gap(0), at(5000, t), &1, true);
        h.break_group();
        h.record(Kind::Gap(0), at(5100, t), &2, false);
        assert_eq!(h.undo(&3), Some((2, Kind::Gap(0))));
        assert_eq!(h.undo(&2), Some((0, Kind::Gap(0))));
        assert_eq!(h.undo(&0), None);
    }

    #[test]
    fn record_new_never_merges() {
        let t = Instant::now();
        let mut h = History::<i32>::default();
        h.record_new(Kind::Search, &0);
        h.record(Kind::Search, at(10, t), &1, false);
        h.record_new(Kind::Search, &2);
        h.record_new(Kind::Search, &3);
        let mut n = 0;
        let mut cur = 4;
        while let Some((s, _)) = h.undo(&cur) {
            cur = s;
            n += 1;
        }
        assert_eq!(n, 4);
    }

    #[test]
    fn undo_ends_the_group() {
        let t = Instant::now();
        let mut h = History::<i32>::default();
        h.record(Kind::Move(0), at(0, t), &0, false);
        h.undo(&1);
        h.redo(&0);
        h.record(Kind::Move(0), at(100, t), &1, false);
        assert_eq!(h.undo(&2), Some((1, Kind::Move(0))));
    }

    #[test]
    fn steps_that_change_nothing_are_skipped() {
        let mut h = History::<i32>::default();
        h.record_new(Kind::Cut, &0);
        h.record_new(Kind::Search, &1);
        assert_eq!(h.undo(&1), Some((0, Kind::Cut)));
    }

    #[test]
    fn limit_drops_the_oldest() {
        let mut h = History::<usize>::default();
        for i in 0..LIMIT + 50 {
            h.record_new(Kind::Cut, &i);
        }
        let mut cur = LIMIT + 50;
        let mut n = 0;
        let mut last = 0;
        while let Some((s, _)) = h.undo(&cur) {
            cur = s;
            last = s;
            n += 1;
        }
        assert_eq!(n, LIMIT);
        assert_eq!(last, 50);
    }

    #[test]
    fn clear_forgets_everything() {
        let mut h = History::<i32>::default();
        h.record_new(Kind::Cut, &0);
        h.undo(&1);
        h.clear();
        assert!(!h.can_undo() && !h.can_redo());
        assert_eq!(h.undo(&0), None);
    }

    #[test]
    fn deleting_a_segment_is_a_step_with_its_own_label() {
        use crate::cut::{Edit, GapFill};
        assert_eq!(Kind::DeleteSegment(1).label(), "delete segment 2");
        assert_eq!(Kind::DeleteSegmentClose(0).label(), "delete segment 1 and close the gap");
        let mut e = Edit::new(0.0);
        e.split(1.0, 0.01, GapFill::default()).unwrap();
        e.split(2.0, 0.01, GapFill::default()).unwrap();
        let mut h = History::<Edit>::default();
        let mut now = e.clone();
        let mut states = vec![now.clone()];
        for (k, ripple) in [(1, true), (0, false)] {
            let before = now.clone();
            now.delete_segment(k, ripple, 5.0).unwrap();
            h.record_new(if ripple { Kind::DeleteSegmentClose(k) } else { Kind::DeleteSegment(k) }, &before);
            states.push(now.clone());
        }
        assert!(now.has_removed());
        // Undo restores head, tail, resume points and offsets exactly; redo comes back to the same state.
        assert_eq!(h.undo_kind(), Some(Kind::DeleteSegment(0)));
        let (back, kind) = h.undo(&now).unwrap();
        assert_eq!((back.clone(), kind), (states[1].clone(), Kind::DeleteSegment(0)));
        let (back, kind) = h.undo(&back).unwrap();
        assert_eq!((back.clone(), kind), (states[0].clone(), Kind::DeleteSegmentClose(1)));
        assert!(!back.has_removed());
        assert_eq!(h.redo(&back).unwrap().0, states[1]);
        assert_eq!(h.redo(&states[1]).unwrap().0, states[2]);
    }
}
