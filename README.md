<p align="center"><img src="assets/icon-256.png" width="128" alt="pitchcompare icon"></p>

# pitchcompare

Compare the pitch and speed of two audio tracks on an overlaid spectrogram.

![img](assets/image.png)

## What it is for

pitchcompare helps you check whether a dub or any second audio track was resampled (for example a PAL speed-up, where pitch and speed change together) or time-stretched (speed changes, pitch is kept) relative to the original. It draws the spectrograms of both tracks on top of each other:

- red: the original track
- green: the second track
- yellow: both tracks have the same content at that time and frequency, so they match

If the tracks line up and the picture is mostly yellow, the stretch factor and mode you picked are right. If the picture stays red and green, or drifts apart over time, they are not.

It is a GUI (egui/eframe) port of the idea behind `compare2` from hdaudio-tools by A'rpi, focused only on pitch comparison (there is no cutting).

## Features

- Open files from the File menu or by drag and drop.
- Reads anything ffmpeg can read: MKV, TrueHD, E-AC-3, DTS, FLAC, WAV/W64 and more.
- Stream picker for files with several audio streams.
- Stretch modes: Resample, Time-stretch and Untouched (press R to cycle).
- Stretch factor from input fps to output fps, with presets NTSC (24000/1001), PAL (25), 24, or a manually typed value. The default is PAL to NTSC. The program warns you that 23.976 is not 24000/1001.
- Delay search: S (one column precision), Shift+S (1 ms), Ctrl+S (1 sample).
- Two decoding modes, switchable at any time in the Decoding menu:
  - Upfront: a mono mixdown of the whole file at 16, 32 or 48 kHz is decoded once and cached in the system temp folder (`pitchcompare`, one cache file per rate). Seeking is instant and exact. A progress bar shows the decoding. Memory use is about 115 MB (16 kHz), 230 MB (32 kHz) or 346 MB (48 kHz) per hour of audio. The mixdown covers frequencies up to half its rate, and choosing an upfront rate also sets the frequency axis to 0 to half that rate (8, 16 or 24 kHz).
  - On demand: ffmpeg decodes the visible part at the full sample rate. It starts instantly, but seeking in raw elementary streams can be slightly off. While the picture is still being computed for longer than a moment, a "decoding" label appears at the bottom-left of the spectrogram (on-demand mode only).
