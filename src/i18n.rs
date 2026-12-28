//! UI translations. The English source text is the lookup key; each other language has a flat TOML catalog
//! `"English text" = "translated text"` in `assets/lang/`, embedded in the binary. The command-line help stays English.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::{Display, Write};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

/// The UI language, written in `config.toml` as its code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lang {
    #[serde(rename = "en")]
    En,
    #[serde(rename = "ca")]
    Ca,
    #[serde(rename = "cs")]
    Cs,
    #[serde(rename = "de")]
    De,
    #[serde(rename = "es")]
    Es,
    #[serde(rename = "es-419")]
    Es419,
    #[serde(rename = "fr")]
    Fr,
    #[serde(rename = "hu")]
    Hu,
    #[serde(rename = "it")]
    It,
    #[serde(rename = "pl")]
    Pl,
    #[serde(rename = "pt-br")]
    PtBr,
    #[serde(rename = "ro")]
    Ro,
    #[serde(rename = "sk")]
    Sk,
    #[serde(rename = "tr")]
    Tr,
    #[serde(rename = "vi")]
    Vi,
    #[serde(rename = "ru")]
    Ru,
    #[serde(rename = "uk")]
    Uk,
    #[serde(rename = "ja")]
    Ja,
    #[serde(rename = "ko")]
    Ko,
    #[serde(rename = "zh-hans")]
    ZhHans,
    #[serde(rename = "zh-hant")]
    ZhHant,
}

impl Lang {
    /// All languages in menu order (the order of the variants).
    pub const ALL: [Lang; 21] = [
        Self::En,
        Self::Ca,
        Self::Cs,
        Self::De,
        Self::Es,
        Self::Es419,
        Self::Fr,
        Self::Hu,
        Self::It,
        Self::Pl,
        Self::PtBr,
        Self::Ro,
        Self::Sk,
        Self::Tr,
        Self::Vi,
        Self::Ru,
        Self::Uk,
        Self::Ja,
        Self::Ko,
        Self::ZhHans,
        Self::ZhHant,
    ];

    /// The code used in the config and as the catalog's file name.
    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Ca => "ca",
            Self::Cs => "cs",
            Self::De => "de",
            Self::Es => "es",
            Self::Es419 => "es-419",
            Self::Fr => "fr",
            Self::Hu => "hu",
            Self::It => "it",
            Self::Pl => "pl",
            Self::PtBr => "pt-br",
            Self::Ro => "ro",
            Self::Sk => "sk",
            Self::Tr => "tr",
            Self::Vi => "vi",
            Self::Ru => "ru",
            Self::Uk => "uk",
            Self::Ja => "ja",
            Self::Ko => "ko",
            Self::ZhHans => "zh-hans",
            Self::ZhHant => "zh-hant",
        }
    }

    /// The language's name in that language.
    pub fn name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Ca => "Català",
            Self::Cs => "Čeština",
            Self::De => "Deutsch",
            Self::Es => "Español (España)",
            Self::Es419 => "Español (Latinoamérica)",
            Self::Fr => "Français",
            Self::Hu => "Magyar",
            Self::It => "Italiano",
            Self::Pl => "Polski",
            Self::PtBr => "Português (Brasil)",
            Self::Ro => "Română",
            Self::Sk => "Slovenčina",
            Self::Tr => "Türkçe",
            Self::Vi => "Tiếng Việt",
            Self::Ru => "Русский",
            Self::Uk => "Українська",
            Self::Ja => "日本語",
            Self::Ko => "한국어",
            Self::ZhHans => "简体中文",
            Self::ZhHant => "繁體中文",
        }
    }

    /// The embedded flag shown next to the name: a 64x48 PNG (the British one for English).
    pub fn flag_png(self) -> &'static [u8] {
        match self {
            Self::En => include_bytes!("../assets/flags/en.png"),
            Self::Ca => include_bytes!("../assets/flags/ca.png"),
            Self::Cs => include_bytes!("../assets/flags/cs.png"),
            Self::De => include_bytes!("../assets/flags/de.png"),
            Self::Es => include_bytes!("../assets/flags/es.png"),
            Self::Es419 => include_bytes!("../assets/flags/es-419.png"),
            Self::Fr => include_bytes!("../assets/flags/fr.png"),
            Self::Hu => include_bytes!("../assets/flags/hu.png"),
            Self::It => include_bytes!("../assets/flags/it.png"),
            Self::Pl => include_bytes!("../assets/flags/pl.png"),
            Self::PtBr => include_bytes!("../assets/flags/pt-br.png"),
            Self::Ro => include_bytes!("../assets/flags/ro.png"),
            Self::Sk => include_bytes!("../assets/flags/sk.png"),
            Self::Tr => include_bytes!("../assets/flags/tr.png"),
            Self::Vi => include_bytes!("../assets/flags/vi.png"),
            Self::Ru => include_bytes!("../assets/flags/ru.png"),
            Self::Uk => include_bytes!("../assets/flags/uk.png"),
            Self::Ja => include_bytes!("../assets/flags/ja.png"),
            Self::Ko => include_bytes!("../assets/flags/ko.png"),
            Self::ZhHans => include_bytes!("../assets/flags/zh-hans.png"),
            Self::ZhHant => include_bytes!("../assets/flags/zh-hant.png"),
        }
    }

    /// The text of the embedded catalog (empty for English, which needs none).
    fn catalog_source(self) -> &'static str {
        match self {
            Self::En => "",
            Self::Ca => include_str!("../assets/lang/ca.toml"),
            Self::Cs => include_str!("../assets/lang/cs.toml"),
            Self::De => include_str!("../assets/lang/de.toml"),
            Self::Es => include_str!("../assets/lang/es.toml"),
            Self::Es419 => include_str!("../assets/lang/es-419.toml"),
            Self::Fr => include_str!("../assets/lang/fr.toml"),
            Self::Hu => include_str!("../assets/lang/hu.toml"),
            Self::It => include_str!("../assets/lang/it.toml"),
            Self::Pl => include_str!("../assets/lang/pl.toml"),
            Self::PtBr => include_str!("../assets/lang/pt-br.toml"),
            Self::Ro => include_str!("../assets/lang/ro.toml"),
            Self::Sk => include_str!("../assets/lang/sk.toml"),
            Self::Tr => include_str!("../assets/lang/tr.toml"),
            Self::Vi => include_str!("../assets/lang/vi.toml"),
            Self::Ru => include_str!("../assets/lang/ru.toml"),
            Self::Uk => include_str!("../assets/lang/uk.toml"),
            Self::Ja => include_str!("../assets/lang/ja.toml"),
            Self::Ko => include_str!("../assets/lang/ko.toml"),
            Self::ZhHans => include_str!("../assets/lang/zh-hans.toml"),
            Self::ZhHant => include_str!("../assets/lang/zh-hant.toml"),
        }
    }
}

