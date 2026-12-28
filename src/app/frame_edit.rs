//! Frame-based editing in Untouched mode (see `frames.rs`): the pure parts of the editing (the step of a move in
//! frames, snapping an edit onto the frame grid) and the state of the second track's frame grid.

use crate::cut::Edit;
use crate::frames::{FrameCodec, FrameGrid};
use crate::i18n::tr;
use crossbeam_channel::Receiver;

/// The frame grid of the second track.
pub(super) enum FrameGridState {
    /// No second track.
    None,
    /// Being read on a thread.
    Probing(Receiver<Result<FrameGrid, String>>),
    Ready(FrameGrid),
    /// Why the track cannot be edited by frames.
    Failed(String),
}

impl FrameGridState {
    /// Takes up the result of a running probe.
    pub(super) fn poll(&mut self) {
        if let Self::Probing(rx) = self {
            match rx.try_recv() {
                Ok(Ok(grid)) => *self = Self::Ready(grid),
                Ok(Err(e)) => *self = Self::Failed(e),
                Err(crossbeam_channel::TryRecvError::Empty) => {}
                Err(crossbeam_channel::TryRecvError::Disconnected) => *self = Self::Failed(tr("reading the frames stopped unexpectedly").into()),
            }
        }
    }
}

/// The codec's name for messages.
pub(super) fn codec_label(codec: FrameCodec) -> &'static str {
    match codec {
        FrameCodec::Ac3 => "AC-3",
        FrameCodec::Eac3 => "E-AC-3",
        FrameCodec::Aac => "AAC",
        FrameCodec::Dts => "DTS",
    }
}

/// How many whole frames a move of `delta` seconds is (sign included): at least one frame in the direction of
/// `delta`, otherwise the nearest number of frames. `d` is the frame duration.
pub(super) fn frame_steps(delta: f64, d: f64) -> f64 {
    if delta == 0.0 || !(d > 0.0) {
        return 0.0;
    }
    delta.signum() * (delta.abs() / d).round().max(1.0)
}

/// Moves `edit` onto the frames: every offset, cut, resume point, head and tail snapped, the pitch set to 0. A cut
/// that lands on the one before it (or on the head or tail) is removed. Returns the largest move in seconds of
/// anything that moved.
pub(super) fn snap_edit(edit: &mut Edit, grid: &FrameGrid) -> f64 {
    let mut max = 0.0f64;
    let mut snap = |v: &mut f64, to: f64| {
        max = max.max((to - *v).abs());
        *v = to;
    };
    for o in edit.offsets.iter_mut() {
        snap(o, grid.snap_offset(*o));
    }
    for c in edit.cuts.iter_mut() {
        snap(c, grid.snap_u(*c));
    }
    for (r, c) in edit.resume.iter_mut().zip(&edit.cuts) {
        let to = grid.snap_u(*r).max(*c);
        snap(r, to);
    }
    if let Some(h) = edit.head.as_mut() {
        snap(h, grid.snap_u(*h));
    }
    if let Some(t) = edit.tail.as_mut() {
        snap(t, grid.snap_u(*t));
    }
    edit.pitch_cents = 0.0;
    // Cuts that became equal (or reached the head or the tail): the later one goes.
    let mut j = 0;
    while j < edit.cuts.len() {
        let before = if j == 0 { edit.head } else { Some(edit.cuts[j - 1]) };
        let hits_tail = j + 1 == edit.cuts.len() && edit.tail.is_some_and(|t| edit.cuts[j] >= t);
        if before.is_some_and(|b| edit.cuts[j] <= b) || hits_tail {
            edit.remove_cut(j);
        } else {
            j += 1;
        }
    }
    max
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> FrameGrid {
        FrameGrid { codec: FrameCodec::Ac3, rate: 48000, samples: 1536, phase: 0.0, lead: 0, drc: false, history: false }
    }

    #[test]
    fn steps_are_at_least_one_frame_and_keep_the_sign() {
        let d = 0.032;
        assert_eq!(frame_steps(0.001, d), 1.0);
        assert_eq!(frame_steps(-0.001, d), -1.0);
        assert_eq!(frame_steps(0.010, d), 1.0);
        assert_eq!(frame_steps(0.100, d), 3.0);
        assert_eq!(frame_steps(-1.0, d), -31.0);
        assert_eq!(frame_steps(0.0, d), 0.0);
    }

    #[test]
    fn snapping_an_edit_puts_everything_on_frames() {
        let g = grid();
        let d = g.duration();
        let mut e = Edit::new(0.0123);
        e.cuts = vec![1.0, 2.0];
        e.resume = vec![1.0, 2.01];
        e.offsets = vec![0.0123, -0.5, 0.2];
        e.gaps = vec![Default::default(); 2];
        e.head = Some(0.1);
        e.tail = Some(3.3);
        e.pitch_cents = 12.0;
        let moved = snap_edit(&mut e, &g);
        assert!(moved > 0.0 && moved <= d / 2.0 + 1e-12);
        let on = |v: f64| g.aligned_offset(v);
        assert!(e.offsets.iter().chain(&e.cuts).chain(&e.resume).chain(e.head.iter()).chain(e.tail.iter()).all(|v| on(*v)));
        assert_eq!(e.pitch_cents, 0.0);
        assert!(e.cuts[0] < e.cuts[1] && e.resume.iter().zip(&e.cuts).all(|(r, c)| r >= c));
        // Snapping again changes nothing.
        let again = e.clone();
        assert!(snap_edit(&mut e, &g) < 1e-9);
        assert_eq!(e.cuts, again.cuts);
    }

    #[test]
    fn cuts_that_land_together_are_merged() {
        let g = grid();
        let d = g.duration();
        let mut e = Edit::new(0.0);
        e.cuts = vec![1.0 * d, 1.0 * d + 0.001];
        e.resume = e.cuts.clone();
        e.offsets = vec![0.0, 0.1, 0.2];
        e.gaps = vec![Default::default(); 2];
        snap_edit(&mut e, &g);
        assert_eq!((e.cuts.len(), e.resume.len(), e.offsets.len(), e.gaps.len()), (1, 1, 2, 1));
    }
}