- Time ruler and frequency axis (linear or logarithmic).
- Frequency zoom: minus and plus buttons (steps of a square root of 2, up to 32x) in the control row, and a scrollbar right of the spectrogram to move the visible frequency range. The frequency labels adapt to the visible range.
- Level meter (RMS or peak, in dBFS), below the spectrogram. The split between the spectrogram and the level meter can be resized by dragging the divider.
- View > Normalize tracks: Off, Peak (slider, -20 to 0 dB) or LUFS (slider, -40 to -5 LUFS) brings both tracks' level meters to the same peak or integrated loudness, so their loudness shapes can be compared. Peak and loudness (ITU-R BS.1770 on the mono mixdown) are measured during the upfront decode and stored next to the cached mixdown in a `.peak` file. Not available with on-demand decoding.
- Overview bar below the comparison (spectrogram and level meter): it shows the whole timeline and the visible part of it.
- Layout options in View > Layout. The meter defaults match compare2: Flip level meter, where the bars grow downward (off), level meter above the spectrogram (off). Flip spectrogram puts low frequencies at the top, as in compare2 (off by default: high frequencies at the top).
- Permanent status bar at the bottom: messages (or a shortcut hint), the decoding mode and the search activity.
- View > Reset to defaults restores all settings except the ffmpeg path, the last folder and the window size.
- Dark, Light and System themes. The comparison area follows the theme: the light theme uses the same red, green and yellow on a white background, and the dark theme uses a dark grey background.
- View > Scaling (80% to 150%) and View > Font (Inter + JetBrains Mono by default, IBM Plex Sans + Mono, Geist + Geist Mono, Fira Sans + Fira Code, egui's built-in fonts or the system default fonts). View > Icon colors turns the icon colours off.
- The position line and the search range lines can be hidden in the View menu.
- Zoom and brightness controls (minus and plus buttons) below the overview bar. The row also has 4k, 8k, 16k and 24k frequency presets that show 0 to 4, 8, 16 or 24 kHz at once; in upfront mode, a preset above half the current upfront rate switches the rate up automatically (never down) and re-decodes the files.
- Four comparison colour schemes, chosen in View > Comparison colors. hdaudio-tools: track 1 red, track 2 green, yellow where they match. hdaudio-tools improved: the same with a darker yellow where they match. pitchcompare: track 1 orange, track 2 blue, and neutral grey (the same as the level meter's overlap) where the tracks match; this scheme is colour-blind friendly. Custom...: pick your own colours for track 1, the overlap and track 2 with three colour wheels and brightness sliders; they are remembered when you switch to another scheme.
- Lucide icons.

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| Left / Right | Move by 1 column (picture moves with the arrow) |
| Up / Down | Move by 10 columns |
| PgUp / PgDn | Move by 100 columns |
| [ / ] | Move by 1000 columns |
| Shift + the above | Move only the second track (same steps) |
| Home / End, 0 | Go to the start / end |
| 1 ... 9 | Go to 10% ... 90% |
| Shift+0 | Reset the delay |
| + / - | Zoom the time axis (around the mouse pointer when it is over the comparison) |
| Ctrl + / Ctrl - | Brighter / darker |
| R | Cycle resample, time-stretch, untouched |
| S | Search the delay (one column precision) |
| Shift+S | Search the delay to 1 ms |
| Ctrl+S | Search the delay to 1 sample |
| E | Cycle the level meter: RMS, peak, off |
| Ctrl+O / Ctrl+Shift+O | Open the original / second track |
| F1 | Show the shortcut list |

Mouse: drag moves the timeline, Shift+drag moves the second track, the mouse wheel moves the timeline, Shift+wheel zooms the time axis, centred on the mouse pointer (pinch zoom on trackpads also works). In the overview bar, drag to scroll the timeline and click to jump to that time. Drag the divider between the spectrogram and the level meter to resize them.

The arrow keys follow the compare2 convention: the picture moves in the direction of the arrow.

On layouts where [ and ] need AltGr (for example Hungarian: AltGr+F and AltGr+G), Shift+AltGr+F and Shift+AltGr+G move the second track. The keys right of P (the [ and ] positions on a US keyboard) also work, with or without Shift.

## Reading the delay value

The delay is shown in the toolbar, in milliseconds. It is the delay of the second track after it has been stretched, so that it lines up with the original (the same convention as compare2):

- positive: delay the second track, i.e. add that much silence at its start
- negative: cut that much from the start of the second track

If your tool applies the delay before stretching, multiply it by the speed factor shown next to the frame rates. For example, with PAL to NTSC (x0.959041), a delay of +500 ms after stretching is +479.5 ms on the unstretched 25 fps track.

## Requirements

ffmpeg and ffprobe. They are looked up next to the program, then in PATH, or you can set `ffmpeg_path` in `config.toml`. The folder can also be chosen in Decoding > ffmpeg folder….

## Configuration

Settings are stored in `config.toml` next to the binary. Missing keys use the defaults.

| Key | Description | Default |
| --- | --- | --- |
| `theme` | `system`, `dark` or `light` | `system` |
| `ui_scale` | UI scaling in percent: 80 to 150 in steps of 10 | `100` |
| `font` | `inter-jetbrains`, `ibm-plex`, `geist`, `fira` (bundled font pairs), `egui` (Ubuntu and Hack) or `system` (the system's UI and monospace fonts) | `inter-jetbrains` |
| `icon_colors` | Draw the menu and button icons in colour | `true` |
| `decode_mode` | `upfront` or `on-demand` | `upfront` |
| `stretch_mode` | `resample`, `time-stretch` or `untouched` | `resample` |
| `input_fps` | Frame rate the second track was made for | `"25"` |
| `output_fps` | Frame rate to compare against | `"24000/1001"` |
| `zoom` | Each column is 10 ms * 2^-zoom | `0` |
| `brightness` | Average spectrogram brightness | `32.0` |
| `envelope` | Level meter: `off`, `rms` or `peak` | `rms` |
| `normalize` | Level meter normalisation: `off`, `peak` or `lufs` (upfront decoding only) | `off` |
| `normalize_peak_db` | Peak target in dB (-20 to 0) | `0.0` |
| `normalize_lufs` | Loudness target in LUFS (-40 to -5) | `-23.0` |
| `color_scheme` | Comparison colours: `hdaudio-tools`, `hdaudio-tools-improved`, `pitchcompare` or `custom` | `hdaudio-tools` |
| `custom_original` | Track 1 colour of the `custom` scheme, as `"#rrggbb"` | `"#ff0000"` |
| `custom_overlap` | Colour of the `custom` scheme where both tracks match | `"#f2cc00"` |
| `custom_second` | Track 2 colour of the `custom` scheme | `"#00ff00"` |
| `log_frequency` | Logarithmic frequency axis | `false` |
| `upfront_rate` | Sample rate of the upfront mixdown: `16000`, `32000` or `48000` | `16000` |
| `freq_zoom` | Vertical zoom step, 0 to 10 (visible span is 2^(-n/2) of the axis) | `0` |
| `freq_scroll` | Position of the visible frequency window, 0 (low end) to 1 | `0` |
| `max_frequency` | Highest frequency shown, in Hz | `8000` |
| `fft_window_ms` | FFT window length in ms | `43.0` |
| `show_position_line` | Draw the position line at the centre of the comparison area | `true` |
| `show_search_range` | Draw the dashed lines that mark the range searched by the S key | `true` |
| `meter_fraction` | Fraction of the height used by the level meter (0.05 to 0.6) | `0.15` |
| `low_frequencies_at_top` | Low frequencies at the top of the spectrogram | `false` |
| `meter_grows_down` | Level meter bars grow downward from the top edge | `false` |
| `meter_on_top` | Level meter above the spectrogram | `false` |
| `ffmpeg_path` | Path to ffmpeg; empty means next to the program, then PATH (also set by Decoding > ffmpeg folder…) | `""` |
| `last_dir` | Last folder used in the open dialog | `""` |
| `window_width` | Window width | `1400.0` |
| `window_height` | Window height | `820.0` |

## Download

Prebuilt packages are on the [GitHub Releases](https://github.com/pcrlnd/pitchcompare/releases) page:

- Windows x64
- Linux x64
- macOS universal

The macOS app is not signed. On first launch, right-click it and choose Open, or allow it in System Settings > Privacy & Security.

## Building from source

```
cargo build --release
```

On Linux no GTK is needed: file dialogs use the XDG desktop portal, with zenity as a fallback.

## Credits

- Inspired by compare2 from hdaudio-tools by A'rpi.
- Icons: [Lucide](https://lucide.dev) (ISC license, see `assets/fonts/LUCIDE-LICENSE.txt`).
- Fonts: Fira Sans, Fira Code, IBM Plex, Inter, JetBrains Mono, Geist (SIL Open Font License, see `assets/fonts/*-OFL.txt`).
