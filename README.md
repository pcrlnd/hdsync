<p align="center"><img src="assets/icon-256.png" width="128" alt="hdsync icon"></p>

# hdsync

Compare the pitch and speed of two audio tracks on an overlaid spectrogram.

![img](assets/image.png)

## Install

Windows (PowerShell):

```powershell
irm https://pcro.land/hdsync-install.ps1 | iex
```

Linux / macOS:

```sh
curl -fsSL https://pcro.land/hdsync-install | sh
```

The scripts download the latest release from GitHub (checking its SHA-256) and install it. With `--tools` (`-Tools` on Windows, or `$env:HDSYNC_TOOLS = 1` before `irm | iex`) they also run `hdsync --get-tools` to download ffmpeg, ffprobe and sox; otherwise download them later with `hdsync --get-tools` or in the app (Decoding > Tools setup). Run the command again to update. They never use sudo.

- Windows: `%LOCALAPPDATA%\Programs\hdsync\hdsync.exe`; the folder is added to the user PATH (not the machine PATH) and a Start menu and a desktop shortcut are created.
- Linux (x86-64): `~/.local/share/hdsync/hdsync`, with config.toml next to it and the downloaded tools in `~/.local/share/hdsync/tools` (so they never shadow your system's ffmpeg or sox); that folder is added to your PATH in `~/.bashrc`, `~/.zshrc`, fish's `conf.d/hdsync.fish` or `~/.profile`, like deew, plus an application menu entry, `~/.local/share/applications/hdsync.desktop`. An older install in `~/.local/bin` (regular file or symlink) is migrated (its config.toml is moved).
- macOS: `/Applications/hdsync.app`, or `~/Applications/hdsync.app` if `/Applications` is not writable; the quarantine flag is removed. The app's `Contents/MacOS` folder is added to your PATH (in `~/.bash_profile`, `~/.zshrc`, fish's `conf.d/hdsync.fish` or `~/.profile`) so `hdsync` starts it from a terminal; an old launcher script in `~/.local/bin` is removed.

Options: `--tools` (`-Tools` on Windows, or `$env:HDSYNC_TOOLS = 1` before `irm | iex`) also downloads the tools; `--no-path` (`-NoPath` on Windows) does not touch PATH; `-NoShortcut` skips the shortcuts on Windows. Piping into sh: `curl -fsSL https://pcro.land/hdsync-install | sh -s -- --tools`.

