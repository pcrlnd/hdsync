//! The project file: both tracks, the stretch settings and the exact edit, as `key=value` lines that
//! round-trip exactly (floats are written in their shortest exact form). The format is described in
//! `docs/project_file.md`. Cut lines have 6 fields: `u, in timeline, delay, action, (cross)fade, dB`; the
//! `in timeline` field is for people and ignored when reading.
//!
//! Numbers other than `u` and `pos` are rounded to 1 ns. `action` is the join's real kind: `repeat`, `silence` or
//! `original` for a gap (delay > 0), `overlap` (delay < 0) or `seamless` (delay 0) with fade 0.
//! `delay` is the offset of the segment before the cut minus the offset of the one after it, so the next
//! segment's offset is the previous one minus the delay (exact to about 1 ns per cut).
//! `fade` is the one length the action uses: silence's fade, original's crossfade, repeat's fixed 5 ms; `dB`
//! is always empty (older versions stored a per-gap fill level there; it is ignored when reading).

use crate::config::StretchMode;
use crate::export::FillDownmix;
use crate::cut::{self, Edit, GapFill, GapMode, OriginalFx};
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
const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    /// The original's file and audio stream index.
    pub original: Option<(PathBuf, usize)>,
    /// How the original is brought to the second track's channels (None: not chosen yet).
    pub original_downmix: Option<FillDownmix>,
    /// The second track's file and audio stream index.
    pub second: (PathBuf, usize),
    pub stretch_mode: StretchMode,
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
    s += &format!("version={VERSION}\n");
    if let Some((path, stream)) = &p.original {
        s += &format!("original={}\noriginal_stream={stream}\n", abs(path).display());
    }
    if let Some(d) = p.original_downmix {
        s += &format!("original_downmix={}\n", if d == FillDownmix::Dolby { "dolby" } else { "ffmpeg" });
    }
    s += &format!("second={}\nsecond_stream={}\n", abs(&p.second.0).display(), p.second.1);
    s += &format!("stretch_mode={}\nfps_in={}\nfps_out={}\n", mode_name(p.stretch_mode), p.fps_in.trim(), p.fps_out.trim());
    s += &format!("pos={:?}\n", p.pos);
    s += &format!("offset={:?}\n", ns(p.edit.offsets[0]));
    let fx = p.edit.original_fx.clamped();
    s += &format!("original_gain_db={:?}\noriginal_drc={}\n", fx.gain_db, if fx.drc { "on" } else { "off" });
    s += &format!("original_drc_threshold_db={:?}\noriginal_drc_ratio={:?}\n", fx.threshold_db, fx.ratio);
    s += &format!("original_drc_knee_db={:?}\noriginal_drc_attack_ms={:?}\n", fx.knee_db, fx.attack_ms);
    s += &format!("original_drc_release_ms={:?}\n", fx.release_ms);
    let mut rows: Vec<[String; 6]> = Vec::new();
    for (i, c) in p.edit.cuts.iter().enumerate() {
        let g = p.edit.gaps.get(i).copied().unwrap_or_default();
        let shift = p.edit.offsets[i] - p.edit.offsets[i + 1];
        let (shift, mode, fade, level) = if shift.abs() <= cut::SAME || ns(shift) == 0.0 {
            (0.0, "seamless", "0".to_owned(), String::new())
        } else if shift < 0.0 {
            (ns(shift), "overlap", "0".to_owned(), String::new())
        } else {
            match g.mode {
                GapMode::Silence => (ns(shift), g.mode.label(), format!("{:?}", g.fade), String::new()),
                GapMode::Original => (ns(shift), g.mode.label(), format!("{:?}", g.crossfade), String::new()),
                GapMode::Repeat => (ns(shift), g.mode.label(), format!("{:?}", cut::FADE), String::new()),
            }
        };
        rows.push([format!("{c:?}"), timeline(c - p.edit.offsets[i]), format!("{shift:?}"), mode.to_owned(), fade, level]);
    }
    let labels = ["pos (input)", "in timeline,", "delay,", "action,", "(cross)fade,", "dB"];
    // Column widths including the comma; the first label has no comma in the header.
    let mut w: Vec<usize> = labels.iter().map(|l| l.len()).collect();
    for r in &rows {
        for i in 0..5 {
            w[i] = w[i].max(r[i].len() + 1);
        }
    }
    let line = |prefix: &str, f: [&str; 6], comma: bool| {
        let mut l = prefix.to_owned();
        for i in 0..5 {
            let cell = if comma { format!("{},", f[i]) } else { f[i].to_owned() };
            l += &format!("{:<width$} ", cell, width = w[i]);
        }
        l += f[5];
        l.trim_end().to_owned() + "\n"
    };
    s += &line("#   ", labels, false);
    for r in &rows {
        s += &line("cut=", [&r[0], &r[1], &r[2], &r[3], &r[4], &r[5]], true);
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
    v.trim().parse().map_err(|_| format!("invalid value for {key}: {v}"))
}

