//! The project file: both tracks, the stretch settings and the exact edit, as `key=value` lines that
//! round-trip exactly (floats are written in their shortest exact form). The format is described in
//! `docs/project_file.md`. Cut lines have 6 fields: `u, in timeline, delay, action, (cross)fade, repeats`; the
//! `in timeline` field is for people and ignored when reading.
//!
//! Numbers other than `u` and `pos` are rounded to 1 ns. `action` is the join's real kind on the timeline: `repeat`,
//! `silence` or `original` for a gap, `overlap`, `joined` (the ends meet but audio between them was removed) or
//! `seamless` with fade 0.
//! `delay` is the offset of the segment before the cut minus the offset of the one after it, so the next
//! segment's offset is the previous one minus the delay (exact to about 1 ns per cut).
//! When audio was removed (a deleted segment) the file is version 2: every cut line has a 7th field `next segment`
//! (the `u` where the next segment starts, equal to the first field for an ordinary cut) and the keys `start` /
//! `end` give the `u` where the first segment starts / the last one ends. Older versions refuse such a file.
//! `fade` is the one length the action uses: silence's fade, original's crossfade, repeat's crossfade (older versions always wrote 0.005 and ignored the value when reading).
//! The last field, `repeats`, is the number of repeats of a `repeat` gap (1..=100, as limited by the gap; empty or
//! missing: 1) and empty for the other actions (older versions stored a per-gap fill level there, `dB`; it is ignored
//! when reading, and they open a repeat line as one repeat).

use crate::config::StretchMode;
use crate::export::FillDownmix;
use crate::i18n::{tr, trf};
use crate::cut::{self, Edit, GapFill, GapMode, OriginalFx};
use crate::pitch;
use std::path::{Path, PathBuf};

/// The project file extension and the default name's extension. The only place it is spelled out.
pub const PROJECT_EXT: &str = "hdsync";
/// First line of every project file written now: a link to the format documentation.
pub const FIRST_LINE: &str = "# .hdsync file documentation: https://github.com/pcrlnd/hdsync/blob/main/docs/project_file.md";
/// Start of the first line of a project file, whatever address follows.
const FIRST_LINE_PREFIX: &str = "# .hdsync file documentation:";

/// `<second track's name without extension>.<PROJECT_EXT>` in `dir`.
pub fn project_path_for(second: &Path, dir: &Path) -> PathBuf {
    let stem = second.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "second".into());
    dir.join(format!("{stem}.{PROJECT_EXT}"))
}
/// The version of a file without removed audio.
const VERSION: u32 = 1;
/// The version of a file with removed audio (7 fields per cut line, `start` / `end`).
const VERSION_REMOVED: u32 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// The original's file and audio stream index.
    pub original: Option<(PathBuf, usize)>,
    /// How the original is brought to the second track's channels (None: not chosen yet).
    pub original_downmix: Option<FillDownmix>,
    /// The second track's file and audio stream index.
    pub second: (PathBuf, usize),
    /// The external video file for the preview (it takes the place of the original's own video).
    pub video: Option<PathBuf>,
    pub stretch_mode: StretchMode,
    /// Frame-based editing was on (Untouched mode with an AC-3, E-AC-3, AAC or DTS second track): written only when true.
    pub frame_based: bool,
    /// Fills from the original were copied frame for frame (frame-based editing): written only when true.
    pub frame_copy_fills: bool,
    pub fps_in: String,
    pub fps_out: String,
    /// Position of the position line, seconds.
    pub pos: f64,
    pub edit: Edit,
}

fn mode_name(m: StretchMode) -> &'static str {
    match m {
        StretchMode::Resample => "resample",
        StretchMode::TimeStretch => "time-stretch",
        StretchMode::Untouched => "untouched",
    }
}

fn mode_from(s: &str) -> Option<StretchMode> {
    [StretchMode::Resample, StretchMode::TimeStretch, StretchMode::Untouched].into_iter().find(|m| mode_name(*m) == s)
}

/// `x` rounded to 1 ns (and never -0.0), so nudging noise does not show.
fn ns(x: f64) -> f64 {
    (x * 1e9).round() / 1e9 + 0.0
}

