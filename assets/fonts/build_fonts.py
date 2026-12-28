"""Builds the bundled Inter, JetBrains Mono and Noto Sans CJK subsets next to this script.

    uv run --with fonttools python assets/fonts/build_fonts.py [--sources DIR]

Run it again after the catalogs in assets/lang/ change: the CJK subsets hold only the characters they use.
Without --sources the source fonts are downloaded to a temporary directory.
"""

import argparse
import sys
import tempfile
import tomllib
import urllib.request
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

FONTS = Path(__file__).resolve().parent
LANG = FONTS.parent / "lang"

GOOGLE = "https://github.com/google/fonts/raw/main/ofl/"
NOTO = "https://github.com/notofonts/noto-cjk/raw/main/Sans/SubsetOTF/"
# File name in the sources directory -> where it comes from.
SOURCES = {
    "InterVar.ttf": GOOGLE + "inter/Inter%5Bopsz%2Cwght%5D.ttf",
    "JBVar.ttf": GOOGLE + "jetbrainsmono/JetBrainsMono%5Bwght%5D.ttf",
    **{f"NotoSans{c}-Regular.otf": f"{NOTO}{c}/NotoSans{c}-Regular.otf" for c in ("SC", "TC", "JP", "KR")},
}
# Output -> (variable source, instance).
LATIN = {
    "Inter-Regular.ttf": ("InterVar.ttf", {"wght": 400, "opsz": 14}),
    "JetBrainsMono-Regular.ttf": ("JBVar.ttf", {"wght": 400}),
}
# Catalog -> region of its Noto subset.
CJK = {"zh-hans": "SC", "zh-hant": "TC", "ja": "JP", "ko": "KR"}


def span(first, last):
    return set(range(first, last + 1))


# Latin Extended-A/B and Additional, combining marks, Cyrillic, general punctuation.
LATIN_RANGES = span(0x0100, 0x024F) | span(0x1E00, 0x1EFF) | span(0x0300, 0x036F) | span(0x0400, 0x04FF) | span(0x2000, 0x206F)
# The languages' own names in the menu, CJK punctuation, fullwidth forms.
CJK_ALWAYS = {ord(c) for c in "日本語한국어简体中文繁體中文"} | span(0x3000, 0x303F) | span(0xFF01, 0xFF5E)
KANA = span(0x3041, 0x309F) | span(0x30A0, 0x30FF)


def catalog_chars():
    """The characters of the translations, per catalog."""
    chars = {}
    for path in sorted(LANG.glob("*.toml")):
        values = tomllib.loads(path.read_text(encoding="utf-8")).values()
        chars[path.stem] = {ord(c) for value in values for c in value if not c.isspace() and c.isprintable()}
    return chars


def features(font):
    return {r.FeatureTag for t in ("GSUB", "GPOS") if t in font and font[t].table.FeatureList for r in font[t].table.FeatureList.FeatureRecord}


def metrics(font):
    h, o = font["hhea"], font["OS/2"]
    return (h.ascent, h.descent, h.lineGap, o.sTypoAscender, o.sTypoDescender, o.sTypoLineGap, o.usWinAscent, o.usWinDescent)


def write_subset(font, unicodes, options, out):
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=unicodes)
    subsetter.subset(font)
    font.save(out)


def build_latin(sources, name, used):
    source, location = LATIN[name]
    # The current file says which characters and layout features must stay.
    with TTFont(FONTS / name) as current:
        unicodes = set(current.getBestCmap()) | LATIN_RANGES | used
        keep_features, keep_metrics = sorted(features(current)), metrics(current)
    font = instantiateVariableFont(TTFont(sources / source, recalcTimestamp=False), location)
    if metrics(font) != keep_metrics:
        sys.exit(f"{name}: vertical metrics differ from the current file: {metrics(font)} != {keep_metrics}")
    options = subset.Options()
    options.layout_features = keep_features
    options.notdef_outline = True
    options.recalc_timestamp = False
    write_subset(font, unicodes, options, FONTS / name)


def build_cjk(sources, lang, region, used):
    options = subset.Options()
    options.hinting = False
    options.layout_features = []
    options.drop_tables += ["BASE", "VORG", "vhea", "vmtx"]
    options.name_IDs = [0, 1, 2, 3, 4, 5, 6, 13, 14]
    options.recalc_timestamp = False
    unicodes = used | CJK_ALWAYS | (KANA if lang == "ja" else set())
    font = TTFont(sources / f"NotoSans{region}-Regular.otf", recalcTimestamp=False)
    write_subset(font, unicodes, options, FONTS / f"NotoSans{region}-Subset.otf")


def cmap(name):
    with TTFont(FONTS / name) as font:
        return set(font.getBestCmap())


def build(sources):
    chars = catalog_chars()
    outputs = [*LATIN, *(f"NotoSans{region}-Subset.otf" for region in CJK.values())]
    before = {n: (FONTS / n).stat().st_size for n in outputs if (FONTS / n).exists()}
    latin_used = set().union(*(c for lang, c in chars.items() if lang not in CJK))
    for name in LATIN:
        build_latin(sources, name, latin_used)
    for lang, region in CJK.items():
        build_cjk(sources, lang, region, chars[lang])
    for name in outputs:
        print(f"{name}: {before.get(name, '-')} -> {(FONTS / name).stat().st_size} bytes")

    inter = cmap("Inter-Regular.ttf")
    failed = False
    for lang, used in chars.items():
        have = inter | (cmap(f"NotoSans{CJK[lang]}-Subset.otf") if lang in CJK else set())
        missing = sorted(used - have)
        if missing:
            failed = True
            print(f"{lang}.toml: no font has " + ", ".join(f"U+{c:04X} {chr(c)}" for c in missing), file=sys.stderr)
    if failed:
        sys.exit(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--sources", type=Path, help="directory with " + ", ".join(SOURCES))
    args = parser.parse_args()
    if args.sources:
        build(args.sources)
        return
    with tempfile.TemporaryDirectory() as tmp:
        for name, url in SOURCES.items():
            print(f"downloading {url}")
            urllib.request.urlretrieve(url, Path(tmp) / name)
        build(Path(tmp))


if __name__ == "__main__":
    main()
