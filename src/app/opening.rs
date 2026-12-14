//! Opening files and projects without blocking the window: everything that touches the file (ffprobe, the
//! file's identity for the cache name, reading a project) runs on a background thread, and the window only polls
//! the results here. See `Queue` for the order and replacement rules.

use super::{PitchApp, StreamPicker};
use crate::ffmpeg::{self, AudioStream, Tools};
use crate::project::{self, Project};
use crate::source::FileId;
use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// A probed file: its audio streams and its identity.
pub(super) struct Probed {
    pub path: PathBuf,
    pub id: FileId,
    pub streams: Vec<AudioStream>,
}

/// A track of a project: the file, its identity and the stored audio stream.
pub(super) struct Picked {
    pub path: PathBuf,
    pub id: FileId,
    pub stream: AudioStream,
}

/// A project read from disk with both of its files probed.
pub(super) struct ProjectLoad {
    pub project: Project,
    pub original: Option<Picked>,
    pub second: Picked,
}

/// Files that came in together (dropped, from the command line, from the OS), looked at for a project file.
pub(super) struct Classified {
    pub paths: Vec<PathBuf>,
    /// The first of them that is a project file.
    pub project: Option<PathBuf>,
    /// From the command line: the files go to the tracks in the order given.
    pub cmdline: bool,
}

pub(super) type TrackResult = Result<Probed, String>;

/// Probes `path` and takes its identity.
fn probe_file(tools: &Tools, path: &Path) -> TrackResult {
    let streams = ffmpeg::probe(tools, path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Probed { path: path.to_path_buf(), id: FileId::of(path), streams })
}

/// Reads a project and probes its files. Everything is checked here, so on an error nothing is changed.
fn load_project(tools: Option<Tools>, list: &Path) -> Result<ProjectLoad, String> {
    let text = std::fs::read_to_string(list).map_err(|e| format!("cannot read: {e}"))?;
    let project = project::parse(&text)?;
    let tools = tools.ok_or("ffmpeg was not found, so files cannot be opened.")?;
    let dir = list.parent().map(Path::to_path_buf).unwrap_or_default();
    // A stored path that no longer exists: the same file name next to the project file.
    let find = |path: &Path| -> Result<PathBuf, String> {
        if path.is_file() {
            return Ok(path.to_path_buf());
        }
        let near = path.file_name().map(|n| dir.join(n));
        near.filter(|p| p.is_file()).ok_or_else(|| format!("{} was not found", path.display()))
    };
    let open = |path: &Path, stream: usize| -> Result<Picked, String> {
        let path = find(path)?;
        let streams = ffmpeg::probe(&tools, &path).map_err(|e| format!("{}: {e}", path.display()))?;
        let stream = streams
            .into_iter()
            .find(|s| s.audio_index == stream)
            .ok_or_else(|| format!("{} has no audio stream {}", path.display(), stream + 1))?;
        let id = FileId::of(&path);
        Ok(Picked { path, id, stream })
    };
    let original = project.original.as_ref().map(|(p, s)| open(p, *s)).transpose()?;
    let second = open(&project.second.0, project.second.1)?;
    Ok(ProjectLoad { project, original, second })
}

fn classify(paths: Vec<PathBuf>, cmdline: bool) -> Classified {
    let project = paths.iter().find(|p| project::is_project(p)).cloned();
    Classified { paths, project, cmdline }
}

/// The tracks that dropped files go to: with two or more files both, the first to the original; a single file
/// to the original when it is empty (nothing loaded and nothing opening there), else to the second track.
pub(super) fn drop_slots(count: usize, original_taken: bool) -> Vec<usize> {
    if count >= 2 {
        vec![0, 1]
    } else if original_taken {
        vec![1]
    } else {
        vec![0]
    }
}

/// The message of the status line while files are opening.
pub(super) fn opening_text(labels: &[&str]) -> Option<String> {
    (!labels.is_empty()).then(|| format!("Opening {}...", labels.join(", ")))
}

fn file_label(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// Runs `f` on a background thread; the window is woken when it is done.
fn spawn_job<R: Send + 'static>(ctx: egui::Context, f: impl FnOnce() -> R + Send + 'static) -> Receiver<R> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    std::thread::Builder::new()
        .name("open".into())
        .spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        })
        .expect("spawn open thread");
    rx
}

// ------------------------------------------------------------------------------------------------ the queue