fn abs(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `e` seconds as `HH:MM:SS.mmms` (a leading `-` if negative).
fn timeline(e: f64) -> String {
    let ms = (e * 1000.0).round() as i64;
    let a = ms.abs();
    format!("{}{:02}:{:02}:{:02}.{:03}s", if ms < 0 { "-" } else { "" }, a / 3_600_000, a / 60_000 % 60, a / 1000 % 60, a % 1000)
}

/// The project file text.
pub fn write(p: &Project) -> String {
    let mut s = String::new();
    s += FIRST_LINE;
    s += "\n";
    let removed = p.edit.has_removed();
    s += &format!("version={}\n", if removed { VERSION_REMOVED } else { VERSION });
    if let Some((path, stream)) = &p.original {
        s += &format!("original={}\noriginal_stream={stream}\n", abs(path).display());
    }
    if let Some(d) = p.original_downmix {
        s += &format!("original_downmix={}\n", if d == FillDownmix::Dolby { "dolby" } else { "ffmpeg" });
    }
    s += &format!("second={}\nsecond_stream={}\n", abs(&p.second.0).display(), p.second.1);
    if let Some(video) = &p.video {
        s += &format!("video={}\n", abs(video).display());
    }
    s += &format!("stretch_mode={}\n", mode_name(p.stretch_mode));
    if p.frame_based {
        s += "frame_based=1\n";
    }
    if p.frame_copy_fills {
        s += "frame_copy_fills=1\n";
    }
    s += &format!("fps_in={}\nfps_out={}\n", p.fps_in.trim(), p.fps_out.trim());
    s += &format!("pos={:?}\n", p.pos);
    s += &format!("offset={:?}\n", ns(p.edit.offsets[0]));
    if let Some(h) = p.edit.head {
        s += &format!("start={h:?}\n");
    }
    if let Some(t) = p.edit.tail {
        s += &format!("end={t:?}\n");
    }
    let fx = p.edit.original_fx.clamped();
    s += &format!("original_gain_db={:?}\noriginal_drc={}\n", fx.gain_db, if fx.drc { "on" } else { "off" });
    s += &format!("original_drc_threshold_db={:?}\noriginal_drc_ratio={:?}\n", fx.threshold_db, fx.ratio);
    s += &format!("original_drc_knee_db={:?}\noriginal_drc_attack_ms={:?}\n", fx.knee_db, fx.attack_ms);
    s += &format!("original_drc_release_ms={:?}\n", fx.release_ms);
    if p.edit.pitch_cents != 0.0 {
        s += &format!("pitch_cents={:?}\n", pitch::clamp_cents(p.edit.pitch_cents));
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    for (i, c) in p.edit.cuts.iter().enumerate() {
        let g = p.edit.gaps.get(i).copied().unwrap_or_default();
        let shift = p.edit.offsets[i] - p.edit.offsets[i + 1];
        let resume = p.edit.resume[i];
        // The join on the timeline: the gap (> 0) or overlap (< 0) is the removed audio plus the delay.
        let d = (resume - c) + shift;
        let (shift, mode, fade, level) = if d.abs() <= cut::SAME || ns(d) == 0.0 {
            if resume > *c {
                // The ends meet exactly: the delay is the removed length (negative), so reading gives the same join.
                (c - resume, "joined", "0".to_owned(), String::new())
            } else {
                (0.0, "seamless", "0".to_owned(), String::new())
            }
        } else if d < 0.0 {
            (ns(shift), "overlap", "0".to_owned(), String::new())
        } else {
            match g.mode {
                GapMode::Silence => (ns(shift), g.mode.label(), format!("{:?}", g.fade), String::new()),
                GapMode::Original => (ns(shift), g.mode.label(), format!("{:?}", g.crossfade), String::new()),
                GapMode::Repeat => {
                    let used = g.repeats.clamp(1, cut::MAX_REPEATS).min(p.edit.max_repeats(i, &g)).max(1);
                    (ns(shift), g.mode.label(), format!("{:?}", g.repeat_crossfade), used.to_string())
                }
            }
        };
        let mut row = vec![format!("{c:?}"), timeline(c - p.edit.offsets[i]), format!("{shift:?}"), mode.to_owned(), fade, level];
        if removed {
            row.push(format!("{resume:?}"));
        }
        rows.push(row);
    }
    let mut labels = vec!["pos (input)", "in timeline,", "delay,", "action,", "(cross)fade,", "repeats"];
    if removed {
        labels = vec!["pos (input)", "in timeline,", "delay,", "action,", "(cross)fade,", "repeats,", "next segment"];
    }
    // Column widths including the comma; the first label has no comma in the header.
    let mut w: Vec<usize> = labels.iter().map(|l| l.len()).collect();
    for r in &rows {
        for i in 0..4 {
            w[i] = w[i].max(r[i].len() + 1);
        }
    }
    let line = |prefix: &str, f: &[&str], comma: bool| {
        let mut l = prefix.to_owned();
        for i in 0..f.len() - 1 {
            let cell = if comma { format!("{},", f[i]) } else { f[i].to_owned() };
            // The columns after the action are not padded.
            l += &format!("{:<width$} ", cell, width = if i < 4 { w[i] } else { 0 });
        }
        l += f[f.len() - 1];
        l.trim_end().to_owned() + "\n"
    };
    s += &line("#   ", &labels, false);
    for r in &rows {
        let cells: Vec<&str> = r.iter().map(String::as_str).collect();
        s += &line("cut=", &cells, true);
    }
    s
}

/// Whether `text` starts like a project file.
pub fn is_project_text(text: &str) -> bool {
    let t = text.trim_start_matches('\u{feff}');
    t.starts_with(FIRST_LINE_PREFIX)
}

/// Whether the file at `path` is an hdsync project file (only its first bytes are read).
pub fn is_project(path: &Path) -> bool {
    use std::io::Read;
    let mut buf = [0u8; 256];
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let n = f.read(&mut buf).unwrap_or(0);
    is_project_text(&String::from_utf8_lossy(&buf[..n]))
}

fn num<T: std::str::FromStr>(key: &str, v: &str) -> Result<T, String> {
    v.trim().parse().map_err(|_| trf!("invalid value for {key}: {value}", key, value = v))
}

pub fn parse(text: &str) -> Result<Project, String> {
    if !is_project_text(text) {
        return Err(tr("this is not an hdsync project file").into());
    }
    let mut version = None;
    let (mut original, mut original_stream) = (None, 0usize);
    let mut original_downmix = None;
    let (mut second, mut second_stream) = (None, 0usize);
    let mut video = None;
    let (mut mode, mut fps_in, mut fps_out) = (None, None, None);
    let mut pos = 0.0f64;
    let mut cut_lines: Vec<&str> = Vec::new();
    let mut offsets = Vec::new();
    let (mut start, mut end) = (None, None);
    let mut fx = OriginalFx::default();
    let mut pitch_cents = 0.0;
    let mut frame_based = false;
    let mut frame_copy_fills = false;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, v)) = line.split_once('=') else { continue };
        match key.trim() {
            "version" => version = Some(num::<u32>("version", v)?),
            "original" => original = Some(PathBuf::from(v)),
            "original_stream" => original_stream = num("original_stream", v)?,
            "original_downmix" => {
                original_downmix = Some(match v.trim() {
                    "ffmpeg" => FillDownmix::Ffmpeg,
                    "dolby" => FillDownmix::Dolby,
                    _ => return Err(trf!("invalid value for {key}: {value}", key = "original_downmix", value = v)),
                })
            }
            "second" => second = Some(PathBuf::from(v)),
            "second_stream" => second_stream = num("second_stream", v)?,
            "video" => video = Some(PathBuf::from(v)),
            "stretch_mode" => mode = Some(mode_from(v.trim()).ok_or_else(|| trf!("unknown stretch mode: {mode}", mode = v))?),
            "frame_based" => frame_based = v.trim() == "1",
            "frame_copy_fills" => frame_copy_fills = v.trim() == "1",
            "fps_in" => fps_in = Some(v.trim().to_owned()),
            "fps_out" => fps_out = Some(v.trim().to_owned()),
            "pos" => pos = num("pos", v)?,
            "cut" => cut_lines.push(v),
            "offset" => offsets.push(num::<f64>("offset", v)?),
            "start" => start = Some(num::<f64>("start", v)?),
            "end" => end = Some(num::<f64>("end", v)?),
            "pitch_cents" => pitch_cents = num("pitch_cents", v)?,
            "original_gain_db" => fx.gain_db = num("original_gain_db", v)?,
            "original_drc" => {
                fx.drc = match v.trim() {
                    "on" => true,
                    "off" => false,
                    _ => return Err(trf!("invalid value for {key}: {value}", key = "original_drc", value = v)),
                }
            }
            "original_drc_threshold_db" => fx.threshold_db = num("original_drc_threshold_db", v)?,
            "original_drc_ratio" => fx.ratio = num("original_drc_ratio", v)?,
            "original_drc_knee_db" => fx.knee_db = num("original_drc_knee_db", v)?,
            "original_drc_attack_ms" => fx.attack_ms = num("original_drc_attack_ms", v)?,
            "original_drc_release_ms" => fx.release_ms = num("original_drc_release_ms", v)?,
            _ => {}
        }
    }
    let version = match version {
        Some(v @ (VERSION | VERSION_REMOVED)) => v,
        Some(v) => return Err(trf!("unsupported project version {version}", version = v)),
        None => return Err(tr("the project has no version").into()),
    };
    let fields = if version == VERSION_REMOVED { 7 } else { 6 };
    // Version 1 has nothing removed.
    let (start, end) = if version == VERSION_REMOVED { (start, end) } else { (None, None) };
    let second = second.ok_or(tr("the project has no second track"))?;
    let (mut cuts, mut gaps, mut shifts, mut resume) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for v in cut_lines {
        let f: Vec<&str> = v.split(',').map(str::trim).collect();
        if f.len() != fields {
            return Err(trf!("invalid cut line (expected {fields} fields): cut={value}", fields, value = v));
        }
        // f[1], the position in the timeline, is only for people
        let name = f[3];
        let plain = matches!(name, "overlap" | "seamless" | "joined"); // the delay says which
        cuts.push(num::<f64>("cut", f[0])?);
        shifts.push(num::<f64>("cut", f[2])?);
        resume.push(if fields == 7 { num::<f64>("cut", f[6])? } else { *cuts.last().unwrap() });
        if plain {
            gaps.push(GapFill::default());
            continue;
        }
        let m = [GapMode::Repeat, GapMode::Silence, GapMode::Original]
            .into_iter()
            .find(|m| m.label() == name)
            .ok_or_else(|| trf!("unknown gap mode: {name}", name))?;
        let mut g = GapFill { mode: m, ..GapFill::default() };
        let fade: f64 = num("cut", f[4])?;
        match m {
            GapMode::Silence => g.fade = fade,
            GapMode::Original => {
                g.crossfade = fade;
            }
            GapMode::Repeat => {
                g.repeat_crossfade = fade;
                if !f[5].is_empty() {
                    // Older versions wrote nothing here; anything else must be a whole number.
                    let n: i64 = num("cut", f[5])?;
                    g.repeats = n.clamp(1, cut::MAX_REPEATS as i64) as u32;
                }
            }
        }
        gaps.push(g);
    }
    if offsets.len() != 1 {
        return Err(trf!("the project has {count} segment offsets, expected 1", count = offsets.len()));
    }
    for sh in shifts {
        let last = *offsets.last().unwrap();
        offsets.push(last - sh);
    }
    if cuts.iter().chain(&resume).chain(&offsets).any(|x| !x.is_finite()) || cuts.windows(2).any(|w| w[0] >= w[1]) {
        return Err(tr("the cut positions are not valid").into());
    }
    // `cuts[j] <= resume[j] < cuts[j + 1]`, `start < first end`, `last start < end`.
    let ordered = resume.iter().zip(&cuts).all(|(r, c)| r >= c)
        && resume.iter().zip(cuts.iter().skip(1)).all(|(r, c)| r < c);
    if !ordered {
        return Err(tr("the cut positions are not valid").into());
    }
    let first_end = cuts.first().copied().or(end);
    let last_start = resume.last().copied().or(start);
    let bounds_ok = [start, end].iter().flatten().all(|x| x.is_finite())
        && start.zip(first_end).is_none_or(|(a, b)| a < b)
        && end.zip(last_start).is_none_or(|(b, a)| a < b);
    if !bounds_ok {
        return Err(tr("the start or end position is not valid").into());
    }
    if !pos.is_finite() {
        pos = 0.0;
    }
    Ok(Project {
        original: original.map(|p| (p, original_stream)),
        original_downmix,
        second: (second, second_stream),
        video,
        stretch_mode: mode.ok_or(tr("the project has no stretch mode"))?,
        frame_based,
        frame_copy_fills,
        fps_in: fps_in.ok_or(tr("the project has no input frame rate"))?,
        fps_out: fps_out.ok_or(tr("the project has no output frame rate"))?,
        pos,
        edit: Edit { cuts, resume, head: start, tail: end, offsets, gaps, original_fx: fx.clamped(), pitch_cents: pitch::clamp_cents(pitch_cents) },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Project {
        let gaps = vec![
            GapFill { mode: GapMode::Silence, fade: 0.1 + 0.2, crossfade: 1.0 / 3.0, repeat_crossfade: 0.7, repeats: 1 },
            GapFill { mode: GapMode::Original, fade: 0.005, crossfade: 0.2, repeat_crossfade: 0.7, repeats: 1 },
            GapFill { mode: GapMode::Repeat, fade: 0.5, crossfade: 2.0, repeat_crossfade: 0.1 + 0.2, repeats: 3 },
        ];
        Project {
            original: Some((std::env::temp_dir().join("a b.mkv"), 2)),
            original_downmix: Some(FillDownmix::Dolby),
            second: (std::env::temp_dir().join("b.ac3"), 1),
            video: Some(std::env::temp_dir().join("v w.mkv")),
            stretch_mode: StretchMode::TimeStretch,
            frame_based: false,
            frame_copy_fills: false,
            fps_in: "25".into(),
            fps_out: "24000/1001".into(),
            pos: 123.456789012345,
            edit: Edit {
                cuts: vec![2.0, 5.0 / 3.0 + 4.0, 9.123456789], resume: vec![2.0, 5.0 / 3.0 + 4.0, 9.123456789], head: None, tail: None, offsets: vec![-0.1, 0.25 / 3.0, 1e-9, -2.5],
                gaps,
                original_fx: OriginalFx { gain_db: -3.5, drc: true, threshold_db: -30.25, ratio: 4.5, knee_db: 0.0, attack_ms: 0.5, release_ms: 750.0 },
                pitch_cents: -71.66666666666667,
            },
        }
    }

    #[test]
    fn round_trips_exactly() {
        let mut p = sample();
        let text = write(&p);
        let mut q = parse(&text).unwrap();
        assert_eq!(q.edit.offsets.len(), p.edit.offsets.len());
        for (i, (a, b)) in q.edit.offsets.iter().zip(&p.edit.offsets).enumerate() {
            assert!((a - b).abs() <= 1e-9 * (i + 1) as f64, "{a} vs {b}");
        }
        q.edit.offsets = p.edit.offsets.clone();
        let q_cuts_ok = q.edit.cuts == p.edit.cuts;
        assert!(q_cuts_ok);
        // only the fields the mode uses survive; the rest is default
        let d = GapFill::default();
        p.edit.gaps = vec![
            d, // the first join is an overlap
            GapFill { mode: GapMode::Original, crossfade: 0.2, ..d },
            GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.1 + 0.2, repeats: 3, ..d },
        ];
        assert_eq!(q, p);
        // a seamless join writes shift 0.0 and reads back as exactly equal offsets
        let mut seamless = sample();
        seamless.edit.offsets = vec![0.3, 0.3, 0.3, 0.3];
        let w = write(&seamless);
        assert!(w.contains("cut=5.666666666666667, 00:00:05.367s, 0.0,   seamless, 0,\n"), "{w}");
        assert_eq!(parse(&w).unwrap().edit.offsets, [0.3, 0.3, 0.3, 0.3][..]);
        let mut no_original = sample();
        no_original.original = None;
        no_original.edit = Edit::new(0.5);
        let text = write(&no_original);
        assert_eq!(parse(&text).unwrap(), no_original);
    }

    #[test]
    fn the_external_video_is_written_only_when_set_and_old_projects_have_none() {
        let p = sample();
        let text = write(&p);
        let line = format!("video={}\n", abs(p.video.as_ref().unwrap()).display());
        assert!(text.contains(&line), "{text}");
        assert_eq!(parse(&text).unwrap().video, p.video);
        let without = Project { video: None, ..p };
        let text = write(&without);
        assert!(!text.contains("video="), "{text}");
        assert_eq!(parse(&text).unwrap().video, None);
        assert_eq!(parse(EXAMPLE).unwrap().video, None);
    }

    #[test]
    fn writes_the_real_join_kind() {
        let gap = GapFill { mode: GapMode::Silence, fade: 0.02, ..GapFill::default() };
        let mut p = sample();
        p.edit = Edit {
            cuts: vec![2.009309540390968, 2.50930953875184, 4.0, 5.0],
            resume: vec![2.009309540390968, 2.50930953875184, 4.0, 5.0],
            head: None,
            tail: None,
            offsets: vec![0.1, 0.1 - 0.5000000000000002, 0.1 - 0.5000000000000002 + 0.09999999999999887, 0.0, 0.0],
            gaps: vec![gap; 4],
            original_fx: OriginalFx::default(),
            pitch_cents: 0.0,
        };
        p.edit.offsets[3] = p.edit.offsets[2] - 1e-10;
        p.edit.offsets[4] = p.edit.offsets[3] + 0.3;
        let w = write(&p);
        let cuts: Vec<Vec<&str>> = w.lines().filter(|l| l.starts_with("cut=")).map(|l| l[4..].split(',').map(str::trim).collect()).collect();
        let pick = |i: usize| [cuts[i][0], cuts[i][2], cuts[i][3], cuts[i][4]];
        assert_eq!(pick(0), ["2.009309540390968", "0.5", "silence", "0.02"], "{w}");
        assert_eq!(pick(1), ["2.50930953875184", "-0.1", "overlap", "0"], "{w}");
        assert_eq!(pick(2), ["4.0", "0.0", "seamless", "0"], "{w}");
        assert_eq!(pick(3), ["5.0", "-0.3", "overlap", "0"], "{w}");
        let q = parse(&w).unwrap();
        for (i, (a, b)) in q.edit.offsets.iter().zip(&p.edit.offsets).enumerate() {
            assert!((a - b).abs() <= 1e-9 * (i + 1) as f64, "{a} vs {b}");
        }
        assert_eq!(q.edit.gaps, vec![gap, GapFill::default(), GapFill::default(), GapFill::default()]);
        let bad = w.replace("overlap", "bogus");
        assert!(parse(&bad).unwrap_err().contains("unknown gap mode"));
    }

    #[test]
    fn ignores_unknown_keys_and_rejects_other_files() {
        let text = write(&sample()).replace("version=1", "future=1\nversion=1").replace('\n', "\r\n");
        let q = parse(&text).unwrap();
        assert_eq!((&q.edit.cuts, &q.second), (&sample().edit.cuts, &sample().second));
        assert!(parse("hello\nversion=1\n").unwrap_err().contains("not an hdsync project file"));
        let bad = write(&sample()).replace("offset=-0.1\n", "");
        assert!(parse(&bad).is_err());
        let too_new = write(&sample()).replace("version=1", "version=3");
        assert!(parse(&too_new).unwrap_err().contains("unsupported project version 3"));
    }

    fn example() -> Project {
        Project {
            original: Some((PathBuf::from("X:\\code\\hdsync\\test\\eng.ec3"), 0)),
            original_downmix: None,
            second: (PathBuf::from("X:\\code\\hdsync\\test\\hun_pal_tempo.wav"), 0),
            video: None,
            stretch_mode: StretchMode::Resample,
            frame_based: false,
            frame_copy_fills: false,
            fps_in: "25".into(),
            fps_out: "24000/1001".into(),
            pos: 3.0000000228732824,
            edit: Edit {
                cuts: vec![2.0012500096857555, 3.5037500228732825],
                resume: vec![2.0012500096857555, 3.5037500228732825],
                head: None,
                tail: None,
                offsets: vec![0.0, -0.5, -0.99625],
                gaps: vec![GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.005, ..GapFill::default() }; 2],
                original_fx: OriginalFx::default(),
                pitch_cents: 0.0,
            },
        }
    }

    const EXAMPLE: &str = "# .hdsync file documentation: https://github.com/pcrlnd/hdsync/blob/main/docs/project_file.md
