# Configuration

Settings are stored in `config.toml` next to the binary; in the macOS app bundle it is `~/Library/Application Support/hdsync/config.toml`. Missing keys use the defaults. If the file cannot be read, it is copied to `config.toml.bak`, the defaults are used and hdsync shows a message.

| Key | Description | Default |
| --- | --- | --- |
| `theme` | `system`, `dark` or `light` | `system` |
| `language` | language of the UI: `en`, `ca`, `cs`, `de`, `es`, `es-419`, `fr`, `hu`, `it`, `pl`, `pt-br`, `ro`, `sk`, `tr`, `vi`, `ru`, `uk`, `ja`, `ko`, `zh-hans` or `zh-hant` | `en` |
| `ui_scale` | UI scaling in percent: 80 to 150 in steps of 10 | `100` |
| `font` | `inter-jetbrains`, `ibm-plex`, `geist`, `fira` (bundled font pairs), `egui` (Ubuntu and Hack) or `system` (the system's UI and monospace fonts); a font without the characters of the chosen `language` is greyed out in the menu and Inter + JetBrains Mono is used meanwhile, the choice being kept | `inter-jetbrains` |
| `icons` | Menu and button icons: `colored`, `monochrome` or `none` | `colored` |
| `stretch_mode` | `resample`, `time-stretch` or `untouched` | `resample` |
| `frame_based` | Frame-based editing in Untouched mode (the Frame-based button): delays and cuts move in whole frames of an AC-3, E-AC-3, AAC-LC or DTS core second track | `false` |
| `frame_copy_fills` | Frame-based editing (the Copy fills toggle): fills from the original are copied frame for frame from its stream when its frames fit, instead of being re-encoded | `false` |
| `input_fps` | Frame rate the second track was made for | `"25"` |
| `output_fps` | Frame rate to compare against | `"24000/1001"` |
| `zoom` | Each column is 10 ms * 2^-zoom | `0` |
| `brightness` | Average spectrogram brightness | `32.0` |
| `envelope` | Level meter: `rms` or `peak` (an old `off` loads as `rms` with `show_level_meter = false`) | `rms` |
| `show_spectrogram` | Show the spectrogram pane (at least one pane stays visible) | `true` |
| `show_level_meter` | Show the level meter pane | `true` |
| `show_waveform` | Show the waveform pane | `true` |
| `export_format` | Export window: `wav`, `flac`, `ac3`, `eac3`, `aac` or `opus` | `wav` |
| `export_wav_bits` | WAV sample format: 16, 24 or 32 (float) | `24` |
| `export_flac_bits` | FLAC bit depth: 16 or 24 | `24` |
| `export_flac_level` | FLAC compression level, 0 to 12 | `5` |
| `export_ac3_bitrate` | AC-3 bitrate in kb/s; 0 or missing: the default for the channel count | `0` |
| `export_eac3_bitrate` | E-AC-3 bitrate in kb/s; 0: default for the channel count | `0` |
| `export_dialnorm` | AC-3 and E-AC-3 dialnorm in dB (-31 to -1) | `-31` |
| `export_aac_bitrate` | AAC total bitrate in kb/s; 0: default for the channel count | `0` |
| `export_opus_bitrate` | Opus total bitrate in kb/s; 0: default for the channel count | `0` |
| `export_normalize` | Export normalization: `off`, `peak` or `lufs` | `off` |
| `export_peak_db` | Export peak target in dBFS (-20 to 0), the sample peak; a config of 0.20.0 or older with exactly -1.0 becomes -3.0 when loaded | `-3.0` |
| `export_lufs` | Export loudness target in LUFS (-40 to -5) | `-23.0` |
| `export_tp_ceiling` | True-peak ceiling of the loudness normalization in dBTP (-10 to 0) | `-1.0` |
| `command_full_paths` | The Command popup shows the full paths of ffmpeg and sox | `false` |
| `color_scheme` | Comparison colours: `hdaudio-tools`, `hdaudio-tools-improved`, `hdsync` or `custom` | `hdaudio-tools` |
| `custom_original` | Track 1 colour of the `custom` scheme, as `"#rrggbb"` | `"#ff0000"` |
| `custom_overlap` | Colour of the `custom` scheme where both tracks match | `"#f2cc00"` |
| `custom_second` | Track 2 colour of the `custom` scheme | `"#00ff00"` |
| `log_frequency` | Logarithmic frequency axis | `false` |
| `freq_zoom` | Vertical zoom step, 0 to 10 (visible span is 2^(-n/2) of the axis) | `0` |
| `freq_scroll` | Position of the visible frequency window, 0 (low end) to 1 | `0` |
| `max_frequency` | Highest frequency shown, in Hz | `8000` |
| `note_marks` | Music note names with ticks at the right of the spectrogram: `a440` (A4 = 440 Hz), `a432` (A4 = 432 Hz) or `off` | `a440` |
| `fft_window_ms` | FFT window length in ms (10, 20, 30, 40, 60, 80, 100 or 120; 2 and 5 from older configs become 10) | `40.0` |
| `fft_window_follows_zoom` | Cap the FFT window by the time zoom (40 ms at 1.25 ms/px, then 30, 20 and 10 ms further in, always one of the window choices; longer windows already shorten at coarser zoom): more time detail, less frequency detail | `true` |
| `show_position_line` | Draw the position line at the centre of the comparison area | `true` |
| `step_unit` | Unit of `move_steps`: `columns` or `ms` | `columns` |
| `move_steps` | Steps of Left / Right, Up / Down, PgUp / PgDn and [ / ] | `[1, 10, 100, 1000]` |
| `action_at` | Where C, S and T act (the Mode button): `click` (the key waits for a click in the comparison, which does it there), `mouse` (at once at the mouse, at the position line when the mouse is not over the comparison) or `position` (at once at the position line). The old name `cut_at` (`click` or `position`) is still read | `click` |
| `search_window_columns` | Columns of the first track the delay search compares and the pitch match looks at (64 to 4096); the mouse wheel changes it while S or T wait for a click | `512` |
| `gap_default` | What new gaps get: `repeat`, `silence`, `original` (with the settings below) or `last` (the settings of the gap created or edited last) | `silence` |
| `gap_menu_mode` | The mode the menu shows while `gap_default` is `last`: the one chosen last among the first three | `silence` |
| `gap_fade_ms` | Silence at new gaps: fade-out of the left segment and fade-in of the right one in ms (0 to 500) | `10.0` |
| `gap_crossfade_ms` | Original at new gaps: crossfade length at both ends of the fill in ms (0 to 2000) | `200.0` |
| `gap_repeat_crossfade_ms` | Repeat at new gaps: crossfade length at both ends of the copy of the audio before the gap, and between its copies, in ms (0 to 2000). A config without this key (0.15.0 or older) has its `gap_fade_ms` and `gap_last.fade_ms` of exactly `5.0` changed to `10.0` when loaded | `10.0` |
| `gap_repeats` | Repeat at new gaps: how many times the copied audio plays in the gap (1 to 100; each gap limits it when it is used, so that the crossfades do not overlap) | `1` |
| `[gap_last]` | The settings of the gap created or edited last, a table with `mode`, `fade_ms`, `crossfade_ms`, `repeat_crossfade_ms` and `repeats` (1 to 100, default 1 when absent) (absent: nothing remembered yet) | absent |
| `play_seconds` | Length of the playback in seconds (0.5 to 60) | `5.0` |
| `play_volume_db` | Master volume of the playback in dB (-40 to 0; -40 is almost silent); not used by the export | `0.0` |
| `play_mode` | What P and the play button play: `second` (only the second track), `both` (both mixed in the middle) or `split` (original left, second track right) | `split` |
| `meter_fraction` | Fraction of the height used by the level meter (0.05 to 0.6) | `0.15` |
| `waveform_fraction` | Fraction of the height used by the waveform (0.05 to 0.6) | `0.20` |
| `low_frequencies_at_top` | Low frequencies at the top of the spectrogram | `false` |
| `meter_grows_down` | Level meter bars grow downward from the top edge | `false` |
| `meter_linear` | Level meter with a linear amplitude scale instead of dB | `false` |
| `pane_order` | Order of the panes from top to bottom: `spectrogram`, `level_meter` and `waveform`, each exactly once (anything else resets it); set by dragging a pane's label | `["spectrogram", "level_meter", "waveform"]` |
| `meter_on_top` | Removed, not written any more. Only read when there is no `pane_order`: `true` gives `["level_meter", "spectrogram", "waveform"]` | |
| `tools_mode` | How ffmpeg, ffprobe and sox are found (Tools > Tools setup…): `auto` (the tools folder, next to the program, PATH, Homebrew), `manual` (`ffmpeg_path` and `sox_path`) or `downloaded` (only the tools folder). A config without it gets `manual` if `ffmpeg_path` is set, else `auto` | `auto` |
| `ffmpeg_path` | Manual mode: the folder of ffmpeg and ffprobe, or ffmpeg's file (remembered in the other modes) | `""` |
| `sox_path` | Manual mode: sox's file or its folder; empty means sox is searched automatically | `""` |
| `last_dir` | Last folder used in the open dialog | `""` |
| `window_width` | Window width | `1400.0` |
| `window_height` | Window height | `820.0` |
| `video_preview` | The video preview (mpv or the built-in window) is on (View > Video preview, V) | `false` |
| `video_player` | The program that shows the video: `"mpv"` (hdsync starts it itself; the built-in window is used where it is not found) or `"builtin"` | `"mpv"` |
| `mpv_path` | mpv's file or folder; empty: found automatically (PATH, the registry on Windows, Homebrew and the usual folders) | `""` |
| `video_decoding` | Decoding of the built-in video window: `"gpu"` (the graphics card first, the processor when that fails) or `"cpu"` (the processor only) | `"gpu"` |
| `video_width` | Width of the video window at 100% scaling, in pixels | `640.0` |
| `video_height` | Height of the video window at 100% scaling, in pixels | `360.0` |
| `video_x` | Position of the video window (left edge, at 100% scaling), only written where the system reports window positions (not on Wayland); absent: the system places the window. A position that is not near the main window's screen is not used | absent |
| `video_y` | Position of the video window (top edge), see `video_x` | absent |

