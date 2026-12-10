//! Helpers for the opt-in tests that use real audio files.

use crate::ffmpeg;
use crate::render::Tracks;
use crate::source;
use eframe::egui;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Loads the files named by HDSYNC_TEST_A / HDSYNC_TEST_B and waits for decoding.
pub fn load_tracks() -> Option<Tracks> {
    let (Ok(a), Ok(b)) = (std::env::var("HDSYNC_TEST_A"), std::env::var("HDSYNC_TEST_B")) else {
        println!("skipped: set HDSYNC_TEST_A and HDSYNC_TEST_B");
        return None;
    };
    let tools = ffmpeg::locate(crate::config::ToolsMode::Auto, "", "").expect("ffmpeg not found");
    let ctx = egui::Context::default();
    let sources: Vec<_> = [a, b]
        .iter()
        .map(|p| {
            let path = Path::new(p);
            let stream = ffmpeg::probe(&tools, path).expect("probe").into_iter().next().expect("no audio stream");
            source::start_upfront(&tools, path, &stream, 16_000, &ctx)
        })
        .collect();
    let start = Instant::now();
    while !sources.iter().all(|s| s.progress.is_finished()) {
        assert!(start.elapsed() < Duration::from_secs(300), "decode timeout");
        std::thread::sleep(Duration::from_millis(100));
    }
    for s in &sources {
        assert_eq!(s.progress.error(), None);
    }
    let mut it = sources.into_iter();
    let a: Arc<dyn source::SampleSource> = it.next().unwrap();
    let b: Arc<dyn source::SampleSource> = it.next().unwrap();
    Some([Some(a), Some(b)])
}
