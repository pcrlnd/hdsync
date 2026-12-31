//! What of the project is saved, to know whether closing or replacing it would lose work.

use crate::config::StretchMode;
use crate::cut::Edit;
use std::path::PathBuf;

/// The settings a project file holds besides the edit. The position and the downmix choice are left out.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Settings {
    pub stretch_mode: StretchMode,
    pub frame_based: bool,
    pub frame_copy_fills: bool,
    pub input_fps: String,
    pub output_fps: String,
    /// The original's file and audio stream index.
    pub original: Option<(PathBuf, usize)>,
    /// The external video of the preview.
    pub video: Option<PathBuf>,
}

/// The state that counts as saved.
#[derive(Clone, Debug)]
pub(super) struct Saved {
    pub edit: Edit,
    /// `None` for a freshly opened track: a setting changed before the first save is no unsaved work.
    pub settings: Option<Settings>,
}

impl Saved {
    /// Whether `edit` or `settings` are unsaved work.
    pub fn differs(&self, edit: &Edit, settings: &Settings) -> bool {
        !same_edit(&self.edit, edit) || self.settings.as_ref().is_some_and(|s| s != settings)
    }
}

/// Equal edits; times may differ by less than a microsecond (putting them on the frames again rounds them).
fn same_edit(a: &Edit, b: &Edit) -> bool {
    let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
    let all_near = |a: &[f64], b: &[f64]| a.len() == b.len() && a.iter().zip(b).all(|(&a, &b)| near(a, b));
    let end_near = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (Some(a), Some(b)) => near(a, b),
        (a, b) => a.is_none() && b.is_none(),
    };
    all_near(&a.cuts, &b.cuts)
        && all_near(&a.resume, &b.resume)
        && all_near(&a.offsets, &b.offsets)
        && end_near(a.head, b.head)
        && end_near(a.tail, b.tail)
        && a.gaps == b.gaps
        && a.original_fx == b.original_fx
        && a.pitch_cents == b.pitch_cents
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cut::GapFill;

    fn settings() -> Settings {
        Settings {
            stretch_mode: StretchMode::Untouched,
            frame_based: false,
            frame_copy_fills: false,
            input_fps: "25".into(),
            output_fps: "24000/1001".into(),
            original: Some(("a.mkv".into(), 0)),
            video: None,
        }
    }

    #[test]
    fn a_fresh_track_is_dirty_only_when_the_edit_changed() {
        let saved = Saved { edit: Edit::new(0.0), settings: None };
        assert!(!saved.differs(&Edit::new(0.0), &settings()));
        // Settings changed before the first save.
        let other = Settings { input_fps: "30".into(), original: None, ..settings() };
        assert!(!saved.differs(&Edit::new(0.0), &other));
        assert!(saved.differs(&Edit::new(0.5), &settings()));
    }

    #[test]
    fn a_cut_that_is_undone_is_clean_again() {
        let saved = Saved { edit: Edit::new(0.0), settings: None };
        let mut edit = Edit::new(0.0);
        edit.split(1.0, 0.01, GapFill::default()).unwrap();
        assert!(saved.differs(&edit, &settings()));
        assert!(!saved.differs(&Edit::new(0.0), &settings()));
        // Rounding is no change.
        assert!(!saved.differs(&Edit::new(1e-9), &settings()));
        let mut edit = Edit::new(0.0);
        edit.pitch_cents = 1.0;
        assert!(saved.differs(&edit, &settings()));
    }

    #[test]
    fn settings_count_once_the_project_was_saved() {
        let saved = Saved { edit: Edit::new(0.0), settings: Some(settings()) };
        assert!(!saved.differs(&Edit::new(0.0), &settings()));
        let edit = Edit::new(0.0);
        assert!(saved.differs(&edit, &Settings { stretch_mode: StretchMode::Resample, ..settings() }));
        assert!(saved.differs(&edit, &Settings { output_fps: "25".into(), ..settings() }));
        assert!(saved.differs(&edit, &Settings { video: Some("v.mkv".into()), ..settings() }));
        // The original was replaced, or its audio stream.
        assert!(saved.differs(&edit, &Settings { original: Some(("b.mkv".into(), 0)), ..settings() }));
        assert!(saved.differs(&edit, &Settings { original: Some(("a.mkv".into(), 1)), ..settings() }));
    }
}
