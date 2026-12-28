//! Frame rate presets and parsing for the stretch factor.

use crate::i18n::trf;

pub struct Preset {
    pub name: &'static str,
    pub value: &'static str,
}

pub const PRESETS: &[Preset] = &[
    Preset { name: "NTSC", value: "24000/1001" },
    Preset { name: "PAL", value: "25" },
    Preset { name: "24", value: "24" },
];

/// Parses "25", "23.976" or "24000/1001".
pub fn parse(text: &str) -> Option<f64> {
    let text = text.trim();
    let value = match text.split_once('/') {
        Some((a, b)) => a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?,
        None => text.parse::<f64>().ok()?,
    };
    (value.is_finite() && value > 0.0).then_some(value)
}

/// Name of the preset this text matches, if any.
pub fn preset_name(text: &str) -> Option<&'static str> {
    let value = parse(text)?;
    PRESETS
        .iter()
        .find(|p| parse(p.value).is_some_and(|v| (v - value).abs() < 1e-12))
        .map(|p| p.name)
}

/// Warns about rounded decimal rates that people mistake for the NTSC fractions.
pub fn warning(text: &str) -> Option<String> {
    let value: f64 = text.trim().parse().ok()?;
    for (rounded, exact, num) in [
        (23.976, "24000/1001", 24000.0),
        (29.97, "30000/1001", 30000.0),
        (59.94, "60000/1001", 60000.0),
    ] {
        if (value - rounded).abs() < 1e-9 {
            let exact_value: f64 = num / 1001.0;
            let drift_ms = (exact_value / rounded - 1.0).abs() * 7200.0 * 1000.0;
            return Some(trf!(
                "{rounded} is not the same as {exact} ({value}...). \
                 Over 2 hours the difference adds up to about {drift} ms. \
                 Use {exact} for NTSC material.",
                rounded,
                exact,
                value = format!("{exact_value:.9}"),
                drift = format!("{drift_ms:.0}"),
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fractions_and_decimals() {
        assert_eq!(parse("25"), Some(25.0));
        assert!((parse("24000/1001").unwrap() - 23.976_023_976).abs() < 1e-8);
        assert_eq!(parse(" 24 "), Some(24.0));
        assert_eq!(parse("0"), None);
        assert_eq!(parse("abc"), None);
        assert_eq!(parse("1/0"), None);
    }

    #[test]
    fn preset_names() {
        assert_eq!(preset_name("24000/1001"), Some("NTSC"));
        assert_eq!(preset_name("25.0"), Some("PAL"));
        assert_eq!(preset_name("23.976"), None);
    }

    #[test]
    fn warns_about_23_976() {
        let w = warning("23.976").unwrap();
        assert!(w.contains("24000/1001"), "{w}");
        assert!(warning("24000/1001").is_none());
        assert!(warning("25").is_none());
    }
}