pub fn parse(text: &str) -> Result<Project, String> {
    if !is_project_text(text) {
        return Err("this is not an hdsync project file".into());
    }
    let mut version = None;
    let (mut original, mut original_stream) = (None, 0usize);
    let mut original_downmix = None;
    let (mut second, mut second_stream) = (None, 0usize);
    let (mut mode, mut fps_in, mut fps_out) = (None, None, None);
    let mut pos = 0.0f64;
    let mut cut_lines: Vec<&str> = Vec::new();
    let mut offsets = Vec::new();
    let mut fx = OriginalFx::default();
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
                    _ => return Err(format!("invalid value for original_downmix: {v}")),
                })
            }
            "second" => second = Some(PathBuf::from(v)),
            "second_stream" => second_stream = num("second_stream", v)?,
            "stretch_mode" => mode = Some(mode_from(v.trim()).ok_or_else(|| format!("unknown stretch mode: {v}"))?),
            "fps_in" => fps_in = Some(v.trim().to_owned()),
            "fps_out" => fps_out = Some(v.trim().to_owned()),
            "pos" => pos = num("pos", v)?,
            "cut" => cut_lines.push(v),
            "offset" => offsets.push(num::<f64>("offset", v)?),
            "original_gain_db" => fx.gain_db = num("original_gain_db", v)?,
            "original_drc" => {
                fx.drc = match v.trim() {
                    "on" => true,
                    "off" => false,
                    _ => return Err(format!("invalid value for original_drc: {v}")),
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
    match version {
        Some(VERSION) => {}
        Some(v) => return Err(format!("unsupported project version {v}")),
        None => return Err("the project has no version".into()),
    }
    let second = second.ok_or("the project has no second track")?;
    let (mut cuts, mut gaps, mut shifts) = (Vec::new(), Vec::new(), Vec::new());
    for v in cut_lines {
        let f: Vec<&str> = v.split(',').map(str::trim).collect();
        if f.len() != 6 {
            return Err(format!("invalid cut line (expected 6 fields): cut={v}"));
        }
        // f[1], the position in the timeline, is only for people
        let name = f[3];
        let plain = name == "overlap" || name == "seamless"; // the delay says which
        cuts.push(num::<f64>("cut", f[0])?);
        shifts.push(num::<f64>("cut", f[2])?);
        if plain {
            gaps.push(GapFill::default());
            continue;
        }
        let m = [GapMode::Repeat, GapMode::Silence, GapMode::Original]
            .into_iter()
            .find(|m| m.label() == name)
            .ok_or_else(|| format!("unknown gap mode: {name}"))?;
        let mut g = GapFill { mode: m, ..GapFill::default() };
        let fade: f64 = num("cut", f[4])?;
        match m {
            GapMode::Silence => g.fade = fade,
            GapMode::Original => {
                g.crossfade = fade;
            }
            GapMode::Repeat => {}
        }
        gaps.push(g);
    }
    if offsets.len() != 1 {
        return Err(format!("the project has {} segment offsets, expected 1", offsets.len()));
    }
    for sh in shifts {
        let last = *offsets.last().unwrap();
        offsets.push(last - sh);
    }
    if cuts.iter().chain(&offsets).any(|x| !x.is_finite()) || cuts.windows(2).any(|w| w[0] >= w[1]) {
        return Err("the cut positions are not valid".into());
    }
    if !pos.is_finite() {
        pos = 0.0;
    }
    Ok(Project {
        original: original.map(|p| (p, original_stream)),
        original_downmix,
        second: (second, second_stream),
        stretch_mode: mode.ok_or("the project has no stretch mode")?,
        fps_in: fps_in.ok_or("the project has no input frame rate")?,
        fps_out: fps_out.ok_or("the project has no output frame rate")?,
        pos,
        edit: Edit { cuts, offsets, gaps, original_fx: fx.clamped() },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Project {
        let gaps = vec![
            GapFill { mode: GapMode::Silence, fade: 0.1 + 0.2, crossfade: 1.0 / 3.0 },
            GapFill { mode: GapMode::Original, fade: 0.005, crossfade: 0.2 },
            GapFill { mode: GapMode::Repeat, fade: 0.5, crossfade: 2.0 },
        ];
        Project {
            original: Some((std::env::temp_dir().join("a b.mkv"), 2)),
            original_downmix: Some(FillDownmix::Dolby),
            second: (std::env::temp_dir().join("b.ac3"), 1),
            stretch_mode: StretchMode::TimeStretch,
            fps_in: "25".into(),
            fps_out: "24000/1001".into(),
            pos: 123.456789012345,
            edit: Edit {
                cuts: vec![2.0, 5.0 / 3.0 + 4.0, 9.123456789], offsets: vec![-0.1, 0.25 / 3.0, 1e-9, -2.5],
                gaps,
                original_fx: OriginalFx { gain_db: -3.5, drc: true, threshold_db: -30.25, ratio: 4.5, knee_db: 0.0, attack_ms: 0.5, release_ms: 750.0 },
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
            GapFill { mode: GapMode::Repeat, ..d },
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
    fn writes_the_real_join_kind() {
        let gap = GapFill { mode: GapMode::Silence, fade: 0.02, ..GapFill::default() };
        let mut p = sample();
        p.edit = Edit {
            cuts: vec![2.009309540390968, 2.50930953875184, 4.0, 5.0],
            offsets: vec![0.1, 0.1 - 0.5000000000000002, 0.1 - 0.5000000000000002 + 0.09999999999999887, 0.0, 0.0],
            gaps: vec![gap; 4],
            original_fx: OriginalFx::default(),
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
            stretch_mode: StretchMode::Resample,
            fps_in: "25".into(),
            fps_out: "24000/1001".into(),
            pos: 3.0000000228732824,
            edit: Edit {
                cuts: vec![2.0012500096857555, 3.5037500228732825],
                offsets: vec![0.0, -0.5, -0.99625],
                gaps: vec![GapFill { mode: GapMode::Repeat, ..GapFill::default() }; 2],
                original_fx: OriginalFx::default(),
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
#   pos (input)         in timeline,   delay,   action, (cross)fade, dB
cut=2.0012500096857555, 00:00:02.001s, 0.5,     repeat, 0.005,
cut=3.5037500228732825, 00:00:04.004s, 0.49625, repeat, 0.005,
";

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
    fn old_gap_level_is_ignored() {
        let old = EXAMPLE.replace("0.5,     repeat, 0.005,", "0.5,     original, 0.2, 7.5");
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
}
