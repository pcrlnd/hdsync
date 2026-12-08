# pitchcompare 0.7.0 - 2026.12.08.:
- View -> Comparison colors: new `hdaudio-tools improved` colors: red and green with a darker yellow (`#f2cc00`) where the tracks match; `hdaudio-tools` keeps the original yellow and stays the default
- View -> Comparison colors -> Custom...: choose your own colors for the original, the overlap and the second track, each with a color wheel and a brightness slider; the comparison changes while you edit, and the colors are kept when you switch to other colors or restart the program
- View -> Comparison colors: the color samples also show the overlap color, between the colors of the original and the second track
- the program icon has the same darker yellow, and its small sizes are sharper on Windows
- macOS: the light icon has a dark position line (the white one was hard to see)
- GitHub Actions: the CI workflow is now called Build, and Build macOS icon also exports pictures of all icon styles

# pitchcompare 0.6.1 - 2026.12.07.:
- macOS: the Dock shows the pitchcompare icon again while the program runs, in all icon styles (0.5.0 and 0.6.0 showed the egui logo)

# pitchcompare 0.6.0 - 2026.12.06.:
- code: the user interface code is split into smaller files (no visible change)
- View -> Normalize tracks: Off, Peak (slider, -20 to 0 dB) or LUFS (slider, -40 to -5 LUFS); the level meters of both tracks are scaled to the same peak or integrated loudness (upfront decoding only, greyed out on demand); peak and loudness (ITU-R BS.1770, measured on the mono mixdown) come from the upfront decode and are cached in a `.peak` file next to the mixdown

# pitchcompare 0.5.0 - 2026.12.06.:
- macOS: the Dock icon follows the light, dark, clear and tinted icon styles while the program runs (it no longer replaces the app icon with a fixed dark picture)
- selected text can be copied with `Ctrl+C`
- the `F1` shortcut list shows the keys in the normal font instead of monospace, and says "Move by 1 column" instead of "one column"
- Help -> Changelog: `code` text is no longer bigger than the text around it, and sits on the same baseline with any font
- the movement keys use the same steps with and without `Shift`: 1 / 10 / 100 / 1000 columns (`Left` / `Right`, `Up` / `Down`, `PgUp` / `PgDn`, `[` / `]`); before, the timeline moved by 1 / 50 / 500 / 10000 and the second track by 1 / 10 / 512 / 1000
- `Shift` + `[` / `]` works on layouts where the brackets need `AltGr`, such as Hungarian (`Shift+AltGr+F` / `Shift+AltGr+G`)
- View -> Scaling: 80% to 150% in 10% steps
- View -> Font: Inter + JetBrains Mono (the new default), IBM Plex Sans + IBM Plex Mono, Geist + Geist Mono, Fira Sans + Fira Code, egui default or System default (e.g. Segoe UI and Consolas on Windows)
- View -> Icon colors: the menu and button icons can be drawn in the text color instead of their own colors
- the arrow between the from and to frame rates is vertically centered

# pitchcompare 0.4.0 - 2026.12.06.:
- zooming with `Shift` + mouse wheel, pinch or the `+` / `-` keys keeps the point under the mouse pointer in place (the Zoom buttons zoom around the position line)
- the `F1` shortcut list also shows the mouse controls: wheel, `Shift` + wheel, drag, the overview bar, the frequency scrollbar and the divider

# pitchcompare 0.3.0 - 2026.12.06.:
- Decoding -> ffmpeg folder...: pick the folder with ffmpeg and ffprobe in a dialog (checked before it is used); Find ffmpeg automatically goes back to the automatic search
- Help -> Changelog: program name, version, date and `code` are colored
- Help -> About: the ffmpeg, config and icon lines are normal size
- macOS: the app is ad-hoc signed as a whole bundle, so macOS 26 can use its light, dark, clear and tinted icons
- GitHub Actions moved to Node 24 versions

# pitchcompare 0.2.0 - 2026.12.06.:
- self-update: at startup the program checks GitHub for a newer version; if there is one, a "New update available!" button appears next to Help
  - it opens the changes since your version, with Update and Cancel
  - Update downloads the new release, replaces the program and restarts it (settings are kept)
  - if the program's folder isn't writable, it says so and links to the releases page
- Help -> Changelog: shows this changelog, loaded from GitHub
- Help -> About: the GitHub link points to the right repository and opens in the browser
- macOS: the app icon now has all four macOS 26 variants (light, dark, clear and tinted) instead of only the dark one
- releases: Windows is a plain `pitchcompare.exe` instead of a zip; Linux is a tar.gz with only the executable

# pitchcompare 0.1.0 - 2026.12.06.:
- first release: a GUI port of compare2 (hdaudio-tools by Árpi) for comparing the pitch and speed of two audio tracks on an overlaid spectrogram (original red, second track green, yellow where they match)
- opens anything ffmpeg reads (MKV, TrueHD, E-AC-3, DTS, FLAC, WAV/W64, ...) from the File menu or by drag and drop, with a stream picker for files with several audio streams
- stretch modes: resample, time-stretch and untouched (`R` cycles); the factor comes from the from/to frame rates (presets NTSC, PAL, 24, or a typed value like `24000/1001`)
- delay search: `S` (one column), `Shift+S` (1 ms), `Ctrl+S` (1 sample)
  - the delay is for the second track after stretching: positive means delay it (add silence at the start), negative means cut that much from its start
  - if you apply the delay before stretching, multiply it by the speed factor (e.g. +500 ms at x0.959041 is +479.5 ms on the unstretched track)
- decoding: upfront (a cached mono mixdown at 16, 32 or 48 kHz, instant and exact seeking) or on demand (the visible part at the full sample rate)
- level meter (RMS or peak) below or above the spectrogram, resizable by dragging the divider
- overview bar of the whole timeline, zoom, brightness and frequency zoom controls, 4k / 8k / 16k / 24k frequency presets (in upfront mode a preset above half the rate switches the rate up), frequency scrollbar, linear or logarithmic frequency axis
- View menu: theme (system, dark, light), comparison colors (hdaudio-tools, or the color-blind friendly pitchcompare scheme), level meter, frequency axis, FFT window, layout (flip spectrogram, flip level meter, level meter above the spectrogram), position line, search range lines, reset delay, reset to defaults
- keyboard shortcuts as in compare2 (`F1` lists them), mouse drag, wheel and pinch to move and zoom
- settings are stored in `config.toml` next to the program (`ffmpeg_path` when ffmpeg isn't next to the program or in PATH)
- builds for Windows x64, Linux x64 and macOS universal (unsigned); the macOS app has a macOS 26 Icon Composer icon