struct Job<P, R> {
    #[cfg_attr(not(test), allow(dead_code))]
    seq: u64,
    slot: usize,
    label: String,
    payload: P,
    result: Option<R>,
}

/// The files being opened, one job per track slot, in the order they were asked for.
///
/// - A new job for a slot replaces the one still there for it (running, or done but not applied yet); its late
///   result finds no job and is ignored.
/// - Results are applied in the order of the jobs, so the files come in as they were given, and nothing is
///   applied while something else (the stream picker) holds the queue.
pub(super) struct Queue<P, R> {
    next: u64,
    jobs: VecDeque<Job<P, R>>,
}

impl<P, R> Default for Queue<P, R> {
    fn default() -> Self {
        Self { next: 0, jobs: VecDeque::new() }
    }
}

impl<P, R> Queue<P, R> {
    pub fn push(&mut self, slot: usize, label: impl Into<String>, payload: P) -> u64 {
        self.jobs.retain(|j| j.slot != slot);
        let seq = self.next;
        self.next += 1;
        self.jobs.push_back(Job { seq, slot, label: label.into(), payload, result: None });
        seq
    }

    /// The result of job `seq`; false (and the result dropped) when the job was replaced or cleared meanwhile.
    #[cfg(test)]
    pub fn deliver(&mut self, seq: u64, result: R) -> bool {
        match self.jobs.iter_mut().find(|j| j.seq == seq) {
            Some(j) if j.result.is_none() => {
                j.result = Some(result);
                true
            }
            _ => false,
        }
    }

    /// Asks every job without a result for it.
    pub fn poll(&mut self, mut get: impl FnMut(&P) -> Option<R>) {
        for j in self.jobs.iter_mut().filter(|j| j.result.is_none()) {
            j.result = get(&j.payload);
        }
    }

    /// The first job's result when it is there and nothing `blocked` the queue.
    pub fn next_ready(&mut self, blocked: bool) -> Option<(usize, R)> {
        if blocked || self.jobs.front().is_none_or(|j| j.result.is_none()) {
            return None;
        }
        let j = self.jobs.pop_front()?;
        Some((j.slot, j.result?))
    }

    /// A job for `slot` is running or waiting to be applied.
    pub fn busy(&self, slot: usize) -> bool {
        self.jobs.iter().any(|j| j.slot == slot)
    }

    pub fn labels(&self) -> impl Iterator<Item = &str> {
        self.jobs.iter().map(|j| j.label.as_str())
    }

    pub fn clear(&mut self) {
        self.jobs.clear();
    }

    #[cfg(any(test, debug_assertions))]
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }
}

/// Everything that is being opened.
#[derive(Default)]
pub(super) struct Opening {
    tracks: Queue<Receiver<TrackResult>, TrackResult>,
    /// The project being read: its file and the result.
    project: Option<(PathBuf, Receiver<Result<ProjectLoad, String>>)>,
    /// Files looked at for a project file, in the order they came.
    classify: VecDeque<(String, Receiver<Classified>)>,
}

impl Opening {
    #[cfg(debug_assertions)]
    pub fn busy(&self) -> bool {
        !self.tracks.is_empty() || self.project.is_some() || !self.classify.is_empty()
    }

    fn text(&self) -> Option<String> {
        let project = self.project.as_ref().map(|(p, _)| file_label(p));
        let mut labels: Vec<&str> = self.classify.iter().map(|(l, _)| l.as_str()).collect();
        labels.extend(project.as_deref());
        labels.extend(self.tracks.labels());
        opening_text(&labels)
    }

    /// Forgets everything that is running or waiting (its late results are ignored).
    fn clear(&mut self) {
        self.tracks.clear();
        self.project = None;
        self.classify.clear();
    }
}

// ------------------------------------------------------------------------------------------------ the app side

impl PitchApp {
    /// The status line text while files open.
    pub(super) fn opening_text(&self) -> Option<String> {
        self.opening.text()
    }

    #[cfg(debug_assertions)]
    pub(super) fn opening_busy(&self) -> bool {
        self.opening.busy()
    }

    /// Forgets what is still opening (Close tracks).
    pub(super) fn opening_clear(&mut self) {
        self.opening.clear();
        self.picker = None;
    }