version=1
original=X:\\code\\hdsync\\test\\eng.ec3
original_stream=0
second=X:\\code\\hdsync\\test\\hun_pal_tempo.wav
second_stream=0
stretch_mode=resample
fps_in=25
fps_out=24000/1001
pos=3.0000000228732824
offset=0.0
original_gain_db=0.0
original_drc=off
original_drc_threshold_db=-24.0
original_drc_ratio=3.0
original_drc_knee_db=6.0
original_drc_attack_ms=10.0
original_drc_release_ms=200.0
#   pos (input)         in timeline,   delay,   action, (cross)fade, repeats
cut=2.0012500096857555, 00:00:02.001s, 0.5,     repeat, 0.005, 1
cut=3.5037500228732825, 00:00:04.004s, 0.49625, repeat, 0.005, 1
";

    #[test]
    fn frame_based_round_trips_and_older_files_have_it_off() {
        let off = example();
        let text = write(&off);
        assert!(!text.contains("frame_based"), "{text}");
        assert!(!parse(&text).unwrap().frame_based);
        let on = Project { frame_based: true, ..off.clone() };
        let text_on = write(&on);
        assert!(text_on.contains("stretch_mode=resample\nframe_based=1\nfps_in=25\n"), "{text_on}");
        // The rest is read back as without the key (the example's paths and offsets are not exactly representable).
        let plain = parse(&text).unwrap();
        assert_eq!(parse(&text_on).unwrap(), Project { frame_based: true, ..plain.clone() });
        assert_eq!(parse(&text_on.replace("frame_based=1", "frame_based=0")).unwrap(), plain);
    }

    #[test]
    fn frame_copy_fills_round_trips_and_older_files_have_it_off() {
        let off = example();
        let text = write(&off);
        assert!(!text.contains("frame_copy_fills"), "{text}");
        assert!(!parse(&text).unwrap().frame_copy_fills);
        let on = Project { frame_based: true, frame_copy_fills: true, ..off.clone() };
        let text_on = write(&on);
        assert!(text_on.contains("frame_based=1\nframe_copy_fills=1\nfps_in=25\n"), "{text_on}");
        let plain = parse(&text).unwrap();
        assert_eq!(parse(&text_on).unwrap(), Project { frame_based: true, frame_copy_fills: true, ..plain.clone() });
        assert_eq!(parse(&text_on.replace("frame_copy_fills=1", "frame_copy_fills=0")).unwrap(), Project { frame_based: true, ..plain.clone() });
    }

    #[test]
    fn writes_the_example_exactly() {
        // the path lines depend on the platform's absolute paths, so off Windows only the rest is compared
        let w = write(&example());
        if cfg!(windows) {
            assert_eq!(w, EXAMPLE);
        } else {
            let tail = |t: &str| t.lines().skip(9).map(str::to_owned).collect::<Vec<_>>();
            assert_eq!(tail(&w), tail(EXAMPLE));
            assert_eq!(w.lines().next(), EXAMPLE.lines().next());
        }
        // parses back (the timeline field is ignored)
        let q = parse(EXAMPLE).unwrap();
        assert_eq!(q.edit.cuts, example().edit.cuts);
        assert_eq!(q.edit.gaps, example().edit.gaps);
        assert!(q.edit.offsets.iter().zip(&example().edit.offsets).all(|(a, b)| (a - b).abs() < 1e-12));
        assert_eq!((q.pos, q.fps_out.as_str()), (3.0000000228732824, "24000/1001"));
    }

    #[test]
    fn repeat_crossfade_round_trips_and_old_lines_keep_5_ms() {
        let q = parse(&EXAMPLE.replace("0.5,     repeat, 0.005, 1", "0.5,     repeat, 0.02, 1")).unwrap();
        assert_eq!(q.edit.gaps[0].repeat_crossfade, 0.02);
        assert_eq!(q.edit.gaps[1].repeat_crossfade, 0.005);
        assert!(write(&q).contains("repeat, 0.02, 1\n"));
        let mut p = example();
        p.edit.gaps[1].repeat_crossfade = 0.0;
        assert_eq!(parse(&write(&p)).unwrap().edit.gaps[1].repeat_crossfade, 0.0);
    }

    #[test]
    fn repeats_round_trip_and_old_lines_have_one() {
        // The number is written for repeat lines, always.
        assert!(write(&example()).contains("repeat, 0.005, 1\n"));
        let three = EXAMPLE.replace("0.5,     repeat, 0.005, 1", "0.5,     repeat, 0.005, 3");
        let q = parse(&three).unwrap();
        assert_eq!((q.edit.gaps[0].repeats, q.edit.gaps[1].repeats), (3, 1));
        assert!(write(&q).contains("repeat, 0.005, 3\n"));
        // No number (older versions): one repeat; also with trailing spaces.
        for old in ["0.5,     repeat, 0.005,", "0.5,     repeat, 0.005,   "] {
            let q = parse(&EXAMPLE.replace("0.5,     repeat, 0.005, 1", old)).unwrap();
            assert_eq!(q.edit.gaps[0].repeats, 1);
        }
        // Clamped to 1..=100; not a number: an error.
        let with = |n: &str| parse(&EXAMPLE.replace("0.5,     repeat, 0.005, 1", &format!("0.5,     repeat, 0.005, {n}")));
        assert_eq!(with("0").unwrap().edit.gaps[0].repeats, 1);
        assert_eq!(with("-4").unwrap().edit.gaps[0].repeats, 1);
        assert_eq!(with("100000").unwrap().edit.gaps[0].repeats, 100);
        assert!(with("two").unwrap_err().contains("invalid value for cut"));
        assert!(with("2.5").is_err());
        // Other actions ignore the field.
        let q = parse(&EXAMPLE.replace("0.5,     repeat, 0.005, 1", "0.5,     silence, 0.01, 4")).unwrap();
        assert_eq!(q.edit.gaps[0], GapFill { mode: GapMode::Silence, fade: 0.01, ..GapFill::default() });
        assert!(write(&q).contains("silence, 0.01,\n"));
        // The value written is the one limited for the gap: 0.5 s gap, 0.2 s crossfade -> (0.2 + 0.5 + 0.2) / 0.2 - 1 = 3.5.
        let mut p = example();
        p.edit.gaps[0] = GapFill { mode: GapMode::Repeat, repeat_crossfade: 0.2, repeats: 50, ..GapFill::default() };
        let w = write(&p);
        assert!(w.contains("repeat, 0.2, 3\n"), "{w}");
        assert_eq!(parse(&w).unwrap().edit.gaps[0].repeats, 3);
    }

    #[test]
    fn old_gap_level_is_ignored() {
        let old = EXAMPLE.replace("0.5,     repeat, 0.005, 1", "0.5,     original, 0.2, 7.5");
        let q = parse(&old).unwrap();
        assert_eq!(q.edit.gaps[0], GapFill { mode: GapMode::Original, crossfade: 0.2, ..GapFill::default() });
        assert!(write(&q).contains("original, 0.2,\n"));
    }

    #[test]
    fn original_fx_defaults_and_clamps() {
        // an older file without the keys loads with the defaults
        let old: String = EXAMPLE.lines().filter(|l| !l.starts_with("original_gain_db") && !l.starts_with("original_drc")).map(|l| format!("{l}\n")).collect();
        assert_eq!(parse(&old).unwrap().edit.original_fx, OriginalFx::default());
        let wild = EXAMPLE.replace("original_gain_db=0.0", "original_gain_db=99").replace("original_drc=off", "original_drc=on").replace("original_drc_ratio=3.0", "original_drc_ratio=0.2");
        let fx = parse(&wild).unwrap().edit.original_fx;
        assert_eq!((fx.gain_db, fx.drc, fx.ratio), (24.0, true, 1.0));
    }

    #[test]
    fn pitch_is_written_only_when_set_and_read_back() {
        // not written at 0, and a file without the key reads as 0
        assert!(!EXAMPLE.contains("pitch_cents"));
        assert!(!write(&example()).contains("pitch_cents"));
        assert_eq!(parse(EXAMPLE).unwrap().edit.pitch_cents, 0.0);
        // written and read back exactly
        let mut p = example();
        p.edit.pitch_cents = 38.123456789;
        let text = write(&p);
        assert!(text.contains("pitch_cents=38.123456789\n"), "{text}");
        assert_eq!(parse(&text).unwrap().edit.pitch_cents, 38.123456789);
        // outside the range it is clamped
        let wild = EXAMPLE.replace("offset=0.0\n", "offset=0.0\npitch_cents=5000\n");
        assert_eq!(parse(&wild).unwrap().edit.pitch_cents, 1200.0);
    }

    const OLD_HDSYNC_FIRST_LINE: &str = "# .hdsync file documentation: https://github.com/pcrlnd/hdsync/blob/main/project_file.md";

    #[test]
    fn parses_the_old_hdsync_address() {
        let old = EXAMPLE.replacen(FIRST_LINE, OLD_HDSYNC_FIRST_LINE, 1);
        assert!(old.starts_with("# .hdsync file documentation: https://github.com/pcrlnd/hdsync/blob/main/project_file.md\n"));
        assert!(is_project_text(&old));
        assert_eq!(parse(&old).unwrap().second, example().second);
    }

    #[test]
    fn written_text_starts_with_the_new_first_line() {
        assert!(FIRST_LINE.ends_with("/docs/project_file.md"));
        assert!(write(&example()).starts_with(&format!("{FIRST_LINE}\n")));
    }

    #[test]
    fn detects_project_text_and_rejects_five_field_cuts() {
        assert!(is_project_text(FIRST_LINE));
        assert!(is_project_text(EXAMPLE));
        assert!(!is_project_text("hello"));
        assert!(!is_project_text("# .project file documentation: x\n"));
        assert!(!is_project_text("# .other file documentation: x\n"));
        assert!(!is_project_text("# hdsync cut list\n"));
        let five = EXAMPLE.replace("cut=2.0012500096857555, 00:00:02.001s, ", "cut=2.0012500096857555, ");
        assert!(parse(&five).unwrap_err().contains("expected 6 fields"));
    }

    /// `example()` with its second segment deleted (no shift): the join is a gap of 1.5 s with removed audio.
    fn deleted() -> Project {
        let mut p = example();
        p.edit.cuts = vec![2.0012500096857555, 3.5037500228732825, 6.0];
        p.edit.resume = p.edit.cuts.clone();
        p.edit.offsets = vec![0.0, -0.5, -0.99625, -0.99625];
        p.edit.gaps = vec![p.edit.gaps[0]; 3];
        p.edit.delete_segment(2, true, 10.0).unwrap();
        p.edit.delete_segment(0, false, 10.0).unwrap();
        p
    }

    #[test]
    fn edits_without_deletions_are_version_1_with_six_fields() {
        // Cuts, gaps, overlaps and seamless joins: nothing removed, the file is what it always was.
        let w = write(&sample());
        assert!(w.contains("\nversion=1\n") && !w.contains("start=") && !w.contains("end=") && !w.contains("next segment"));
        for l in w.lines().filter(|l| l.starts_with("cut=")) {
            assert_eq!(l.split(',').count(), 6, "{l}");
        }
        assert!(!sample().edit.has_removed());
    }

    #[test]
    fn removed_audio_makes_a_version_2_file_that_round_trips() {
        let mut p = example();
        p.edit.cuts = vec![2.0, 3.5, 6.0];
        p.edit.resume = vec![2.0, 3.5, 6.0];
        p.edit.offsets = vec![0.0, -0.5, -0.5, -1.25];
        p.edit.gaps = vec![GapFill { mode: GapMode::Silence, fade: 0.02, ..GapFill::default() }; 3];
        // Delete segment 1 (2.0 .. 3.5) without shift: a gap; the last cut stays an ordinary cut.
        p.edit.delete_segment(1, false, 10.0).unwrap();
        assert_eq!((p.edit.cuts.clone(), p.edit.resume.clone()), (vec![2.0, 6.0], vec![3.5, 6.0]));
        let w = write(&p);
        assert!(w.contains("\nversion=2\n"), "{w}");
        let cuts: Vec<Vec<&str>> = w.lines().filter(|l| l.starts_with("cut=")).map(|l| l[4..].split(',').map(str::trim).collect()).collect();
        assert!(cuts.iter().all(|c| c.len() == 7), "{w}");
        assert_eq!(cuts.iter().map(|c| (c[0], c[6])).collect::<Vec<_>>(), vec![("2.0", "3.5"), ("6.0", "6.0")]);
        assert!(w.contains("next segment"), "{w}");
        let q = parse(&w).unwrap();
        assert_eq!((q.edit.cuts.clone(), q.edit.resume.clone(), q.edit.head, q.edit.tail), (p.edit.cuts.clone(), p.edit.resume.clone(), None, None));
        // Round trip to the model (offsets to 1 ns, gaps as written).
        assert_eq!(q.edit.join(0).kind, p.edit.join(0).kind);
        assert!(q.edit.offsets.iter().zip(&p.edit.offsets).all(|(a, b)| (a - b).abs() < 1e-8));
        assert_eq!(write(&q), w);
        // Head and tail.
        let mut p = deleted();
        p.edit.tail = Some(8.123456789012345);
        let w = write(&p);
        assert!(w.contains("\nversion=2\n") && w.contains("\nstart=") && w.contains(&format!("\nend={:?}\n", 8.123456789012345)), "{w}");
        let q = parse(&w).unwrap();
        assert_eq!((q.edit.head, q.edit.tail), (p.edit.head, p.edit.tail));
        assert_eq!(q.edit.resume, p.edit.resume);
        assert_eq!(write(&q), w);
    }

    #[test]
    fn joins_without_a_gap_but_with_removed_audio_are_written_as_joined() {
        // Delete the middle segment with shift: the ends meet.
        let mut p = example();
        p.edit.cuts = vec![2.0, 3.5, 6.0];
        p.edit.resume = p.edit.cuts.clone();
        p.edit.offsets = vec![0.0, 0.0, 0.0, 0.0];
        p.edit.gaps = vec![GapFill::default(); 3];
        p.edit.delete_segment(1, true, 10.0).unwrap();
        assert_eq!(p.edit.join(0).kind, cut::JoinKind::Joined);
        let w = write(&p);
        let cuts: Vec<Vec<&str>> = w.lines().filter(|l| l.starts_with("cut=")).map(|l| l[4..].split(',').map(str::trim).collect()).collect();
        assert_eq!((cuts[0][3], cuts[0][6]), ("joined", "3.5"), "{w}");
        assert_eq!(cuts[0][2], "-1.5", "the delay is the difference of the offsets");
        assert_eq!(cuts[1][3], "seamless");
        let q = parse(&w).unwrap();
        assert_eq!(q.edit.join(0).kind, cut::JoinKind::Joined);
        assert_eq!(q.edit.join(1).kind, cut::JoinKind::Seamless);
        assert_eq!(q.edit.resume, p.edit.resume);
        // A gap with removed audio is named by the real join kind, and an overlap too.
        let mut p = example();
        p.edit.cuts = vec![2.0, 3.5, 6.0];
        p.edit.resume = p.edit.cuts.clone();
        p.edit.offsets = vec![0.0, 0.0, 0.0, 0.0];
        p.edit.gaps = vec![GapFill { mode: GapMode::Original, crossfade: 0.3, ..GapFill::default() }; 3];
        p.edit.delete_segment(1, false, 10.0).unwrap();
        let w = write(&p);
        assert!(w.contains("original, 0.3, , 3.5\n"), "{w}");
        assert_eq!(parse(&w).unwrap().edit.join(0).kind, cut::JoinKind::Gap);
        p.edit.offsets[1] = 2.0;
        assert_eq!(p.edit.join(0).kind, cut::JoinKind::Overlap);
        let w = write(&p);
        assert!(w.contains("overlap,  0, , 3.5\n"), "{w}");
        assert_eq!(parse(&w).unwrap().edit.join(0).kind, cut::JoinKind::Overlap);
    }

    #[test]
    fn version_2_errors() {
        let w = write(&deleted());
        assert!(parse(&w).is_ok());
        // Older versions refuse the file because the version is unknown to them; this one needs 7 fields in it.
        assert!(parse(&w.replace("version=2", "version=3")).unwrap_err().contains("unsupported project version 3"));
        assert!(parse(&w.replace("version=2", "version=1")).unwrap_err().contains("expected 6 fields"));
        // A version 2 file with 6 fields.
        let six: String = w.lines().map(|l| if l.starts_with("cut=") { format!("{}\n", l.rsplit_once(',').unwrap().0) } else { format!("{l}\n") }).collect();
        assert!(parse(&six).unwrap_err().contains("expected 7 fields"), "{six}");
        let bad = |from: &str, to: &str| parse(&w.replace(from, to)).unwrap_err();
        let first = w.lines().find(|l| l.starts_with("cut=")).unwrap().to_owned();
        let cols: Vec<&str> = first[4..].split(',').collect();
        let last = cols[6].trim();
        // The next segment before the cut, not a number, equal to or after the next cut.
        assert!(bad(&format!(", {last}\n"), ", 0.5\n").contains("the cut positions are not valid"));
        assert!(bad(&format!(", {last}\n"), ", soon\n").contains("invalid value for cut"));
        assert!(bad(&format!(", {last}\n"), ", 1e999\n").contains("not valid"));
        assert!(bad("\nstart=", "\nstart=x").contains("invalid value for start"));
    }

    #[test]
    fn version_2_start_and_end_must_be_inside_the_cuts() {
        let mut p = deleted();
        p.edit.tail = Some(1000.0);
        let w = write(&p);
        assert!(parse(&w).is_ok());
        let head = p.edit.head.unwrap();
        let with = |start: f64, end: f64| {
            let t: String = w.lines().map(|l| if l.starts_with("start=") { format!("start={start:?}\n") } else if l.starts_with("end=") { format!("end={end:?}\n") } else { format!("{l}\n") }).collect();
            parse(&t)
        };
        assert!(with(head, 1000.0).is_ok());
        let first_end = p.edit.cuts[0];
        assert!(with(first_end, 1000.0).unwrap_err().contains("start or end"));
        assert!(with(first_end + 1.0, 1000.0).is_err());
        assert!(with(head, p.edit.resume[p.edit.resume.len() - 1]).unwrap_err().contains("start or end"));
        assert!(with(head, f64::NAN).is_err());
        // Without cuts: start < end.
        let mut one = example();
        one.edit = Edit::new(0.0);
        one.edit.head = Some(1.0);
        one.edit.tail = Some(2.0);
        assert!(parse(&write(&one)).is_ok());
        one.edit.tail = Some(1.0);
        assert!(parse(&write(&one)).unwrap_err().contains("start or end"));
        // A resume point before its cut or not before the next cut.
        let mut p = deleted();
        p.edit.resume[0] = p.edit.cuts[0] - 0.5;
        assert!(parse(&write(&p)).unwrap_err().contains("the cut positions are not valid"));
        let mut p = deleted();
        p.edit.cuts.push(100.0);
        p.edit.resume.push(100.0);
        p.edit.offsets.push(0.0);
        p.edit.gaps.push(GapFill::default());
        p.edit.resume[0] = 100.0;
        assert!(parse(&write(&p)).unwrap_err().contains("the cut positions are not valid"));
    }
}