To install by hand, see [Download](#download).

## What it is for

hdsync helps you check whether a dub or any second audio track was resampled (for example a PAL speed-up, where pitch and speed change together) or time-stretched (speed changes, pitch is kept) relative to the original. It draws the spectrograms of both tracks on top of each other:

- red: the original track
- green: the second track
- yellow: both tracks have the same content at that time and frequency, so they match

If the tracks line up and the picture is mostly yellow, the stretch factor and mode you picked are right. If the picture stays red and green, or drifts apart over time, they are not.

It is a GUI (egui/eframe) port of the idea behind `compare2` from hdaudio-tools by A'rpi. It can also cut the second track into segments that line up with the original, and export the result (see [Cutting and export](#cutting-and-export)).

## Features

- Open files from the File menu or by drag and drop.
- Reads anything ffmpeg can read: MKV, TrueHD, E-AC-3, DTS, FLAC, WAV/W64 and more.
- Stream picker for files with several audio streams.
- Stretch modes: Resample, Time-stretch and Untouched (press R to cycle).
- Stretch factor from input fps to output fps, with presets NTSC (24000/1001), PAL (25), 24, or a manually typed value. The default is PAL to NTSC. The program warns you that 23.976 is not 24000/1001.
- Delay search: S (one column precision), Shift+S (1 ms), Ctrl+S (1 sample); it searches the highlighted segment (under the mouse, else at the position line) around the mouse position (around the position line when the mouse is not over the picture), and the searched range flashes for a second.
- Dynamic range compression is never applied: every ffmpeg decode (spectrogram, playback and export) runs with `-drc_scale 0`, which only matters for AC-3 and E-AC-3.
- Two decoding modes, switchable at any time in the Decoding menu:
  - Upfront: a mono mixdown of the whole file at 16, 32 or 48 kHz is decoded once and cached in the system temp folder (`hdsync`; a `pitchcompare` folder from 0.8.0 is renamed to it on the first start; one cache file per rate; the per-file volumes are stored there too, in a `.settings` file). Seeking is instant and exact. A progress bar shows the decoding. Memory use is about 115 MB (16 kHz), 230 MB (32 kHz) or 346 MB (48 kHz) per hour of audio. The mixdown covers frequencies up to half its rate, and choosing an upfront rate also sets the frequency axis to 0 to half that rate (8, 16 or 24 kHz).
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
- View > Scaling (80% to 150%) and View > Font (Inter + JetBrains Mono by default, IBM Plex Sans + Mono, Geist + Geist Mono, Fira Sans + Fira Code, egui's built-in fonts or the system default fonts). View > Icons switches between coloured icons, monochrome icons and no icons.
- The position line can be hidden in the View menu.
- Note marks at the right of the spectrogram (A = 440 Hz or 432 Hz) can be chosen in the View menu. The A notes are always marked, and more notes are named where there is room (E, then the other white keys, then the sharps), with a tick for each note when they are far enough apart.
- Zoom and brightness controls (minus and plus buttons) below the overview bar. The row also has 4k, 8k, 16k and 24k frequency presets that show 0 to 4, 8, 16 or 24 kHz at once; in upfront mode, a preset above half the current upfront rate switches the rate up automatically (never down) and re-decodes the files.
- Four comparison colour schemes, chosen in View > Comparison colors. hdaudio-tools: track 1 red, track 2 green, yellow where they match. hdaudio-tools improved: the same with a darker yellow where they match. hdsync: track 1 orange, track 2 blue, and neutral grey (the same as the level meter's overlap) where the tracks match; this scheme is colour-blind friendly. Custom...: pick your own colours for track 1, the overlap and track 2 with three colour wheels and brightness sliders; they are remembered when you switch to another scheme.
- Lucide icons.

## Command line

```
hdsync [original] [second track]
```

opens the files given, like compare2. A project file written by Export can be given instead of the two tracks (`hdsync file.hdsync`): it opens both tracks and restores the cuts (see "The project file" below). Started from a command line, hdsync keeps the console until the window is closed and prints a short log there (opened files, cut points, export, errors); Ctrl+C in the console closes the window. On Windows 11 24H2 and later no console window opens when it is started from Explorer; on older Windows a console window may flash up briefly.

`hdsync --get-tools` (`-gt`) downloads ffmpeg, ffprobe and sox, the ones that are missing or out of date, shows the progress and exits (exit code 0 if everything is fine, 1 if something failed). `hdsync --get-tools --force` downloads all of them again. See [Requirements](#requirements).

`hdsync -h` (`--help`) shows all options. The graphics settings can be given on the command line too, and override the environment variables: `-wb` (`--wgpu-backend`) chooses the backend like `WGPU_BACKEND`, `-wp` (`--wgpu-power`) `low`, `high` or `none` like `WGPU_POWER_PREF`, and on Windows `-wd` (`--wgpu-dx12-present`) `visual` or `hwnd` like `WGPU_DX12_PRESENTATION_SYSTEM`. See [Troubleshooting: graphics backend](#troubleshooting-graphics-backend).

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| Left / Right | Move by 1 column (picture moves with the arrow) |
| Up / Down | Move by 10 columns |
| PgUp / PgDn | Move by 100 columns |
| [ / ] | Move by 1000 columns |

These are the default steps. The Steps button below the overview bar sets all four, in columns (they follow the time zoom) or in milliseconds (the same at any zoom), e.g. 1 ms for Left / Right to line up the second track finely and a few seconds for PgUp / PgDn to go through a track fast.
| Shift + the above | Move only the second track (same steps) |
| Home / End, 0 | Go to the start / end |
| 1 ... 9 | Go to 10% ... 90% |
| Shift+0 | Reset the delay |
| + / - | Zoom the time axis (around the mouse pointer when it is over the comparison) |
| Ctrl + / Ctrl - | Brighter / darker |
| R | Cycle resample, time-stretch, untouched |
| S | Search the delay of the selected segment (one column precision) |
| Shift+S | Search the delay to 1 ms |
| Ctrl+S | Search the delay to 1 sample |
| E | Cycle the level meter: RMS, peak, off |
| P | Play from the mouse position (from the position line when the mouse is not over the picture), as the play mode says: the second track, both tracks mixed in the middle, or the original on the left and the second track on the right. O and L follow the same mode |
| Shift+P / Ctrl+P | Play only the original / only the second track |
| O / Shift+O | Play only the parts where the tracks differ (both tracks / the original) |
| L / Shift+L / Ctrl+L | Play only the parts where the tracks match (both / original / second) |
| Esc / Space | Stop playing (Esc also leaves the cut tool) |
| C | Cut the second track: switch to the cut tool, then click where to cut (the default), or cut at once at the position line, see the `cut_at` setting |
| Shift+C | Line the segment under the mouse up with the segment before it |
| Backspace | Jump to the last cut, and back |
| Delete | Remove the cut nearest to the position line |
| Ctrl+Z | Undo the last change of the cuts, delays and gaps |
| Ctrl+Y / Ctrl+Shift+Z | Redo |
| Ctrl+E | Export the cut second track as audio, with its project file |
| Ctrl+Shift+E | Write only the project file |
| Ctrl+O / Ctrl+Shift+O | Open the original / second track |
| F1 | Show the shortcut list |

Mouse: drag moves the timeline, Shift+drag moves the segment of the second track under the mouse, the mouse wheel moves the timeline, Shift+wheel zooms the time axis, centred on the mouse pointer (pinch zoom on trackpads also works). In the overview bar, drag to scroll the timeline and click to jump to that time. Drag the divider between the spectrogram and the level meter to resize them.

The arrow keys follow the compare2 convention: the picture moves in the direction of the arrow.

On layouts where [ and ] need AltGr (for example Hungarian: AltGr+F and AltGr+G), Shift+AltGr+F and Shift+AltGr+G move the second track. The keys right of P (the [ and ] positions on a US keyboard) also work, with or without Shift.

## Reading the delay value

The delay is shown in the toolbar, in milliseconds. It is the delay of the second track after it has been stretched, so that it lines up with the original (the same convention as compare2):

- positive: delay the second track, i.e. add that much silence at its start
- negative: cut that much from the start of the second track

If your tool applies the delay before stretching, multiply it by the speed factor shown next to the frame rates. For example, with PAL to NTSC (x0.959041), a delay of +500 ms after stretching is +479.5 ms on the unstretched 25 fps track.

## Playback

P, O and L play from the mouse position (from the position line when the mouse is not over the picture; the play button plays from the position line), like in compare2. The second track is played with the delay and the stretch mode shown (Resample changes its pitch, Time-stretch keeps it), so the sync can be checked by ear. A blue line shows what is playing. O and L compare the two tracks bin by bin and keep only where they differ or match, which helps to tell the dialogue from the music.

The play button, the play mode box (right of the play button) and the Playback menu are below the overview bar, next to Steps: length (default 5 s), volume of each track (two sliders, -24 to +12 dB; remembered per audio file in a `.settings` file in the cache folder, next to the mixdown and `.peak` files, so Clear cache resets them), and the play mode: only the second track, both tracks mixed in the middle, or the original left and the second track right (the box next to the play button; it applies to P, O, L and the play button). In upfront mode the mixdown is played, so a higher upfront rate sounds better; the playback is not normalised: Normalize tracks only changes the level meters.

## Cutting and export

The second track is cut into segments, and every segment has its own delay. Moving a segment moves only that one; the others stay where they are.

1. Line up the second track at the start (Shift + arrows, S).
2. Go along the track. Where the tracks drift apart, cut the second track: press C or the scissors button in the toolbar. By default this switches to the cut tool: the cursor becomes a crosshair, a line with a scissors follows the mouse, and one click cuts there and leaves the tool (Esc leaves it without cutting; clicking in a gap or overlap or too close to another cut shows an error and stays in the tool). A good place is a pause right before speech or a sudden sound. The menu right of the scissors button, or `cut_at` in `config.toml`, switches to "Cut at the position line": then C and the button cut at once at the position line and there is no cut tool.
3. The segment at the position line is the active one, marked by a bar along the top edge of the comparison. Shift + arrows, Shift+drag, Shift+0 and Shift+C act on the segment under the mouse (or the one at the position line when the mouse is not over the picture; the bar shows which), and so do S, Shift+S and Ctrl+S, which search the highlighted segment around the mouse position (around the position line when the mouse is not over the picture); the searched range flashes for a second. The delay in the toolbar is that of the active segment. The active segment changes when the position line moves, never when you move the second track. Shift+C lines the segment up with the one before it, which removes the gap or overlap between them.
4. Press Export (or Ctrl+E) and choose the output file. The Export button (and File menu) offers two choices: "Audio and project..." (Ctrl+E) writes the WAV and the project file; "Project only..." (Ctrl+Shift+E) writes just the project file, to a file you choose (default `<second track name>.hdsync` next to the second track). The project file only needs the second track open and works without ffmpeg's sox. While the audio is exported, the status bar shows the progress and, after 2 seconds, the estimated time left (`ETA 1:23`).

What happens where two segments meet:

- Same delay on both sides: nothing, it is the same continuous audio, with no fade.
- A gap (the right segment starts after the left one ends) is filled in one of three ways, set for each gap (clicking the gap's label, which shows the mode, opens a small popup; it closes with its close button, Esc or a click outside, and the picture, playback and export follow at once; it always shows all settings, and the ones the selected mode does not use are greyed out):
  - Silence: the left segment fades out, there is silence, the right segment fades in. One fade length for both sides, 0 to 500 ms (0 is a hard cut; default 5 ms).
  - Repeat: the right segment is extended to the left, so it replays the audio before the gap (the last stretch of the left segment) and everything after stays in sync. The two are crossfaded (equal power) over 5 ms around the end of the left segment. There is no silence.
  - Fill from original: the original track plays in the gap, at the same timeline position (not delayed and not stretched). The left segment is crossfaded into it over the crossfade length before the gap, and it is crossfaded into the right segment over the same length after the gap (equal power; 0 to 2000 ms, default 200 ms). The fill has its own level, -24 to +12 dB (default 0). The fill is audible for the gap plus a crossfade at each end: a gap of 1 s with a 200 ms crossfade plays 1.4 s of the original. Without an original track the fill is silent.

  The settings stay with the cut: when the join is temporarily an overlap or seamless they are kept and used again as soon as it is a gap. What a new cut gets is set under "New gaps default" in the menu next to the scissors button, with four options: Repeat, Silence (with its fade), Fill from original (with its crossfade and level), or "Same as the last cut or edited gap" (the settings of the gap that was created or edited last, shown in grey under the option; until there is one, the settings of the mode chosen last among the first three). With one of the first three, every new cut gets exactly that mode with the menu's settings, and editing a gap in its popup does not change the default; with "Same as the last cut or edited gap" the edit becomes the new default. The same is kept in `config.toml` (`gap_default` and the other `gap_*` settings below). A gap is drawn as a shaded band (a different tint for each mode) with the gain curves of the fades and, for the original, of the fill, and its length and mode.
- An overlap (the right segment starts before the left one ends): the two are crossfaded (equal power) over the whole overlap, which is at least 5 ms (a shorter overlap is widened around its middle). It is drawn as a shaded band with an X and its length.
- Segments shorter than 10 ms get shorter fades. At the start, a positive delay puts silence before the second track and a negative one cuts its beginning.

### Undo and redo

Ctrl+Z undoes and Ctrl+Y (or Ctrl+Shift+Z) redoes, also in the Edit menu, which names the step ("Undo move segment 2"). Everything that changes the cuts, the delays or the gaps can be undone: making and removing cuts, Clear cut points, Shift+C, moving a segment (Shift + arrows, Shift+drag), Shift+0 and Reset delay, S, Shift+S and Ctrl+S, and every change in a gap's popup. The position line, the view, the stretch settings and the volumes are not part of it. One continuous gesture is one step: a whole Shift+drag, or a whole drag of a slider or value in the gap popup. Repeated key presses that move the same segment less than a second apart are one step too; everything else is a step of its own. A new change clears the redo steps, and 200 steps are kept. Opening a second track or a project, swapping or closing the tracks clears the history. The keys do nothing while a text field has the keyboard.

Backspace jumps to the start of the segment after the last cut made, and back. Delete removes the cut nearest to the position line (within 5 columns); the merged segment keeps the delay of the left one. Cuts, gaps and overlaps are also marked in the overview bar. The spectrogram, the level meter and the playback follow the segments, so the picture and what you hear are what is exported.

The export reads the second track's original file and stream at full quality (all channels, its own sample rate), not the mono mixdown. It stretches it with sox like the stretch mode in the toolbar: Resample uses `sox speed`, Time-stretch uses `sox tempo`, both with the factor shown in the toolbar (output fps / input fps); Untouched does not stretch. When a gap is filled from the original, it also decodes the original track's file and stream with ffmpeg (at the export's sample rate and channels, not stretched) and mixes it into the fills. When the original has other channels than the second track (for example 5.1 and 2.0), they are converted with ffmpeg (`-ac N`, normalized) or, with Decoding > Gap original fill downmix set to Dolby coefficients (`fill_downmix = "dolby"`), with fixed Dolby coefficients that are not normalized: 5.1 to 2.0 (Lo/Ro) is L = FL + 0.7071 FC + 0.7071 SL (BL), R likewise on the right, LFE dropped; 7.1 to 2.0 does the same with both the side and the back surrounds at 0.7071; 7.1 to 5.1 keeps FL, FR, FC and LFE and sums the side and back surrounds at 0.7071 into SL and SR; mono is 0.5 L + 0.5 R of the stereo mix; stereo to 5.1 or 7.1 puts FL and FR on FL and FR and leaves the other channels silent. For any other layout combination ffmpeg's conversion is used, and a note is printed in the console. The in-app playback of fills uses the mono mixdown and is not affected. Then it places the segments on every channel and writes a 24-bit PCM WAV (`pcm_s24le`, RF64 if it is over 4 GB). The output starts at the start of the original's timeline and ends where the last segment ends. Next to it, `<second track name>.hdsync` is the project file (see below). It is only written when you export. Opening another second track, swapping or closing the tracks clears the cuts.

### The project file

The project file (`.hdsync`) holds both tracks (absolute paths and audio streams), the stretch settings, the position line and the exact edit: one line per cut with its position, delay, action (`repeat`, `silence`, `original`, `overlap` or `seamless`), fade and level. It is plain text with `key=value` lines and can be edited in any text editor. The format is described in [project_file.md](project_file.md). Project files written by 0.8.0, when the program was still called pitchcompare (`.pitchcompare`), open as well.

Open a project file by dropping it on the window, giving it as the only command-line argument, or File > Open project.... It opens the original and the second track (with the stored audio streams, no stream question), sets the stretch mode and frame rates, restores the cuts, delays and gap settings, and moves the position line. A track whose stored path does not exist is looked for next to the project file by its file name. If anything is wrong (a missing file, a missing stream, not a project file), an error is shown and nothing is changed.

## Requirements

ffmpeg and ffprobe are needed to open files; sox is needed to export with Resample or Time-stretch. hdsync can download all three (see below), or you can install them yourself.

### Downloading the tools

Decoding > Tools setup… (also in the Help menu, in the welcome box and in the message bar when a tool is missing) opens a window where you choose how ffmpeg, ffprobe and sox are found: *Find automatically* (the places listed below), *Set up manually* (choose the folder of ffmpeg and ffprobe, and optionally sox's file) or *Download to the tools folder* (only the downloaded tools are used). The choice applies at once, and the window always shows which ffmpeg, ffprobe and sox are in use. In the download mode the window lists the three tools with the installed version and where it is, the latest version and a Download / Update button with a progress bar (and Cancel) for each. `hdsync --get-tools` (`-gt`) does the same from a command line: it downloads what is missing or out of date, with a progress line, and exits; `--force` downloads everything again. Every download is verified with its SHA-256. After a download hdsync uses the new tools at once.

- ffmpeg and ffprobe: the latest stable GPL static build (the release tagged `latest`) from [BtbN's FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds) on Windows and Linux (x86-64), from [ffmpeg.martin-riedl.de](https://ffmpeg.martin-riedl.de/) on macOS (the build for the Mac's architecture, arm64 or x86-64).
- sox: [pcrlnd/sox-builds](https://github.com/pcrlnd/sox-builds), static builds of [sox_ng](https://codeberg.org/sox_ng/sox_ng) (the maintained fork of SoX) for Windows x86-64, Linux x86-64 and macOS (universal).

Only what is missing or out of date is downloaded. A tool that is only found in PATH or next to the program but not in the tools folder counts as not installed, so it is downloaded (a build that does not come from the sources above, such as a distribution's ffmpeg, is replaced too, but only in the tools folder: nothing outside it is touched).

Where the tools are saved:

- Windows: the folder of the hdsync executable, next to `config.toml`.
- Linux: the `tools` folder in the folder of the hdsync executable (`~/.local/share/hdsync/tools`), so the tools are not on the PATH.
- macOS: `~/Library/Application Support/hdsync/tools` when hdsync runs from an `.app` bundle (the signed bundle is never written to); otherwise the folder of the executable.

A new file is written next to the destination and renamed into place. On Windows a running (locked) tool is renamed to `<name>.exe.old` first; the leftover is removed the next time.

In *Find automatically* mode hdsync looks for the tools in this order:

1. the tools folder (above);
2. the folder of the hdsync executable;
3. PATH (and, on macOS, `/opt/homebrew/bin` and `/usr/local/bin`).

ffprobe is taken from the folder of the ffmpeg that was found, sox is looked up the same way (and next to ffmpeg). *Set up manually* uses only the chosen ffmpeg folder (and ffprobe in it), and sox from the chosen file, or searched as above if none is chosen. *Download to the tools folder* uses only the tools folder.

## Configuration

Settings are stored in `config.toml` next to the binary. Missing keys use the defaults.

| Key | Description | Default |
| --- | --- | --- |
| `theme` | `system`, `dark` or `light` | `system` |
| `ui_scale` | UI scaling in percent: 80 to 150 in steps of 10 | `100` |
| `font` | `inter-jetbrains`, `ibm-plex`, `geist`, `fira` (bundled font pairs), `egui` (Ubuntu and Hack) or `system` (the system's UI and monospace fonts) | `inter-jetbrains` |
| `icons` | Menu and button icons: `colored`, `monochrome` or `none` | `colored` |
| `decode_mode` | `upfront` or `on-demand` | `upfront` |
| `fill_downmix` | How the original's channels are converted for gaps filled from it when they differ from the second track's: `ffmpeg` (`-ac N`) or `dolby` (Dolby coefficients) | `ffmpeg` |
| `stretch_mode` | `resample`, `time-stretch` or `untouched` | `resample` |
| `input_fps` | Frame rate the second track was made for | `"25"` |
| `output_fps` | Frame rate to compare against | `"24000/1001"` |
| `zoom` | Each column is 10 ms * 2^-zoom | `0` |
| `brightness` | Average spectrogram brightness | `32.0` |
| `envelope` | Level meter: `off`, `rms` or `peak` | `rms` |
| `normalize` | Level meter normalisation: `off`, `peak` or `lufs` (upfront decoding only) | `off` |
| `normalize_peak_db` | Peak target in dB (-20 to 0) | `0.0` |
| `normalize_lufs` | Loudness target in LUFS (-40 to -5) | `-23.0` |
| `color_scheme` | Comparison colours: `hdaudio-tools`, `hdaudio-tools-improved`, `hdsync` or `custom` (`pitchcompare`, the old name of `hdsync`, is still accepted) | `hdaudio-tools` |
| `custom_original` | Track 1 colour of the `custom` scheme, as `"#rrggbb"` | `"#ff0000"` |
| `custom_overlap` | Colour of the `custom` scheme where both tracks match | `"#f2cc00"` |
| `custom_second` | Track 2 colour of the `custom` scheme | `"#00ff00"` |
| `log_frequency` | Logarithmic frequency axis | `false` |
| `upfront_rate` | Sample rate of the upfront mixdown: `16000`, `32000` or `48000` | `16000` |
| `freq_zoom` | Vertical zoom step, 0 to 10 (visible span is 2^(-n/2) of the axis) | `0` |
| `freq_scroll` | Position of the visible frequency window, 0 (low end) to 1 | `0` |
| `max_frequency` | Highest frequency shown, in Hz | `8000` |
| `note_marks` | Music note names with ticks at the right of the spectrogram: `a440` (A4 = 440 Hz), `a432` (A4 = 432 Hz) or `off` | `a440` |
| `fft_window_ms` | FFT window length in ms | `43.0` |
| `show_position_line` | Draw the position line at the centre of the comparison area | `true` |
| `step_unit` | Unit of `move_steps`: `columns` or `ms` | `columns` |
| `move_steps` | Steps of Left / Right, Up / Down, PgUp / PgDn and [ / ] | `[1, 10, 100, 1000]` |
| `cut_at` | Where C and the scissors button cut: `click` (switch to the cut tool, one click cuts there) or `position` (cut at once at the position line) | `click` |
| `gap_default` | What new gaps get: `repeat`, `silence`, `original` (with the settings below) or `last` (the settings of the gap created or edited last) | `silence` |
| `gap_menu_mode` | The mode the menu shows while `gap_default` is `last`: the one chosen last among the first three | `silence` |
| `gap_fade_ms` | Silence at new gaps: fade-out of the left segment and fade-in of the right one in ms (0 to 500) | `5.0` |
| `gap_crossfade_ms` | Original at new gaps: crossfade length at both ends of the fill in ms (0 to 2000) | `200.0` |
| `gap_fill_level_db` | Original at new gaps: level of the fill in dB (-24 to +12) | `0.0` |
| `[gap_last]` | The settings of the gap created or edited last, a table with `mode`, `fade_ms`, `crossfade_ms` and `level_db` (absent: nothing remembered yet) | absent |
| `play_seconds` | Length of the playback in seconds (0.5 to 60) | `5.0` |
| `play_mode` | What P, O, L and the play button play: `second` (only the second track), `both` (both mixed in the middle) or `split` (original left, second track right) | `split` |
| `meter_fraction` | Fraction of the height used by the level meter (0.05 to 0.6) | `0.15` |
| `low_frequencies_at_top` | Low frequencies at the top of the spectrogram | `false` |
| `meter_grows_down` | Level meter bars grow downward from the top edge | `false` |
| `meter_on_top` | Level meter above the spectrogram | `false` |
| `tools_mode` | How ffmpeg, ffprobe and sox are found (Decoding > Tools setup…): `auto` (the tools folder, next to the program, PATH, Homebrew), `manual` (`ffmpeg_path` and `sox_path`) or `downloaded` (only the tools folder). A config without it gets `manual` if `ffmpeg_path` is set, else `auto` | `auto` |
| `ffmpeg_path` | Manual mode: the folder of ffmpeg and ffprobe, or ffmpeg's file (remembered in the other modes) | `""` |
| `sox_path` | Manual mode: sox's file or its folder; empty means sox is searched automatically | `""` |
| `last_dir` | Last folder used in the open dialog | `""` |
| `window_width` | Window width | `1400.0` |
| `window_height` | Window height | `820.0` |

## Download

Prebuilt packages are on the [GitHub Releases](https://github.com/pcrlnd/hdsync/releases) page:

- Windows x64
- Linux x64
- macOS universal

The one-line installers in [Install](#install) do this for you. The macOS app is not signed. On first launch, right-click it and choose Open, or allow it in System Settings > Privacy & Security.

## Troubleshooting: graphics backend

hdsync draws with wgpu. On Windows it uses DirectX 12 by default. If the window stays blank or white (for example over remote desktop tools such as RustDesk) or the rendering is wrong, set the environment variable `WGPU_BACKEND` to `dx12`, `vulkan` or `gl` before starting hdsync. When `WGPU_BACKEND` is set, it overrides the default and wgpu uses the backend you named. When it is not set, Windows uses DX12; on Linux wgpu chooses between Vulkan and OpenGL (`vulkan` or `gl` can be forced the same way) and on macOS it uses Metal.

On Windows, DX12 shows its frames through DirectComposition by default, so the window doesn't jitter while it is resized. To use the older HWND swap chain instead, set `WGPU_DX12_PRESENTATION_SYSTEM` to `hwnd` (`visual` is the default).

PowerShell example: `$env:WGPU_BACKEND = "vulkan"; .\hdsync.exe`

The same from the command line: `hdsync.exe -wb vulkan`.

## Building from source

```
cargo build --release
```

On Linux no GTK is needed: file dialogs use the XDG desktop portal, with zenity as a fallback.

## Credits

- Inspired by compare2 from hdaudio-tools by A'rpi.
- Icons: [Lucide](https://lucide.dev) (ISC license, see `assets/fonts/LUCIDE-LICENSE.txt`).
- Fonts: Fira Sans, Fira Code, IBM Plex, Inter, JetBrains Mono, Geist (SIL Open Font License, see `assets/fonts/*-OFL.txt`).
