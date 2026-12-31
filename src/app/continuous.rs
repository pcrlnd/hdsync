//! Playback until it is stopped (Space): the app's side. The sound is rendered by `crate::continuous` in the
//! background; here the position line follows what is heard, and what the user changes meanwhile (the position,
//! the edit, what is heard) is passed on to the rendering.

use super::PitchApp;
use crate::config::PlayMode;
use crate::continuous::{self, Handle, Params, Restart};
use crate::playback::Which;
use eframe::egui;
use std::sync::Arc;

/// The end of the timeline when no length is known (seconds).
const UNKNOWN_END: f64 = 24.0 * 3600.0;

/// "Both" is the second track alone in the play mode that plays only that.
pub(super) fn resolve_which(which: Which, mode: PlayMode) -> Which {
    if which == Which::Both && mode == PlayMode::Second { Which::Second } else { which }
}

/// What continuous playing (Space, play in mpv) plays: the play mode's track, or the one track that is open when the
/// mode's track is missing (`have`: original, second). The play mode itself is not changed.
pub(super) fn continuous_which(mode: PlayMode, have: [bool; 2]) -> Which {
    match resolve_which(Which::Both, mode) {
        Which::Second if !have[1] && have[0] => Which::Original,
        w => w,
    }
}

/// What Space does.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SpaceAction {
    Stop,
    Start,
    Nothing,
}