    /// Opens files that came in together (dropped, from the command line, handed over by the OS): a project, or
    /// up to two tracks.
    pub(super) fn open_files(&mut self, paths: Vec<PathBuf>, cmdline: bool) {
        if paths.is_empty() {
            return;
        }
        let label = paths.iter().take(2).map(|p| file_label(p)).collect::<Vec<_>>().join(", ");
        let rx = spawn_job(self.ctx.clone(), move || classify(paths, cmdline));
        self.opening.classify.push_back((label, rx));
    }

    /// Starts opening `path` as the track `slot`; `poll_opening` finishes it.
    pub(super) fn open_path(&mut self, slot: usize, path: PathBuf) {
        if let Some(dir) = path.parent() {
            self.cfg.last_dir = dir.to_string_lossy().into_owned();
        }
        let Some(tools) = self.tools.clone() else {
            self.error("ffmpeg was not found, so files cannot be opened.");
            return;
        };
        if self.picker.as_ref().is_some_and(|p| p.slot == slot) {
            self.picker = None;
        }
        let label = file_label(&path);
        let rx = spawn_job(self.ctx.clone(), move || probe_file(&tools, &path));
        self.opening.tracks.push(slot, label, rx);
    }

    /// Starts opening a project: both tracks with their stored streams, the stretch settings, the cuts and the
    /// position. What was still opening is replaced. Everything is checked first; on an error nothing is changed.
    pub(super) fn open_project(&mut self, list: &Path) {
        self.opening.tracks.clear();
        self.opening.classify.clear();
        self.picker = None;
        let (tools, path) = (self.tools.clone(), list.to_path_buf());
        let rx = spawn_job(self.ctx.clone(), move || load_project(tools, &path));
        self.opening.project = Some((list.to_path_buf(), rx));
    }