/// The current language as its index in `Lang::ALL` (0: English). Global, as worker threads translate too.
static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Makes `lang` the language of `tr`.
pub fn set(lang: Lang) {
    CURRENT.store(lang as u8, Ordering::Relaxed);
}

/// The language of `tr`.
pub fn current() -> Lang {
    Lang::ALL.get(CURRENT.load(Ordering::Relaxed) as usize).copied().unwrap_or(Lang::En)
}

/// The parsed catalog of `lang`, read on first use; empty when it does not parse (a test catches that).
fn catalog(lang: Lang) -> &'static HashMap<String, String> {
    static CATALOGS: [OnceLock<HashMap<String, String>>; Lang::ALL.len()] = [const { OnceLock::new() }; Lang::ALL.len()];
    CATALOGS[lang as usize].get_or_init(|| toml::from_str(lang.catalog_source()).unwrap_or_default())
}

/// The English text of a key: without the `##context` suffix.
fn english(key: &'static str) -> &'static str {
    key.rsplit_once("##").map_or(key, |(text, _)| text)
}

/// The translation of `key` into `lang`, or the English text when there is none.
pub fn lookup(lang: Lang, key: &'static str) -> &'static str {
    if lang == Lang::En {
        return english(key);
    }
    catalog(lang).get(key).map_or_else(|| english(key), String::as_str)
}

/// The translation of `key` into the current language, or the English text when there is none.
/// A key may end in `##context` to tell apart equal English texts with different translations.
pub fn tr(key: &'static str) -> &'static str {
    lookup(current(), key)
}

/// Replaces each `{name}` of `template` that is in `args` by its value, in one left-to-right pass; used by `trf!`.
pub fn substitute(template: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let found = rest.find('}').and_then(|close| {
            let name = &rest[1..close];
            args.iter().find(|(n, _)| *n == name).map(|(_, value)| (close, value))
        });
        match found {
            Some((close, value)) => {
                // Writing into a String cannot fail.
                let _ = write!(out, "{value}");
                rest = &rest[close + 1..];
            }
            None => {
                out.push('{');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `trf!("Close {name}", name = expr)` or `trf!("Close {name}", name)`: the translated template with its `{name}`
/// placeholders replaced by the values' `Display` text. No format specs: pass `format!("{x:.1}")` as the value.
macro_rules! trf {
    (@value $name:ident) => {
        $name
    };
    (@value $name:ident $value:expr) => {
        $value
    };
    ($key:expr $(, $name:ident $(= $value:expr)?)* $(,)?) => {
        $crate::i18n::substitute(
            $crate::i18n::tr($key),
            &[$((stringify!($name), &$crate::i18n::trf!(@value $name $($value)?) as &dyn ::std::fmt::Display)),*],
        )
    };
}
pub(crate) use trf;

/// Marks a string in a const or static that is passed to `tr()` later, so the key scanner finds it.
macro_rules! tr_mark {
    ($text:literal) => {
        $text
    };
}
pub(crate) use tr_mark;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    /// The catalogs, parsed strictly.
    fn catalogs() -> impl Iterator<Item = (Lang, HashMap<String, String>)> {
        Lang::ALL.into_iter().skip(1).map(|lang| {
            let parsed = toml::from_str(lang.catalog_source()).unwrap_or_else(|e| panic!("{}.toml: {e}", lang.code()));
            (lang, parsed)
        })
    }

    /// The names of the `{name}` placeholders of a text.
    fn placeholders(text: &str) -> BTreeSet<&str> {
        text.split('{')
            .skip(1)
            .filter_map(|part| part.split_once('}'))
            .map(|(name, _)| name)
            .filter(|name| !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_'))
            .collect()
    }

    /// The numbers of leading and trailing newlines.
    fn outer_newlines(text: &str) -> (usize, usize) {
        (text.len() - text.trim_start_matches('\n').len(), text.len() - text.trim_end_matches('\n').len())
    }

    /// A token of Rust source, as far as the key scanner needs it.
    enum Token {
        Ident(String),
        Str(String),
        Punct(char),
    }

    /// The text of a string literal from after its opening quote at `*i`; leaves `*i` after the closing quote.
    fn string_literal(c: &[char], i: &mut usize) -> String {
        let mut out = String::new();
        while *i < c.len() && c[*i] != '"' {
            if c[*i] != '\\' {
                out.push(c[*i]);
                *i += 1;
                continue;
            }
            let escape = c.get(*i + 1).copied().unwrap_or('"');
            *i += 2;
            match escape {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '0' => out.push('\0'),
                // Backslash-newline: the newline and the next line's indentation are not part of the text.
                '\n' => {
                    while c.get(*i).is_some_and(|c| c.is_whitespace()) {
                        *i += 1;
                    }
                }
                'u' => {
                    let hex: String = c[*i + 1..].iter().take_while(|&&c| c != '}').collect();
                    *i += hex.len() + 2;
                    out.extend(u32::from_str_radix(&hex.replace('_', ""), 16).ok().and_then(char::from_u32));
                }
                'x' => {
                    let hex: String = c[*i..].iter().take(2).collect();
                    *i += 2;
                    out.extend(u8::from_str_radix(&hex, 16).ok().map(char::from));
                }
                other => out.push(other),
            }
        }
        *i += 1;
        out
    }

    /// Splits source into tokens, without comments, whitespace and character literals.
    fn tokens(source: &str) -> Vec<Token> {
        let c: Vec<char> = source.replace("\r\n", "\n").chars().collect();
        let at = |i: usize| c.get(i).copied().unwrap_or('\0');
        let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
        let mut out = Vec::new();
        let mut i = 0;
        while i < c.len() {
            let ch = c[i];
            if ch == '/' && at(i + 1) == '/' {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            } else if ch == '/' && at(i + 1) == '*' {
                let mut depth = 0;
                while i < c.len() {
                    if c[i] == '/' && at(i + 1) == '*' {
                        depth += 1;
                        i += 2;
                    } else if c[i] == '*' && at(i + 1) == '/' {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            } else if ch == '"' {
                i += 1;
                out.push(Token::Str(string_literal(&c, &mut i)));
            } else if ch == '\'' {
                if at(i + 1) == '\\' {
                    // An escaped character literal: skip to its closing quote.
                    i += 3;
                    while i < c.len() && c[i] != '\'' {
                        i += 1;
                    }
                    i += 1;
                } else if at(i + 2) == '\'' {
                    i += 3;
                } else {
                    // A lifetime or a label.
                    i += 1;
                }
            } else if ident(ch) {
                let start = i;
                while ident(at(i)) {
                    i += 1;
                }
                let word: String = c[start..i].iter().collect();
                let hashes = c[i..].iter().take_while(|&&c| c == '#').count();
                if matches!(word.as_str(), "r" | "br" | "cr") && at(i + hashes) == '"' {
                    let begin = i + hashes + 1;
                    let mut end = begin;
                    while end < c.len() && !(c[end] == '"' && (1..=hashes).all(|k| at(end + k) == '#')) {
                        end += 1;
                    }
                    out.push(Token::Str(c[begin..end].iter().collect()));
                    i = end + 1 + hashes;
                } else {
                    out.push(Token::Ident(word));
                }
            } else {
                if !ch.is_whitespace() {
                    out.push(Token::Punct(ch));
                }
                i += 1;
            }
        }
        out
    }

    /// The literal keys of the `tr(`, `trf!(` and `tr_mark!(` calls in `source`, in order.
    fn keys_in(source: &str) -> Vec<String> {
        let t = tokens(source);
        let mut keys = Vec::new();
        for (i, token) in t.iter().enumerate() {
            let Token::Ident(name) = token else { continue };
            let rest = &t[i + 1..];
            let args = match name.as_str() {
                "tr" => rest,
                "trf" | "tr_mark" => match rest {
                    [Token::Punct('!'), args @ ..] => args,
                    _ => continue,
                },
                _ => continue,
            };
            if let [Token::Punct('('), Token::Str(key), ..] = args {
                keys.push(key.clone());
            }
        }
        keys
    }

    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// Every translation key of the program, deduplicated, in source order (files sorted by path).
    fn source_keys() -> Vec<String> {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        files.sort();
        let this = src.join("i18n.rs");
        let mut seen = BTreeSet::new();
        files
            .iter()
            .filter(|f| **f != this)
            .flat_map(|f| keys_in(&std::fs::read_to_string(f).unwrap()))
            .filter(|k| seen.insert(k.clone()))
            .collect()
    }

    #[test]
    fn codes_match_serde_names_and_order() {
        for (i, lang) in Lang::ALL.into_iter().enumerate() {
            assert_eq!(lang as usize, i);
            assert_eq!(serde_json::to_string(&lang).unwrap(), format!("\"{}\"", lang.code()));
        }
    }

    #[test]
    fn every_flag_decodes() {
        for lang in Lang::ALL {
            let flag = image::load_from_memory(lang.flag_png()).unwrap_or_else(|e| panic!("{}.png: {e}", lang.code()));
            assert_eq!((flag.width(), flag.height()), (64, 48), "{}.png", lang.code());
        }
    }

    #[test]
    fn every_catalog_parses() {
        assert_eq!(catalogs().count(), Lang::ALL.len() - 1);
    }

    #[test]
    fn translations_fit_their_keys() {
        for (lang, catalog) in catalogs() {
            for (key, text) in &catalog {
                let source = key.rsplit_once("##").map_or(key.as_str(), |(s, _)| s);
                let what = format!("{}: {key:?} = {text:?}", lang.code());
                assert_eq!(placeholders(source), placeholders(text), "{what}");
                assert!(!text.is_empty() && !text.contains("##"), "{what}");
                assert_eq!(outer_newlines(source), outer_newlines(text), "{what}");
            }
        }
    }

    #[test]
    fn substitution() {
        let n = 3;
        assert_eq!(substitute("{a} and {b}, {a}", &[("a", &"{b}"), ("b", &n)]), "{b} and 3, {b}");
        assert_eq!(substitute("{x} {{a}} {", &[("a", &1)]), "{x} {1} {");
        assert_eq!(substitute("é{a}é", &[("a", &"ő")]), "éőé");
        let name = String::from("film");
        assert_eq!(trf!("Close {name} ({count})", name, count = n + 1,), "Close film (4)");
        assert_eq!(trf!("No values"), "No values");
    }

    #[test]
    fn context_suffix_and_fallback_to_english() {
        assert_eq!(tr_mark!("Cut##noun"), "Cut##noun");
        for lang in Lang::ALL {
            assert_eq!(lookup(lang, "not a key##noun"), "not a key");
            assert_eq!(lookup(lang, "not a key"), "not a key");
        }
    }

    #[test]
    fn scanner_reads_literals() {
        let source = r##"
            // tr("comment")
            /* tr("block /* nested */ comment") */
            let a = ('"', '\'', "tr(\"inside\")", r#"tr("raw")"#);
            fn f<'a>(x: &'a str) { str("no"); tr(x); }
            let b = tr(
                "one \"q\" \\ \n \u{e9}");
            let c = trf!("two \
                          lines {n}", n);
            const D: &str = tr_mark!("three##ctx"); // trf!("comment")
        "##;
        assert_eq!(keys_in(source), ["one \"q\" \\ \n é", "two lines {n}", "three##ctx"]);
    }

    #[test]
    fn catalogs_are_complete() {
        let keys = source_keys();
        let used: BTreeSet<&str> = keys.iter().map(String::as_str).collect();
        let mut problems = String::new();
        for (lang, catalog) in catalogs() {
            for key in keys.iter().filter(|k| !catalog.contains_key(*k)) {
                let _ = writeln!(problems, "{}: missing {key:?}", lang.code());
            }
            let mut unused: Vec<_> = catalog.keys().filter(|k| !used.contains(k.as_str())).collect();
            unused.sort();
            for key in unused {
                let _ = writeln!(problems, "{}: unused {key:?}", lang.code());
            }
        }
        assert!(problems.is_empty(), "\n{problems}");
    }

    #[test]
    #[ignore = "prints the keys for the catalogs"]
    fn print_keys() {
        for key in source_keys() {
            println!("KEY {}", serde_json::to_string(&key).unwrap());
        }
    }
}