/// `busy`: something plays or is being prepared. `modified`: Ctrl or Alt is held (then Space is not ours to start
/// with, but it still stops).
pub(super) fn space_action(busy: bool, modified: bool) -> SpaceAction {
    match (busy, modified) {
        (true, _) => SpaceAction::Stop,
        (false, false) => SpaceAction::Start,
        (false, true) => SpaceAction::Nothing,
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Phase {
    /// The first sound is being rendered.
    Rendering,
    /// Rendered; waiting for the first picture of the video preview.
    Holding,
    Playing,
}

pub(super) struct Cont {
    handle: Handle,
    phase: Phase,
    /// What is heard (kept by P, O, L, Shift+P).
    pub which: Which,
    /// The parameters the rendering has.
    sent: Params,
    seq: u64,
    /// The position line as this frame's follow left it: a different value means the user moved it.
    pos_set: f64,
    /// After the user moved the position: the position line stays until the sound of that restart is heard.
    await_seq: Option<u64>,
    /// Debug builds: when it was asked for, and when the first sound was rendered.
    #[cfg(debug_assertions)]
    t0: std::time::Instant,
    #[cfg(debug_assertions)]
    rendered: Option<std::time::Duration>,
}

impl PitchApp {
    /// Space: plays from the position line until stopped or the timeline ends, in the current play mode.
    pub(super) fn play_continuous(&mut self) {
        self.sync_edit();
        if self.play_rx.is_some() || self.vid.play_wait.is_some() || self.cont.is_some() {
            return;
        }
        let sources = self.sources();
        let which = continuous_which(self.cfg.play_mode, [sources[0].is_some(), sources[1].is_some()]);
        let Some((which, _, out_rate)) = self.play_setup(which, None) else { return };
        let Some(params) = self.play_params(which) else { return };
        let start = self.pos;
        self.video_prepare_play(start);
        let ctx = self.ctx_handle();
        let handle = continuous::spawn(params.clone(), start, out_rate, Arc::new(move || ctx.request_repaint()));
        self.play_range = None;
        self.cont = Some(Cont { handle, phase: Phase::Rendering, which, sent: params, seq: 0, pos_set: start, await_seq: None, #[cfg(debug_assertions)] t0: std::time::Instant::now(), #[cfg(debug_assertions)] rendered: None });
    }

    /// What the sound is made of now, with `which` heard; None when a track it needs is gone.
    fn play_params(&self, which: Which) -> Option<Params> {
        let tracks = self.sources();
        let needed = match which {
            Which::Original => tracks[0].is_some(),
            Which::Second => tracks[1].is_some(),
            Which::Both => tracks.iter().any(Option::is_some),
        };
        needed.then(|| Params {
            tracks,
            edit: self.edit.clone(),
            ratio: self.ratio,
            mode: self.cfg.stretch_mode,
            which,
            split: self.cfg.play_mode == PlayMode::Split,
            end: self.timeline_len().filter(|l| *l > 0.0).unwrap_or(UNKNOWN_END),
        })
    }

    /// Every frame, before the keys: starts the sound when it is rendered, follows it with the position line, and
    /// ends the playing when the stream is over.
    pub(super) fn poll_cont(&mut self) {
        let Some(c) = self.cont.as_ref() else { return };
        match c.phase {
            Phase::Rendering => {
                if c.handle.ready() {
                    // With the video preview the sound waits for the first picture.
                    let start = c.pos_set;
                    #[cfg(debug_assertions)]
                    if let Some(c) = self.cont.as_mut() {
                        c.rendered = Some(c.t0.elapsed());
                    }
                    if self.video_hold_sound(Vec::new(), start).is_some() {
                        self.cont_go(start);
                    } else if let Some(c) = self.cont.as_mut() {
                        c.phase = Phase::Holding;
                    }
                } else if !c.handle.running() {
                    self.stop_play();
                }
            }
            Phase::Holding => {}
            Phase::Playing => {
                if self.play_position().is_none() {
                    // The timeline ended (or the output was stopped).
                    self.cont = None;
                    self.video_stop();
                    return;
                }
                let heard = self.player.as_ref().and_then(|p| p.heard_position());
                let len = self.timeline_len();
                let Some(c) = self.cont.as_mut() else { return };
                let at = heard.and_then(|h| c.handle.timeline_at(h));
                if let Some((t, _)) = at.filter(|(_, seq)| c.await_seq.is_none_or(|a| *seq >= a)) {
                    c.await_seq = None;
                    self.pos = t.clamp(0.0, len.unwrap_or(f64::MAX).max(0.0));
                }
                c.pos_set = self.pos;
            }
        }
    }

    /// The sound starts, at timeline time `start`.
    pub(super) fn cont_go(&mut self, start: f64) {
        let Some(p) = self.player.as_ref() else {
            self.stop_play();
            return;
        };
        let feed = p.begin_stream();
        #[cfg(debug_assertions)]
        if let Some(c) = self.cont.as_ref() {
            println!("continuous: first 0.5 s rendered {:?} after the key, sound starts {:?} after it", c.rendered, c.t0.elapsed());
        }
        if let Some(c) = self.cont.as_mut() {
            c.handle.go(feed);
            c.phase = Phase::Playing;
            c.pos_set = start;
        }
        self.mpv_sound_started(start);
    }

    /// Playing until stopped was asked for and the sound has not started yet.
    pub(super) fn cont_preparing(&self) -> bool {
        self.cont.as_ref().is_some_and(|c| c.phase != Phase::Playing)
    }

    /// The timeline time being heard, while playing until stopped.
    pub(super) fn cont_heard(&self) -> Option<f64> {
        let c = self.cont.as_ref().filter(|c| c.phase == Phase::Playing)?;
        let h = self.player.as_ref()?.heard_position()?;
        c.handle.timeline_at(h).map(|(t, _)| t)
    }

    /// The sound has been restarted for a jump and its new place is not heard yet.
    pub(super) fn cont_settling(&self) -> bool {
        self.cont.as_ref().is_some_and(|c| c.await_seq.is_some())
    }

    /// Every frame, after everything that can change something: passes a moved position and changes of the edit
    /// or of what is heard on to the rendering.
    pub(super) fn cont_after_ui(&mut self) {
        if self.cont.as_ref().is_none_or(|c| c.phase != Phase::Playing) {
            return;
        }
        self.sync_edit();
        let which = self.cont.as_ref().map_or(Which::Both, |c| c.which);
        let Some(params) = self.play_params(which) else {
            // A track it needs was closed.
            self.stop_play();
            return;
        };
        let pos = self.pos;
        let Some(c) = self.cont.as_mut() else { return };
        let jump = (pos != c.pos_set).then_some(pos);
        if jump.is_some() || !params.same(&c.sent) {
            c.seq += 1;
            c.handle.restart(Restart { params: params.clone(), jump, seq: c.seq });
            c.sent = params;
            if jump.is_some() {
                c.await_seq = Some(c.seq);
                c.pos_set = pos;
            }
        }
        if let Some(p) = jump {
            // The video player goes to the new place too.
            self.mpv_jump(p);
        }
    }

    /// The keys of a Space press (see `space_action`); the key is taken so that a focused button does not click.
    pub(super) fn space_key(&mut self, ctx: &egui::Context, modified: bool) {
        ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Space));
        match space_action(self.preparing_or_playing(), modified) {
            SpaceAction::Stop => self.stop_play(),
            SpaceAction::Start => self.play_continuous(),
            SpaceAction::Nothing => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuous_playing_falls_back_to_the_open_track() {
        // Second only, with only the original open: the original.
        assert_eq!(continuous_which(PlayMode::Second, [true, false]), Which::Original);
        assert_eq!(continuous_which(PlayMode::Second, [true, true]), Which::Second);
        assert_eq!(continuous_which(PlayMode::Second, [false, true]), Which::Second);
        // Nothing open: unchanged (play_setup reports it).
        assert_eq!(continuous_which(PlayMode::Second, [false, false]), Which::Second);
        assert_eq!(continuous_which(PlayMode::Both, [true, false]), Which::Both);
        assert_eq!(continuous_which(PlayMode::Split, [false, true]), Which::Both);
    }

    #[test]
    fn space_starts_when_idle_and_stops_when_busy() {
        assert_eq!(space_action(false, false), SpaceAction::Start);
        assert_eq!(space_action(true, false), SpaceAction::Stop);
        assert_eq!(space_action(true, true), SpaceAction::Stop);
        assert_eq!(space_action(false, true), SpaceAction::Nothing);
    }

    #[test]
    fn both_is_the_second_track_in_that_play_mode() {
        assert_eq!(resolve_which(Which::Both, PlayMode::Second), Which::Second);
        assert_eq!(resolve_which(Which::Both, PlayMode::Both), Which::Both);
        assert_eq!(resolve_which(Which::Both, PlayMode::Split), Which::Both);
        assert_eq!(resolve_which(Which::Original, PlayMode::Second), Which::Original);
    }
}