    /// Called every frame: applies what the background threads finished.
    pub(super) fn poll_opening(&mut self) {
        while let Some((_, rx)) = self.opening.classify.front() {
            match rx.try_recv() {
                Ok(c) => {
                    self.opening.classify.pop_front();
                    self.apply_classified(c);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.opening.classify.pop_front();
                }
            }
        }
        if let Some((list, rx)) = &self.opening.project {
            let result = match rx.try_recv() {
                Ok(r) => Some(r),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("open thread ended unexpectedly".to_owned())),
            };
            if let Some(result) = result {
                let list = list.clone();
                self.opening.project = None;
                match result.and_then(|load| self.apply_project(load)) {
                    Ok(()) => self.info(format!("Opened project {}", list.display())),
                    Err(e) => self.error(format!("{}: {e}", list.display())),
                }
            }
        }
        self.opening.tracks.poll(|rx| match rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("open thread ended unexpectedly".to_owned())),
        });
        // A project that is being read goes first, and the stream picker holds the files behind it.
        loop {
            let blocked = self.picker.is_some() || self.opening.project.is_some();
            let Some((slot, result)) = self.opening.tracks.next_ready(blocked) else { break };
            match result {
                Ok(p) if p.streams.len() == 1 => {
                    let stream = p.streams.into_iter().next().unwrap();
                    self.load_track(slot, p.path, p.id, stream);
                }
                Ok(p) => self.picker = Some(StreamPicker { slot, path: p.path, id: p.id, streams: p.streams, choice: 0 }),
                Err(e) => self.error(e),
            }
        }
    }

    fn apply_classified(&mut self, c: Classified) {
        if let Some(list) = c.project {
            self.open_project(&list);
            return;
        }
        let n = c.paths.len().min(2);
        let slots = if c.cmdline {
            (0..n).collect()
        } else {
            drop_slots(n, self.tracks[0].is_some() || self.opening.tracks.busy(0))
        };
        for (slot, path) in slots.into_iter().zip(c.paths) {
            self.open_path(slot, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Q = Queue<(), &'static str>;

    #[test]
    fn results_come_out_in_the_order_of_the_jobs() {
        let mut q = Q::default();
        let a = q.push(0, "a", ());
        let b = q.push(1, "b", ());
        // The second is done first: it waits for the first.
        assert!(q.deliver(b, "B"));
        assert_eq!(q.next_ready(false), None);
        assert!(q.deliver(a, "A"));
        assert_eq!(q.next_ready(false), Some((0, "A")));
        assert_eq!(q.next_ready(false), Some((1, "B")));
        assert_eq!(q.next_ready(false), None);
        assert!(q.is_empty());
    }

    #[test]
    fn a_blocked_queue_holds_its_results() {
        let mut q = Q::default();
        let a = q.push(0, "a", ());
        let b = q.push(1, "b", ());
        q.deliver(a, "A");
        q.deliver(b, "B");
        // The stream picker of the first file is open: the next waits for it.
        assert_eq!(q.next_ready(true), None);
        assert!(q.busy(0) && q.busy(1));
        assert_eq!(q.next_ready(false), Some((0, "A")));
        assert_eq!(q.next_ready(false), Some((1, "B")));
    }

    #[test]
    fn a_new_open_for_the_slot_replaces_the_old_and_its_late_result_is_ignored() {
        let mut q = Q::default();
        let old = q.push(0, "old", ());
        let other = q.push(1, "other", ());
        let new = q.push(0, "new", ());
        assert_eq!(q.labels().collect::<Vec<_>>(), ["other", "new"]);
        assert!(!q.deliver(old, "OLD"));
        assert!(q.deliver(other, "O"));
        assert!(q.deliver(new, "N"));
        assert_eq!(q.next_ready(false), Some((1, "O")));
        assert_eq!(q.next_ready(false), Some((0, "N")));
        // A result that was already waiting is replaced as well.
        let a = q.push(0, "a", ());
        q.deliver(a, "A");
        q.push(0, "again", ());
        assert_eq!(q.next_ready(false), None);
        assert!(!q.deliver(a, "A2"));
    }

    #[test]
    fn clearing_ignores_late_results() {
        let mut q = Q::default();
        let a = q.push(0, "a", ());
        let b = q.push(1, "b", ());
        q.clear();
        assert!(!q.deliver(a, "A") && !q.deliver(b, "B"));
        assert!(q.is_empty() && !q.busy(0) && !q.busy(1));
        assert_eq!(q.next_ready(false), None);
        // Delivering twice keeps the first.
        let c = q.push(0, "c", ());
        assert!(q.deliver(c, "C") && !q.deliver(c, "C2"));
        assert_eq!(q.next_ready(false), Some((0, "C")));
    }

    #[test]
    fn polling_asks_only_for_missing_results() {
        let mut q: Queue<u32, u32> = Queue::default();
        q.push(0, "a", 10);
        q.push(1, "b", 20);
        q.poll(|p| (*p == 20).then_some(*p + 1));
        assert_eq!(q.next_ready(false), None);
        let mut asked = Vec::new();
        q.poll(|p| {
            asked.push(*p);
            Some(*p + 1)
        });
        assert_eq!(asked, [10]);
        assert_eq!(q.next_ready(false), Some((0, 11)));
        assert_eq!(q.next_ready(false), Some((1, 21)));
    }

    #[test]
    fn dropped_files_go_to_the_empty_original_first() {
        assert_eq!(drop_slots(2, false), [0, 1]);
        assert_eq!(drop_slots(2, true), [0, 1]);
        assert_eq!(drop_slots(1, false), [0]);
        assert_eq!(drop_slots(1, true), [1]);
    }

    #[test]
    fn status_text() {
        assert_eq!(opening_text(&[]), None);
        assert_eq!(opening_text(&["a.mkv"]).as_deref(), Some("Opening a.mkv..."));
        assert_eq!(opening_text(&["a.mkv", "b.wav"]).as_deref(), Some("Opening a.mkv, b.wav..."));
        assert_eq!(file_label(Path::new("/x/y/a.mkv")), "a.mkv");
    }

    #[test]
    fn the_opening_state_is_busy_until_cleared() {
        let mut o = Opening::default();
        assert!(!o.busy() && o.text().is_none());
        let (_tx, rx) = crossbeam_channel::bounded(1);
        o.tracks.push(0, "a.flac", rx);
        let (_ptx, prx) = crossbeam_channel::bounded(1);
        o.project = Some((PathBuf::from("/x/p.hdsync"), prx));
        assert!(o.busy());
        assert_eq!(o.text().as_deref(), Some("Opening p.hdsync, a.flac..."));
        o.clear();
        assert!(!o.busy());
    }

    #[test]
    fn identity_is_taken_once() {
        let dir = std::env::temp_dir().join(format!("hdsync-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a.bin");
        std::fs::write(&f, b"abc").unwrap();
        let id = FileId::of(&f);
        // The file changes later: the identity taken before does not.
        std::fs::write(&f, b"abcdef").unwrap();
        assert_ne!(id, FileId::of(&f));
        let again = id.clone();
        assert_eq!(id, again);
        // A missing file still has an identity (its own path).
        let _ = FileId::of(&dir.join("nope"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
