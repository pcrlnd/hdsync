# hdsync manual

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
- Decoding: a mono mixdown of the whole file, at the file's own sample rate, is decoded once and cached in the system temp folder (`hdsync`) as mono 16-bit WAV files that can be opened in any audio player or editor; a `pitchcompare` folder from 0.8.0 is renamed to it on the first start. Seeking is instant and exact. A progress bar shows the decoding. Memory use is about 2 bytes x sample rate x 3600 per hour of audio: about 318 MB at 44.1 kHz, 346 MB at 48 kHz or 691 MB at 96 kHz. The mixdown covers frequencies up to half the file's sample rate.
- Time ruler and frequency axis (linear or logarithmic: click the small icon under the "Hz" label at the left of the spectrogram to switch; the hover text names the current axis).
- Frequency zoom: small plus and minus buttons (steps of a square root of 2, up to 32x) at the bottom end of the frequency scrollbar right of the spectrogram; drag the scrollbar to move the visible frequency range. The 4k, 8k, 16k and 24k preset buttons in the spectrogram's left gutter, under the curve and flip buttons, set the maximum frequency (their hover text warns when a track's sample rate is too low for the preset). When the spectrogram is too short for all four, a single "kHz" button opens a small menu with them. The frequency labels adapt to the visible range.
- Level meter (RMS or peak, in dBFS), by default below the spectrogram. Click the small icon under the "dB" label at the left of the meter to switch between the dB scale and a linear amplitude scale (bar height = amplitude, lines at 0.75, 0.5 and 0.25 labelled in dB; `meter_linear`). View > Level meter (or the E key) chooses RMS or peak.
- Waveform: a third pane (by default below the others), with both tracks overlaid in their track colours and the overlap in the scheme's overlap colour, like the spectrogram and the level meter (dark and light themes). Each column shows the lowest and highest sample of its time span as a bar around the centre line; the amplitude is linear, full scale is the pane's half height. A line at +-0.5 is labelled "-6" (dBFS) and the cursor readout over the pane shows the time and the amplitude at the pointer height in dBFS ("-inf" at the centre line). The second track follows the edit exactly like the spectrogram: segments with their delays, the stretch mode, the fades and crossfades, and the original's gap fills with their crossfade, gain and compressor (see Original below); silent gaps show nothing. Zoomed out, the bars come from a per-file min/max summary (256-sample blocks and 16384-sample blocks, 4 bytes per block: about 2.5 MB per hour of audio at 44.1 kHz per track), built while the file decodes, so the pane is cheap at any zoom. Parts that are not decoded yet are drawn empty, as in the spectrogram.
- Flip buttons: under each pane's "Hz" / "dB" curve button a small button with a vertical double arrow flips the pane: the spectrogram puts low frequencies at the top, as in compare2 (`low_frequencies_at_top`, off by default: high frequencies at the top); the level meter lets its bars grow downward from the top edge (`meter_grows_down`, off by default, like compare2). The hover text names the current state.
- Show and hide the panes with the Spectrogram, Level meter and Waveform buttons in the bottom bar (pressed means shown). At least one pane stays visible, so the last visible pane's button is disabled. A hidden pane takes no space; without the spectrogram the frequency scrollbar, the zoom buttons the note marks and the 4k, 8k, 16k and 24k presets are gone. The panes are separated by draggable dividers; the heights are remembered (`meter_fraction`, `waveform_fraction`; the spectrogram takes the rest). The panes can be put in any order: drag a pane by its label ("Hz", "dB" or "wave") up or down; a line shows where it will land, and Escape or releasing outside the picture cancels. The order is remembered (`pane_order`, default spectrogram, level meter, waveform) and every pane keeps its height when it moves. The old `meter_on_top` setting is only read to migrate a config without `pane_order`.
- Overview bar below the comparison (the panes): it shows the whole timeline and the visible part of it.
- Permanent status bar at the bottom: messages (or a shortcut hint) and the search activity.
- View > Reset to defaults restores all settings except the ffmpeg path, the last folder and the window size.
- Dark, Light and System themes. The comparison area follows the theme: the light theme uses the same red, green and yellow on a white background, and the dark theme uses a dark grey background.
- View > Scaling (80% to 150%) and View > Font (Inter + JetBrains Mono by default, IBM Plex Sans + Mono, Geist + Geist Mono, Fira Sans + Fira Code, egui's built-in fonts or the system default fonts). View > Icons switches between coloured icons, monochrome icons and no icons.
- The position line can be hidden in the View menu.
- Note marks at the right of the spectrogram (A = 440 Hz or 432 Hz) can be chosen in the View menu. The A notes are always marked, and more notes are named where there is room (E, then the other white keys, then the sharps), with a tick for each note when they are far enough apart.
- Zoom and brightness controls (minus and plus buttons) below the overview bar.
- Four comparison colour schemes, chosen in View > Comparison colors. hdaudio-tools: track 1 red, track 2 green, yellow where they match. hdaudio-tools improved: the same with a darker yellow where they match. hdsync: track 1 orange, track 2 blue, and neutral grey (the same as the level meter's overlap) where the tracks match; this scheme is colour-blind friendly. Custom...: pick your own colours for track 1, the overlap and track 2 with three colour wheels and brightness sliders; they are remembered when you switch to another scheme.
- Lucide icons.

## Playback

P, O and L play from the mouse position (from the position line when the mouse is not over the picture; the play button plays from the position line), like in compare2. The second track is played with the delay and the stretch mode shown (Resample changes its pitch, Time-stretch keeps it), so the sync can be checked by ear. A blue line shows what is playing.

The play button and the Playback menu are below the overview bar, next to Steps: length (default 5 s), and an overview of the play keys: P plays only the second track, O both tracks mixed in the middle, L the original left and the second track right, Shift+P only the original; the Playback menu lists them and marks the mode the play button uses. The play button repeats the mode of the last P, O or L key. The mono mixdown is played; the playback is not normalised. Right of the Playback menu is the master volume: a speaker icon and a slider from -40 dB (almost silent) to 0 dB (default), with the value next to it. It scales the whole playback output (both tracks, every mode) and acts at once, also while playing; it does not affect the export. Double-click the slider to reset it to 0 dB. Click the icon (or the small Mute button when icons are off) to mute and unmute: while muted the playback is silent, also while playing, the slider and the value are greyed out and the volume is kept; muting is not saved and the app starts unmuted. It is stored in the configuration (`play_volume_db`). Older versions kept a volume per audio file in `.settings` files in the cache folder; they are no longer read and can be deleted (Clear cache removes them).

## Cutting and export

The second track is cut into segments, and every segment has its own delay. Moving a segment moves only that one; the others stay where they are.

1. Line up the second track at the start (Shift + arrows, S).
2. Go along the track. Where the tracks drift apart, cut the second track: press C or the scissors button in the toolbar. By default this switches to the cut tool: the cursor becomes a crosshair, a line with a scissors follows the mouse, and one click cuts there and leaves the tool (Esc leaves it without cutting; clicking in a gap or overlap or too close to another cut shows an error and stays in the tool). A good place is a pause right before speech or a sudden sound. The menu right of the scissors button, or `cut_at` in `config.toml`, switches to "Cut at the position line": then C and the button cut at once at the position line and there is no cut tool.
3. The segment at the position line is the active one, marked by a bar along the top edge of the comparison. Shift + arrows, Shift+drag, Shift+0 and Shift+C act on the segment under the mouse (or the one at the position line when the mouse is not over the picture; the bar shows which), and so do S, Shift+S and Ctrl+S, which search the highlighted segment around the mouse position (around the position line when the mouse is not over the picture); the searched range flashes for a second. The delay in the toolbar is that of the active segment. The active segment changes when the position line moves, never when you move the second track. Shift+C lines the segment up with the one before it, which removes the gap or overlap between them.
4. Press Export (or Ctrl+E): the Export window opens (see "The export window" below); "Export..." in it asks for the output file. The Export button (and File menu) offers two choices: "Audio and project..." (Ctrl+E) opens that window and writes the audio and the project file; "Project only..." (Ctrl+Shift+E) writes just the project file, to a file you choose (default `<second track name>.hdsync` next to the second track). The project file only needs the second track open and works without ffmpeg's sox. While the audio is exported, the status bar shows the progress and, after 2 seconds, the estimated time left (`ETA 1:23`).

What happens where two segments meet:

- Same delay on both sides: nothing, it is the same continuous audio, with no fade.
- A gap (the right segment starts after the left one ends) is filled in one of three ways, set for each gap (clicking the gap's label, which shows the mode, opens a small popup; it closes with its close button, Esc or a click outside, and the picture, playback and export follow at once; it always shows all settings, and the ones the selected mode does not use are greyed out):
  - Silence: the left segment fades out, there is silence, the right segment fades in. One fade length for both sides, 0 to 500 ms (0 is a hard cut; default 5 ms).
  - Repeat: the right segment is extended to the left, so it replays the audio before the gap (the last stretch of the left segment) and everything after stays in sync. The two are crossfaded (equal power) over 5 ms around the end of the left segment. There is no silence.
  - Fill from original: the original track plays in the gap, at the same timeline position (not delayed and not stretched). The left segment is crossfaded into it over the crossfade length before the gap, and it is crossfaded into the right segment over the same length after the gap (equal power; 0 to 2000 ms, default 200 ms). Its loudness is set by the original's gain and compressor, not per gap (see below). The fill is audible for the gap plus a crossfade at each end: a gap of 1 s with a 200 ms crossfade plays 1.4 s of the original. Without an original track the fill is silent.

  The original's gain and compressor (DRC) belong to the whole edit, not to one gap: they apply to every gap filled from the original, identically in playback and in the export, and are saved in the project file. Set them with the Original button in the bottom bar, right after the playback controls (enabled when an original track is open; it shows the state, e.g. "Original +9.2 dB · DRC", and opens a popup "Original track (all fills)" that stays open while you edit and closes on a click outside, Esc or the button again). Gain (-24 to +24 dB, default 0) is applied after the compressor and does not change how hard it compresses. "Compress (DRC)" (off by default) turns on a feed-forward compressor with soft knee and these settings: threshold (-60 to 0 dB, default -24), ratio (1:1 to 20:1, default 3:1), knee (0 to 24 dB, default 6), attack (0.1 to 200 ms, default 10) and release (10 to 2000 ms, default 200). The level above the threshold is reduced by the ratio; the gain follows the level with the attack time when it goes down and the release time when it comes back. The compressor listens to the original's mono mixdown (the same in playback and export), and only the original's fills are processed: the original played alone (Shift+P, or the left side of the split mode) and the second track are not. A compressor needs time to settle, so playback starts it before the play position by a pre-roll of 10 x (attack + release) (1 to 30 s, 2.1 s with the defaults) and the fill sounds as in the export, which runs the compressor from the start of the file. The level meter and the waveform show the original track itself and its fills with the gain and the compressor applied (levels above 0 dBFS are clamped to the pane); the spectrogram shows the original unchanged and the fills with the gain and the compressor. The compressor's gain curve over the whole original is computed in the background (about 5 to 10 s per hour of audio, following the decoding, stored as the lowest gain of every 256 samples, about 2.7 MB per hour at 48 kHz) once the settings have stayed unchanged for 150 ms; until then, and while you drag a value, the panes show the gain only. Changes are undoable (Edit menu: "change original gain/compressor").

  "Match to second track", the button at the top of the Original popup, sets the original's Gain, and the compressor's Threshold and Ratio if it helps, so that the original's level behaves like the second track's: a starting point to fine-tune by ear. It is enabled when both tracks are open and fully decoded (and the original is not waiting for the downmix choice) and works in the background (the button shows "Matching..."; replacing, swapping or closing a track, or opening a project, discards the result). It measures up to 400 s of excerpts (10 s each, spread evenly over the timeline) where exactly one segment of the second track plays at full gain, no gap is filled and no crossfade is heard, and both tracks have audio. It compares the loudness distributions of the two tracks (RMS of 400 ms windows with a 100 ms hop, windows below -60 dBFS left out, quantiles from 10 % to 99 %), not the tracks window by window, so different voices and a rough alignment do not matter. Candidate thresholds (-50 to -6 dB) and ratios (1:1 to 10:1) are simulated with the real compressor, with your current Knee, Attack and Release, and the gain that suits each is the median difference of the quantiles. Among settings that fit about equally well (within 5 % or 0.3 dB of the best) the one that lowers the level least on average is taken, which in practice is the one with the smallest make-up gain, so quiet noise is not lifted more than needed; ratios above 6:1 are avoided unless that costs more than 0.3 dB. The compressor is switched on only when it clearly helps (the remaining difference drops by at least 0.5 dB and 20 % compared with the gain alone); otherwise it is switched off and Threshold and Ratio keep your values. The gain is rounded to 0.1 dB, the threshold to 0.5 dB and the ratio to 0.1, and the message bar says what was set. It is one undo step ("change original gain/compressor"). A large gain can push the original over full scale: hdsync checks the chosen settings sample by sample over the measured excerpts and, when the peak is above 0 dBFS, the message adds "loud peaks reach +x dBFS and can clip". It does not change the gain because of it. This is measured on the mono mixdown, single channels can peak higher, and the export reports real clipping. Limits: it matches the level, not the tone (use the spectrogram and your ears for that); a compressor cannot make the original more dynamic, so when the second track is more dynamic only the gain is set; one setting is used for the whole film, so a film whose levels differ between scenes is matched on average; and it needs at least about 5 s of audio where both tracks play ("Not enough audio where both tracks play to match them"). It takes about a second or two.

  The settings stay with the cut: when the join is temporarily an overlap or seamless they are kept and used again as soon as it is a gap. What a new cut gets is set under "New gaps default" in the menu next to the scissors button, with four options: Repeat, Silence (with its fade), Fill from original (with its crossfade), or "Same as the last cut or edited gap" (the settings of the gap that was created or edited last, shown in grey under the option; until there is one, the settings of the mode chosen last among the first three). With one of the first three, every new cut gets exactly that mode with the menu's settings, and editing a gap in its popup does not change the default; with "Same as the last cut or edited gap" the edit becomes the new default. The menu next to the scissors button stays open while you change values in it and closes on a click outside, Esc or the button again. The same is kept in `config.toml` (`gap_default` and the other `gap_*` settings below). A gap is drawn as a shaded band (a different tint for each mode) with the gain curves of the fades and, for the original, of the fill, and its length and mode.
- An overlap (the right segment starts before the left one ends): the two are crossfaded (equal power) over the whole overlap, which is at least 5 ms (a shorter overlap is widened around its middle). It is drawn as a shaded band with an X and its length.
- Segments shorter than 10 ms get shorter fades. At the start, a positive delay puts silence before the second track and a negative one cuts its beginning.

### Undo and redo

Ctrl+Z undoes and Ctrl+Y (or Ctrl+Shift+Z) redoes, also in the Edit menu, which names the step ("Undo move segment 2"). Everything that changes the cuts, the delays or the gaps can be undone: making and removing cuts, Clear cut points, Shift+C, moving a segment (Shift + arrows, Shift+drag), Shift+0 and Reset delay, S, Shift+S and Ctrl+S, and every change in a gap's popup. The position line, the view, the stretch settings and the playback volume are not part of it. One continuous gesture is one step: a whole Shift+drag, or a whole drag of a slider or value in the gap popup. Repeated key presses that move the same segment less than a second apart are one step too; everything else is a step of its own. A new change clears the redo steps, and 200 steps are kept. Opening a second track or a project, swapping or closing the tracks clears the history. The keys do nothing while a text field has the keyboard.

Backspace jumps to the start of the segment after the last cut made, and back. Delete removes the cut nearest to the position line (within 5 columns); the merged segment keeps the delay of the left one. Cuts, gaps and overlaps are also marked in the overview bar. The spectrogram, the level meter, the waveform and the playback follow the segments, so the picture and what you hear are what is exported.

The export reads the second track's original file and stream at full quality (all channels, its own sample rate), not the mono mixdown. It stretches it with sox like the stretch mode in the toolbar: Resample uses `sox speed`, Time-stretch uses `sox tempo`, both with the factor shown in the toolbar (output fps / input fps); Untouched does not stretch. When a gap is filled from the original, it also decodes the original track's file and stream with ffmpeg (at the export's sample rate and channels, not stretched) and mixes it into the fills. When the original has other channels than the second track (for example 5.1 and 2.0), they are converted with ffmpeg (`-ac N`, normalized) or with fixed Dolby coefficients that are not normalized: 5.1 to 2.0 (Lo/Ro) is L = FL + 0.7071 FC + 0.7071 SL (BL), R likewise on the right, LFE dropped; 7.1 to 2.0 does the same with both the side and the back surrounds at 0.7071; 7.1 to 5.1 keeps FL, FR, FC and LFE and sums the side and back surrounds at 0.7071 into SL and SR; mono is 0.5 L + 0.5 R of the stereo mix; stereo to 5.1 or 7.1 puts FL and FR on FL and FR and leaves the other channels silent. For any other layout combination ffmpeg's conversion is used, and a note is printed in the console. The choice is per project: when the original has more channels than the second track and a Dolby matrix exists, hdsync asks ("Downmix the original") once both tracks are open; it is stored in the project file (`original_downmix`) so opening that project does not ask again, and it is forgotten when you open another track, swap or close the tracks. To change the choice, open the original (or the second track) again, which asks again. The original's mono mixdown (the spectrogram, playback and the compressor) is made from the same conversion, so playback and the spectrogram hear the fills at the level the export mixes them in; the label of the original then shows e.g. `5.1 → stereo (Dolby)`. When the original has fewer channels than the second track, ffmpeg's conversion is used without asking. Then it places the segments on every channel and encodes the result in the format chosen in the export window (24-bit WAV by default; see below). The output starts at the start of the original's timeline and ends where the last segment ends. Next to it, `<second track name>.hdsync` is the project file (see below). It is only written when you export. Opening another second track, swapping or closing the tracks clears the cuts.

### The project file

The project file (`.hdsync`) holds both tracks (absolute paths and audio streams), the stretch settings, the position line and the exact edit: one line per cut with its position, delay, action (`repeat`, `silence`, `original`, `overlap` or `seamless`), fade. It is plain text with `key=value` lines and can be edited in any text editor. The format is described in [project_file.md](../project_file.md). Project files written by 0.8.0, when the program was still called pitchcompare (`.pitchcompare`), open as well.

Open a project file by dropping it on the window, giving it as the only command-line argument, or File > Open project.... It opens the original and the second track (with the stored audio streams, no stream question), sets the stretch mode and frame rates, restores the cuts, delays and gap settings, and moves the position line. A track whose stored path does not exist is looked for next to the project file by its file name. If anything is wrong (a missing file, a missing stream, not a project file), an error is shown and nothing is changed.


### The export window

Ctrl+E, the File menu item and the Export button open the Export window. It shows the second track's channels, layout and sample rate, the format and its settings, the normalization, and the buttons "Export..." (asks for the file, with the format's file type and extension, then starts the export and writes the project file next to it) and "Cancel". The channel layout of the second track is kept in every format. The settings are remembered in `config.toml`.

| Format | Settings | File |
|---|---|---|
| WAV | 16-bit (triangular dither), 24-bit (default) or 32-bit float; RF64 automatically over 4 GB | `.wav` |
| FLAC | 16-bit (triangular dither) or 24-bit (default); compression level 0 to 12 (default 5) | `.flac` |
| AC-3 | Bitrate up to 640 kb/s (default 640 for 3 or more channels, 448 for stereo, 192 for mono); dialnorm -31 to -1 dB (default -31); up to 5.1 | `.ac3` |
| E-AC-3 | Bitrate 32 to 6144 kb/s (default 1024 for 5.0 and 5.1, 384 for 3 and 4 channels, 256 for stereo, 128 for mono); dialnorm; up to 5.1 (ffmpeg's encoder) | `.eac3` |
| AAC | ffmpeg's native `aac`, total bitrate (default 256 for stereo, 640 for 5.1, 768 for 7.1), in an MPEG-4 audio file; up to 8 channels | `.m4a` |
| Opus | libopus, total bitrate (default 192 for stereo, 448 for 5.1, 640 for 7.1); up to 8 channels (5.1 and 7.1 use the multichannel mapping automatically) | `.opus` |

The bitrate lists only offer the values the encoder accepts for the channel count (AC-3 needs at least 48 kb/s for 5 or more channels, for example). A format the second track cannot use is disabled and its tooltip says why: AC-3 and E-AC-3 only encode the layouts up to 5.1 (ffmpeg would silently mix 6.1 or 7.1 down, so they are refused), FLAC, AAC and Opus up to 8 channels. A sample rate the format cannot use is resampled, and the window says so: AC-3 and E-AC-3 other than 32, 44.1 and 48 kHz and Opus anything but 48 kHz are resampled to 48 kHz, AAC above 96 kHz to 96 kHz.

**Normalize** is Off by default.

- Peak: the audio is scaled so its peak is at the target (-20 to 0 dBFS, default -1.0). "True peak" (default on) measures the inter-sample (true) peak; off measures the sample peak.
- LUFS: the audio is scaled so its integrated loudness (ITU-R BS.1770 / EBU R128, gated, measured with ffmpeg's ebur128 with the channel layout so that the LFE is left out and the surrounds are weighted) is at the target (-40 to -5 LUFS, default -23). The true peak may not get above the ceiling (-10 to 0 dBTP, default -1.0): when the gain would put it there, the gain is lowered to meet the ceiling (there is no limiter) and the message after the export says so, for example "-24.6 LUFS, held back by the -1 dBTP ceiling".

With normalization the export runs twice. The first pass decodes, stretches and cuts exactly like the export but only measures (nothing is written, no temporary file); the status bar shows "Measuring (1/2)", then "Encoding (2/2)", each with its own progress, and Cancel works in both. The second pass is the normal export with one constant gain applied to the samples before they are encoded. Silent audio (or audio too short to measure for LUFS) is not changed, and the message says so. The measured values are printed with one decimal by ffmpeg, so a true-peak result can differ from the target by up to 0.05 dB (the sample peak is measured exactly).

## Reading the delay value

The delay is shown in the toolbar, in milliseconds. It is the delay of the second track after it has been stretched, so that it lines up with the original (the same convention as compare2):

- positive: delay the second track, i.e. add that much silence at its start
- negative: cut that much from the start of the second track

If your tool applies the delay before stretching, multiply it by the speed factor shown next to the frame rates. For example, with PAL to NTSC (x0.959041), a delay of +500 ms after stretching is +479.5 ms on the unstretched 25 fps track.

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
| E | Cycle the level meter: RMS, peak, hidden |
| P / O / L | Play from the mouse position (from the position line when the mouse is not over the picture): P only the second track, O both tracks mixed in the middle, L the original on the left and the second track on the right. The play button repeats the mode of the last of these keys. |
| Shift+P | Play only the original |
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

Mouse: drag moves the timeline, Shift+drag moves the segment of the second track under the mouse, the mouse wheel moves the timeline, Shift+wheel zooms the time axis, centred on the mouse pointer (pinch zoom on trackpads also works). In the overview bar, drag to scroll the timeline and click to jump to that time. Drag the dividers between the panes to resize them.

The arrow keys follow the compare2 convention: the picture moves in the direction of the arrow.

On layouts where [ and ] need AltGr (for example Hungarian: AltGr+F and AltGr+G), Shift+AltGr+F and Shift+AltGr+G move the second track. The keys right of P (the [ and ] positions on a US keyboard) also work, with or without Shift.

## Command line

```
hdsync [original] [second track]
```

opens the files given, like compare2. A project file written by Export can be given instead of the two tracks (`hdsync file.hdsync`): it opens both tracks and restores the cuts (see "The project file" below). Started from a command line, hdsync keeps the console until the window is closed and prints a short log there (opened files, cut points, export, errors); Ctrl+C in the console closes the window. On Windows 11 24H2 and later no console window opens when it is started from Explorer; on older Windows a console window may flash up briefly.

`hdsync --get-tools` (`-gt`) downloads ffmpeg, ffprobe and sox, the ones that are missing or out of date, shows the progress and exits (exit code 0 if everything is fine, 1 if something failed). `hdsync --get-tools --force` downloads all of them again. See [Requirements](install.md#requirements).

`hdsync -h` (`--help`) shows all options. The graphics settings can be given on the command line too, and override the environment variables: `-wb` (`--wgpu-backend`) chooses the backend like `WGPU_BACKEND`, `-wp` (`--wgpu-power`) `low`, `high` or `none` like `WGPU_POWER_PREF`, and on Windows `-wd` (`--wgpu-dx12-present`) `visual` or `hwnd` like `WGPU_DX12_PRESENTATION_SYSTEM`. See [Troubleshooting: graphics backend](install.md#troubleshooting-graphics-backend).

