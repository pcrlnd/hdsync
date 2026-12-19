//! The `ffmpeg | sox_ng` command line that makes the same stretch and pitch as hdsync's export, split into coloured
//! tokens for the Command popup. Pure logic: no UI and no process is started.

use crate::ffmpeg::AudioStream;
use std::path::{Path, PathBuf};

/// What a token of the command is, for the colour it gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// ffmpeg or sox (a name or a path).
    Binary,
    /// A `-x` option.
    Option,
    /// A sox effect name (`speed`, `tempo`, `pitch`).
    Effect,
    /// An argument value: `-`, a number or the value of an option.
    Value,
    /// The input or output file.
    File,
    /// The `|` between the two programs.
    Pipe,
}

/// One word of the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: Kind,
    /// Already quoted for the shell.
    pub text: String,
}

fn token(kind: Kind, text: impl Into<String>) -> Token {
    Token { kind, text: text.into() }
}

/// Quotes `arg` for a shell. Unix (sh): single quotes unless it only has letters, digits and `_-./:=,+@%`.
/// Windows (cmd.exe): double quotes unless it only has letters, digits and `_-./\:+@`.
pub fn quote(arg: &str, windows: bool) -> String {
    if windows {
        let plain = !arg.is_empty() && arg.chars().all(|c| c.is_alphanumeric() || "_-./\\:+@".contains(c));
        if plain { arg.to_owned() } else { format!("\"{arg}\"") }
    } else {
        let plain = !arg.is_empty() && arg.chars().all(|c| c.is_ascii_alphanumeric() || "_-./:=,+@%".contains(c));
        if plain { arg.to_owned() } else { format!("'{}'", arg.replace('\'', "'\\''")) }
    }
}

/// The command `ffmpeg [-drc_scale 0] -i INPUT -map 0:a:N -f sox - | sox_ng -t sox - -b 24 OUTPUT EFFECTS...`.
/// `-drc_scale 0` is only for AC-3 and E-AC-3. The output is `<input name>_stretched.wav` (24-bit) next to the
/// input. `effects` comes from `export::sox_effects`.
pub fn stretch_command(ffmpeg: &str, sox: &str, input: &Path, stream: &AudioStream, effects: &[String], windows: bool) -> Vec<Token> {
    let q = |s: &str| quote(s, windows);
    let stem = input.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "output".to_owned());
    let output = input.with_file_name(format!("{stem}_stretched.wav"));
    let mut t = vec![token(Kind::Binary, q(ffmpeg))];
    if matches!(stream.codec.as_str(), "ac3" | "eac3") {
        t.push(token(Kind::Option, "-drc_scale"));
        t.push(token(Kind::Value, "0"));
    }
    t.push(token(Kind::Option, "-i"));
    t.push(token(Kind::File, q(&input.to_string_lossy())));
    t.push(token(Kind::Option, "-map"));
    t.push(token(Kind::Value, format!("0:a:{}", stream.audio_index)));
    t.push(token(Kind::Option, "-f"));
    t.push(token(Kind::Value, "sox"));
    t.push(token(Kind::Value, "-"));
    t.push(token(Kind::Pipe, "|"));
    t.push(token(Kind::Binary, q(sox)));
    t.push(token(Kind::Option, "-t"));
    t.push(token(Kind::Value, "sox"));
    t.push(token(Kind::Value, "-"));
    t.push(token(Kind::Option, "-b"));
    t.push(token(Kind::Value, "24"));
    t.push(token(Kind::File, q(&output.to_string_lossy())));
    for e in effects {
        let kind = if e.starts_with(|c: char| c.is_ascii_alphabetic()) { Kind::Effect } else { Kind::Value };
        t.push(token(kind, q(e)));
    }
    t
}

/// The tokens joined with single spaces.
pub fn text(tokens: &[Token]) -> String {
    tokens.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" ")
}

/// Whether a 24-bit WAV of `seconds` with the stream's rate and channels reaches 4 GiB, which a WAV header cannot hold.
pub fn over_wav_limit(seconds: f64, stream: &AudioStream) -> bool {
    seconds * f64::from(stream.sample_rate) * f64::from(stream.channels) * 3.0 >= 4_294_967_296.0
}

/// The full path of a tool: `ffmpeg::locate` may return a bare name that was found through PATH.
pub fn full_path(tool: &Path) -> PathBuf {
    if tool.parent().is_some_and(|p| !p.as_os_str().is_empty()) {
        return std::path::absolute(tool).unwrap_or_else(|_| tool.to_path_buf());
    }
    std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).map(|dir| dir.join(tool)).find(|p| p.is_file()))
        .unwrap_or_else(|| tool.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(codec: &str, channels: u32) -> AudioStream {
        AudioStream {
            audio_index: 1,
            codec: codec.to_owned(),
            sample_rate: 48000,
            channels,
            layout: String::new(),
            profile: String::new(),
            language: String::new(),
            title: String::new(),
            duration: None,
        }
    }

    fn effects() -> Vec<String> {
        ["speed", "1.04270950", "pitch", "-35.5"].iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn quoting() {
        assert_eq!(quote("a/b-c.mkv", false), "a/b-c.mkv");
        assert_eq!(quote("a b", false), "'a b'");
        assert_eq!(quote("it's", false), "'it'\\''s'");
        assert_eq!(quote("a&b", false), "'a&b'");
        assert_eq!(quote("", false), "''");
        assert_eq!(quote("C:\\x\\a.mkv", true), "C:\\x\\a.mkv");
        assert_eq!(quote("C:\\my dir\\a.mkv", true), "\"C:\\my dir\\a.mkv\"");
        assert_eq!(quote("it's", true), "\"it's\"");
        assert_eq!(quote("a&b", true), "\"a&b\"");
    }

    #[test]
    fn eac3_with_resample_and_pitch() {
        let tokens = stretch_command("ffmpeg", "sox_ng", Path::new("movie.mkv"), &stream("eac3", 6), &effects(), false);
        assert_eq!(
            text(&tokens),
            "ffmpeg -drc_scale 0 -i movie.mkv -map 0:a:1 -f sox - | sox_ng -t sox - -b 24 movie_stretched.wav speed 1.04270950 pitch -35.5"
        );
        let kinds: Vec<Kind> = tokens.iter().map(|t| t.kind).collect();
        use Kind::*;
        assert_eq!(
            kinds,
            [Binary, Option, Value, Option, File, Option, Value, Option, Value, Value, Pipe, Binary, Option, Value, Value, Option, Value, File, Effect, Value, Effect, Value]
        );
    }

    #[test]
    fn no_drc_scale_for_flac() {
        let tokens = stretch_command("ffmpeg", "sox_ng", Path::new("a.mkv"), &stream("flac", 2), &effects(), false);
        assert!(!text(&tokens).contains("-drc_scale"));
    }

    #[test]
    fn many_channels_are_wav_too() {
        let tokens = stretch_command("ffmpeg", "sox_ng", Path::new("a.mkv"), &stream("truehd", 10), &effects(), false);
        let expected = Path::new("a.mkv").with_file_name("a_stretched.wav");
        assert!(text(&tokens).contains(&format!("{} speed", expected.to_string_lossy())));
    }

    #[test]
    fn wav_limit() {
        assert!(!over_wav_limit(4000.0, &stream("eac3", 6)));
        assert!(over_wav_limit(7200.0, &stream("eac3", 6)));
    }
}
