# hdsync 0.25.0 - 2026.12.31.:
- unsaved changes: hdsync asks whether to save the project before it closes, and before another second track, another project, Swap tracks or Close tracks replaces the work; undoing back to the saved state counts as saved
- closing the window while an export runs asks whether to stop the export or keep exporting
- export: the file is written under a temporary name (`<output>.hdsync-part`) and renamed when it is complete, so a failed or cancelled export no longer destroys an older file of that name
- export: choosing one of the opened files as the output is refused (it was overwritten while it was being read); the same goes for the project file
- macOS: `config.toml` is now in `~/Library/Application Support/hdsync` instead of inside the app, where every update deleted it; the install script keeps the old settings, but updating from 0.24.0 or older with the built-in update still loses them one last time
- a `config.toml` that cannot be read is copied to `config.toml.bak` and a message says so; before, the settings were silently replaced by the defaults
- the sound device is opened in the background: a slow or stuck device no longer freezes the window when something is played
- Linux and macOS: Ctrl+C in the terminal closes the window normally, so the settings are saved and unsaved changes are asked about; a second Ctrl+C ends the program at once
- keys that change the edit (Delete, C, Shift+arrows, Ctrl+Z, ...) and Esc no longer act on the tracks while a menu or dropdown is open
- Windows: an empty or unknown `WGPU_BACKEND` is ignored and the default graphics backend is used

# hdsync 0.24.0 - 2026.12.28.:
- View > Language: the program is available in Hungarian, German, Spanish (Spain and Latin America), Catalan, French, Italian, Polish, Czech, Slovak, Portuguese (Brazil), Romanian, Turkish, Vietnamese, Russian, Ukrainian, Japanese, Korean, Simplified Chinese and Traditional Chinese besides English (the default), and the menu shows a flag next to each language; it changes at once, without a restart; saved in the config (`language`) and kept by Reset to defaults; the command-line help, project files and the changelog stay in English
- View > Font: a font without the characters of the chosen language is greyed out and Inter + JetBrains Mono is used meanwhile, your choice being kept; Japanese, Korean and Chinese are shown with bundled Noto Sans CJK subsets (the system's CJK font covers other characters, e.g. in file names), and the Language menu scrolls when the window is low; the README has a table of which font supports which language
- the stretch modes are called Resample (sox speed), Time-stretch (sox tempo) and Untouched, and each has a tooltip that says what happens to the length and the pitch
- new developer script `startbuild.py`: starts the release build on GitHub (or follows the one already running), shows its jobs and steps live, and restarts failed jobs and those GitHub found no free machine for

# hdsync 0.23.0 - 2026.12.21.:
- frame-based editing: while C waits for a click, the cut line under the mouse is drawn where the cut will really be, on the second track's frame boundary, not at the mouse
- frame-based editing and export also work with a DTS core second track (512-sample frames, 10.67 ms at 48 kHz), re-encoded with ffmpeg's experimental DTS encoder at the same frame size (a source frame size that is not a multiple of 4 bytes, like the 2013 bytes of 1509.75 kbit/s, is padded with zero bytes), with the informational header fields (encoder revision, dialog normalization, copy history, source PCM resolution) set to the source's and the other differences listed in the report; DTS-HD (MA, HRA), DTS Express, DTS:X, DTS-ES with extension audio, 96/24, 14-bit and little-endian DTS and frames with CRC words are refused (a DTS-HD MA track can be decoded to WAV/W64 and edited losslessly instead); the re-encoded frames carry no DRC if the source has embedded dynamic range (the export window and report say so); for DTS with the predictor history flag (ADPCM prediction) a frame is only copied when the 992 samples before it are the source's too, so the frames after a hard join, gap, fade or crossfade are re-encoded as well
- Untouched mode: the fps "from" and "to" fields, the arrow, the speed factor and the NTSC warnings are hidden (nothing is stretched there; their values are kept)
- frame-based editing: the Pitch button is hidden (the pitch is not used there)
- frame-based editing: a new Copy fills toggle next to the Frame-based button copies the fills from the original frame for frame from the original track's stream instead of re-encoding them; only the crossfades into and out of a fill (and the frames the planner requires anyway) are re-encoded. It needs the original to have the same codec (AAC: both LC), sample rate, frame length, channel count and layout as the second track (no downmix) and its frames to line up with the output's (within half a sample; the disabled toggle's tooltip gives the reason); a different bit rate or dialnorm is allowed and only reported. While it is in effect the original's gain and compressor are set neutral (0 dB, compressor off, as one undo step "copy fills from original") and the whole Original button is greyed out. The frame strip shows these frames grey like other copied frames ("copy of original frame"), the export window counts them, the export extracts the original's stream to `<output>.hdsync-orig-frames.tmp`, and the report says how many frames were copied from the original and what differs between its frames and the second track's (e.g. "640 kbps vs 448 kbps, dialnorm -27 vs -31"); saved in the config (`frame_copy_fills`) and the project
- frame-based editing: the Frames button is now called Frame-based; the copy/re-encode strip has its own band above the panes (the panes move down while Frame-based is on), is shown at every zoom level (per pixel column when frames are narrower than 6 pixels), and re-encoded frames alternate two amber shades like the grey copies
- releases are announced on Telegram by the build workflow (two channels, secrets TG_TOKEN, TG_CH1 and TG_CH2; a failed post only gives a warning)
- frame-based editing: the frame strip's tooltip shows the frame number and the status on two lines

# hdsync 0.22.0 - 2026.12.21.:
- Original popup: "Match to second track" no longer measures the whole timeline at once: the button waits for two clicks in the comparison, the start and the end of the range to match, whatever the action Mode is; in between, the range is shown from the start to the mouse with its length, and the view can be zoomed and scrolled to reach the end; Esc or the button again cancels
- Untouched mode: a new Frames button in the toolbar switches on frame-based editing for an AC-3, E-AC-3 or AAC-LC second track (not HE-AAC, E-AC-3 with Atmos, dependent substreams or several programs, AAC with a program config element, or an AC-3/E-AC-3 rate other than 32, 44.1 and 48 kHz; the disabled button says why): delays move in whole frames (32 ms for AC-3 and E-AC-3 at 48 kHz, 21.33 ms for AAC), cuts land on frame boundaries, the delay search result snaps to frames, the pitch is not used; switching it on snaps the edit (one undo step, "snap to frames"); saved in the config (`frame_based`) and the project
- frame-based editing: zoomed in far enough (a frame at least 6 pixels wide), the frame boundaries are drawn and a strip at the top shows which output frames are copied and which are re-encoded (hover for the source frame); the status area shows the frame length; the time grid's lines are hidden then, so only the frame lines show
- frame-based export: writes a raw .ac3 / .eac3 / .aac stream that copies the second track's frames unchanged and re-encodes with ffmpeg only the frames that differ (gaps, fades, crossfades, fills, delay silence, and the frame before a hard join, since a frame's audio reaches into the next one); re-encoded frames get the source's bitrate, frame size and header fields (dialnorm, bsmod, mix levels, Dolby Surround, room type, Lt/Rt-Lo/Ro levels, ...) but no DRC, which ffmpeg cannot write; with a delay at the start the first frame is a (near-)silent frame of the file itself (the quietest one if there is none), so tools like MediaInfo read the file's own header; a report lists the copied and re-encoded frames, the first frame used and any header field that differs

# hdsync 0.21.0 - 2026.12.18.:
- the update check takes the new version from the latest GitHub release (offered only once it has the file for this platform), not from the changelog on main, so a version is not announced before its build is out; the update window's notes stop at that release, so pending changes do not show
- toolbar: a new Command button next to Export shows the `ffmpeg | sox_ng` command that makes the same stretch and pitch as set in hdsync (without the delay, cuts and gaps), coloured and with a Copy button; a checkbox shows the full paths of the binaries (remembered as `command_full_paths`)
- buttons and menu items with an icon (e.g. Match to second track, Export... in the export window) have the same text colour as the other buttons and light up under the mouse; their text was grey, as if they were disabled
- export window: Peak normalization has no True peak option any more, it always uses the sample peak, and its default target is -3 dBFS (was -1); a saved target of exactly -1 from an older version becomes -3

# hdsync 0.20.0 - 2026.12.17.:
- View > FFT window: the choices are 10, 20, 30, 40, 60, 80, 100 and 120 ms (were 21, 32, 43, 64, 85 and 128), the default is 40 ms (was 43); a saved window that is no longer offered moves to the nearest choice (43 to 40); every choice is a different window: the size was rounded to a power of two, so some were the same (32 ms was 43 ms at 48 kHz), now it is the nearest fast FFT length (factors 2, 3 and 5 only), e.g. 1920 samples for 40 ms at 48 kHz
- the status area shows the FFT window in use next to the time per pixel (e.g. "40 ms FFT", or the shortened one while zoomed in)
- View > FFT window: "Shorter FFT window when zoomed in" (on by default): the zoom caps the spectrogram's window at the menu choice that looked the sharpest there: 40 ms at 1.25 ms/px, then 30, 20 and 10 ms further in, and 60, 80 and 120 ms further out, so 30 and 40 ms both give 20 ms at 0.31 ms/px and the 60 ... 120 ms windows already shorten at 5 ... 2.5 ms/px, so onsets and cuts get sharper in time instead of staying smeared over the whole window; frequency detail is lower then; the level meter and the delay search follow it; the menu shows the window in use, e.g. "40 ms (now 20 ms)"
- the timeline ends where the later track ends (the second track as heard, with its delay and stretch), not always at the original's end: a longer second track can be scrolled, played and reached with End and 1 ... 9 to its end
- toolbar: the Cut button is removed (C cuts); the cut settings button has the scissors icon instead of the sliders and lights up while C waits for a click
- the mouse wheel left and right of the spectrogram (the Hz gutter and the scrollbar / note column) scrolls the frequency axis by a fifth of the visible range per notch, however far it is zoomed in (the scrollbar's wheel did a fixed pixel step); Ctrl+wheel there zooms the frequency axis around the mouse

# hdsync 0.19.0 - 2026.12.15.:
- the comparison shows a thin dashed line in each track's colour where its audio starts and ends on the timeline (the second track's with its delay and stretch; a hidden track has none); the dashes are 20% line and 80% gap, and the second track's are shifted by half, so both show when they fall on the same place
- the 0 key goes to the start (like Home), so 0 ... 9 go to 0%, 10% ... 90%; it went to the end before
- File > Open video for preview... (and dropping or opening a video-only file) switches the video preview on if it is off; opening a project does not
- Tools setup: when the built-in player is selected, a yellow note says it is experimental (smooth on Windows with H.264, laggy on macOS, untested on Linux) and recommends mpv

# hdsync 0.18.0 - 2026.12.15.:
- pitch setting for the second track in Resample and Untouched mode: the Pitch button after the speed factor shows the sox pitch value in cents and how many percent higher or lower it sounds (in Resample mode compared to both the resampled sound and the second track at its own frame rate); the value can be set in cents or percent, is heard while playing, shifts the second track's spectrogram, is exported with sox `pitch`, is saved in the project and can be undone; it is greyed out and not used in Time-stretch mode
- Pitch popup in Resample mode: when the pitch is within 0.1% of the second track's original speed, a yellow note suggests switching to Time-stretch
- Match pitch to original (T, or the button in the Pitch popup): measures the pitch difference around the mouse over the same range as the delay search and sets the pitch to match; it compares the two tracks moment by moment, so the delay has to be found first
- video preview from a separate video file, for an original whose audio and video are not in one file: File > Open video for preview..., or drop or open a file that has video but no audio together with or after the original; it replaces the original's own video in mpv and the built-in window, is assumed to start together with the original's audio, is saved in the project and is closed with the original
- new Mode button next to the cut settings (replacing "Cut where you click / at the position line"), for C, S (also Shift+S, Ctrl+S) and T: "Action where you click" (the default: the key waits and the next click in the comparison cuts, searches or matches the pitch there; the same key again or Esc cancels), "Action at mouse position" (at once at the mouse, at the position line when the mouse is not over the comparison) and "Action at position line"; the old `cut_at` setting is taken over
- while S or T waits for a click, the range that will be compared is shaded under the mouse (cyan for S, violet for T), with a line at its middle and at both edges, and the mouse wheel makes it larger or smaller (64 to 4096 columns, remembered as `search_window_columns`); the delay search and Match pitch use that range; after S or T acts (in every mode) the same highlight is shown where it acted and fades out in a second, instead of the old flash
- toolbar: in a narrow window the Pitch button moves to the next line like the other groups instead of being cut off (the groups wrap one by one, the status stays on the right of the last line)
- Tools menu: Clear cache folder shows the folder's size, e.g. "Clear cache folder (8.89 GiB)"; it is measured in the background when the menu opens
- documentation: the README describes the video preview (mpv or the built-in window)

# hdsync 0.17.0 - 2026.12.14.:
- Tools setup: the automatically found mpv location is shown as text that can be edited by hand (Enter or clicking elsewhere applies it, Esc cancels, the Automatic button goes back); when no mpv is found at the entered location, it says so and shows which one is used instead
- Tools setup: Decoding is greyed out while mpv is the player, because it is only for the built-in window
- Reset to defaults also resets the original's gain and compressor (DRC); this can be undone
- the original's gain and compressor (DRC) no longer carry over to the next film: they go back to the defaults when all files are closed or another original or second track is opened; projects open with their saved values
- Tools setup: the decoder of the built-in window is shown next to the Decoding setting ("now: Direct3D 12") as soon as there is a picture, instead of in a line of its own that mostly showed "-"
- Windows: fixed the slightly squeezed picture of the built-in window with graphics card decoding (1080p and other sizes that are not a multiple of 16)
- the built-in video window can be moved by dragging the picture, like mpv's

# hdsync 0.16.2 - 2026.12.14.:
- Match to second track is more accurate: loudness is measured the way it is heard (K-weighting, as in LUFS), a compressor that is too weak is chosen less often, and the gain is corrected at the end with the real compressor

# hdsync 0.16.1 - 2026.12.14.:
- the original's gain and compressor (DRC) are now heard whenever the original plays (alone, mixed or on the left side), not only in the gaps filled from it; the export does not change

# hdsync 0.16.0 - 2026.12.14.:
- gaps filled with Repeat: the audio before the gap is now copied into it with a crossfade at both ends, like the fill from the original (before, the next segment was started earlier, with one crossfade at the start of the gap); the crossfade can be set per gap and for new gaps (0 to 2000 ms, default 10 ms; it was fixed at 5 ms). Projects made by older versions keep their 5 ms, but their Repeat gaps use the new method too
- gaps filled with Repeat: the number of repeats can be set (default 1): the copied audio gets shorter and plays that many times, crossfaded each time (110 ms gap, 10 ms crossfade, 2 repeats: the last 70 ms twice); it is limited so that the crossfades do not overlap, and raising the crossfade lowers it when needed
- gaps filled with silence: the default fade-out and fade-in is 10 ms instead of 5 ms; a saved setting that is still the old default changes to 10 ms too
- each track can be hidden in the spectrogram, level meter and waveform with the eye on its label; H or the View menu does the same (H: the original); gaps filled from the original stay visible, and playback and export do not change
- segments can be deleted: Del removes the segment under the mouse and leaves a gap, Shift+Del also moves the segments after it earlier by its length; both are in the Edit menu too. Removing a cut moved from Del to Ctrl+Del. Projects with deleted segments do not open in 0.15.0 and older
- video preview (View menu or V) when the original has video: it opens in mpv, muted, with the sound from hdsync; both timelines stay together: jumping, pausing and playing in mpv does the same in hdsync, and moving the position line moves mpv. No files are needed in mpv's folder; mpv is found in PATH or can be set in Tools setup
- built-in video player for when mpv is not installed (or chosen in Tools setup): a separate window that keeps the shape of the video, in sync with the sound; the last picture stays when playback stops. Decodes on the graphics card, or on the processor if that fails or is chosen. It also shows the second track's video if only that has one
- files and projects are opened in the background, so the window no longer freezes while a slow disk is read
- Space plays from the position line until it is stopped (or the end is reached); the position line follows, and changes to cuts and delays are heard while it plays
- Windows: a larger sound buffer (80 ms) and a higher priority for the sound, so playback has no gaps while the picture is being redrawn

# hdsync 0.15.0 - 2026.12.13.:
- everything kept for the program's old name, pitchcompare, is gone: `.pitchcompare` projects no longer open, the old cache folder is not taken over, and `pitchcompare` is no longer accepted as a `color_scheme` (`.hdsync` projects of every version still open)
- releases only contain the three hdsync files; pitchcompare 0.8.0 and older can no longer update themselves, install hdsync instead

# hdsync 0.14.0 - 2026.12.13.:
- Linux: the window size is remembered on Wayland too
- installer (Linux, macOS): when the program's folder is only on the running session's PATH and not in the shell's startup file, it is added there, so hdsync is still found after the next login
- installer: the summary shows the created shortcuts (Linux: the menu entry `hdsync.desktop`; Windows: the Start menu and desktop shortcuts); after adding to PATH the Linux and macOS installer only says to open a new terminal

# hdsync 0.13.0 - 2026.12.12.:
- scrolling: the picture is drawn 10% wider than the view on both sides, so a small scroll shows finished columns at once instead of an empty strip, and scrolling by a fraction of a pixel reuses the computed columns instead of calculating all of them again
- documentation: the project file description moved to `docs/project_file.md`; saved projects link to the new place, older projects still open (0.12.0 and older cannot open projects saved by this version)

# hdsync 0.12.0 - 2026.12.12.:
- tools: ffmpeg, ffprobe and sox are downloaded to a `tools` folder next to hdsync on Windows and on macOS outside the app bundle too, as on Linux (the macOS app keeps using `~/Library/Application Support/hdsync/tools`); tools already next to the program are moved there once at startup, unless `ffmpeg_path` or `sox_path` points into that folder
- tools: ffmpeg, ffprobe and sox are handled as one set: the start screen says "Tools were not found" with the Tools setup button when any of them is missing (also when only sox is), and the message about it in the bottom bar at startup is removed; Tools setup has one button for all three (Download, Update or Download again, and Cancel while it runs) instead of one per tool; without sox everything works except exports with Resample or Time-stretch
- the Tools setup button in the message bar (shown when an export needs sox) opens the window, it did nothing before
- gaps filled from the original: a "Match to second track" button in the Original popup sets the gain, and the compressor's threshold and ratio when it clearly helps, so that the original's level behaves like the second track's; it measures up to 400 s where both tracks play, takes a second or two, keeps knee, attack and release, can be undone, and says when loud peaks would go over full scale
- toolbar: when Cut, cut settings and Export do not fit on the first line, they share the second line with the position, delay and window text (or get their own line when both do not fit); that text stays right-aligned on whichever line it is; all controls of a line are centred vertically
- frequency presets: the 4k/8k/16k/24k buttons left of the spectrogram have the same width and a small gap above them, and the strip they are in is wider, so the Hz labels next to the buttons are no longer left out
- window titles are centred on the whole window, not on the space left of the close button
- Help: Tools setup is removed (it is in the Tools menu); About: the description is updated and the ffmpeg and config paths are removed
- documentation: the README has a short list of what hdsync does, a link to hdaudio-tools and a new screenshot (WebP)

# hdsync 0.11.0 - 2026.12.11.:
- decoding: on-demand decoding is removed; every file is decoded upfront into a cached mono mixdown at the file's own sample rate (no rate option anymore; `decode_mode` and `upfront_rate` in `config.toml` are ignored)
- decoding: when the original and the second track have different channel counts, the original is decoded the way the export brings it to the second track's channels and then folded to mono like the second track, so the gaps filled from it sound at the same level in playback (and look the same in the spectrogram) as in the export; before, a 5.1 original's fills in a 2.0 export were about 7.6 dB louder than in playback; each variant is cached separately
- downmix of the original: when a 5.1 (or larger) original meets a second track with fewer channels, a window asks whether to use ffmpeg's own conversion or the Dolby coefficients; until you choose, the original is not decoded or drawn (its label says it is waiting for the downmix choice; playback, search and export leave it out), so it is decoded only once, the way you chose; the choice is saved in the project file (`original_downmix=ffmpeg|dolby`, no question when it is there) and is asked again when the original or the second track is opened again; an original with fewer channels than the second track uses ffmpeg without asking; the global "Gap original fill downmix" option and `fill_downmix` in `config.toml` are removed (ignored if present)
- decoding cache: the mixdowns are stored as mono 16-bit WAV files (`<name>-<hash>.wav`, can be opened in any audio player or editor) instead of headerless `.s16` files; an old `.s16` is replaced by its `.wav` the next time the file is opened (decoded once more); a mixdown too long for a WAV file (over 4 GB) is not cached
- the Decoding menu is renamed to Tools (it holds Tools setup… and Clear cache folder)
- track labels: file name, then codec, layout and sample rate in readable form (e.g. "E-AC-3 · 5.1 · 48 kHz", "PCM 24-bit · stereo · 48 kHz", DTS with its profile such as DTS-HD MA), and for an original matched to the second track how it is matched (e.g. "→ stereo (Dolby downmix)"); the mixdown rate ("48 kHz mono") is no longer shown; the same format is used in the "Opened …" message, the stream picker and the downmix question
- View -> Normalize tracks is removed, with the peak and loudness measurement while decoding and the `.peak` files in the cache (`normalize`, `normalize_peak_db` and `normalize_lufs` in `config.toml` are ignored)
- narrow window: the toolbar's Cut, cut settings and Export move to a second line together when they do not fit next to the stretch mode and frame rates; in the bar below the spectrogram the playback controls move to a second line first, then the pane checkboxes, using more lines when needed, so no group is cut off unless it is wider than the window on its own; the bar uses the window's full width, so showing or hiding a pane never makes it wrap
- frequency axis: View -> Frequency axis and the Frequency -/+ buttons of the bottom bar are removed; a button under the "Hz" label (a straight line or a logarithmic curve on a button background, showing the current scale) switches between linear and logarithmic, and the zoom + / - buttons sit at the bottom of the frequency scrollbar, which is twice as wide (16 px); the 4k/8k/16k/24k presets moved from the bottom bar into the spectrogram's left gutter under its buttons (a single "kHz" button with a menu of the four when the pane is too short for all of them), and a preset above an open track's range says so when hovered
- level meter: a button under the "dB" label (the logarithmic curve for the dB scale, a straight line for linear) switches between the dB scale and a linear amplitude scale (lines at 0.75, 0.5 and 0.25, labelled in dB; `meter_linear` in `config.toml`)
- dragging, scrolling and zooming move the timeline only when the pointer is over the panes, not over the labels and buttons at the left, the frequency scrollbar and note names at the right or the bar below
- waveform pane: a third pane under the spectrogram and level meter shows both tracks' waveforms overlaid in their colours (the edit, stretch and fills drawn like in the spectrogram), with its own height divider, a -6 dB scale and the amplitude in dBFS in the readout; it is computed from a small min/max summary of each mixdown, so it stays fast at any zoom
- panes: Spectrogram, Level meter and Waveform checkboxes in the bar below the spectrogram show or hide each pane (at least one stays visible); a flip button for the spectrogram and the level meter (a mirror symbol whose filled triangle shows the orientation; the waveform is always drawn the normal way up) sits in the left gutter under its lin/log button, and the "Hz", "dB" and "wave" labels with their buttons stay at the top of the pane when it is flipped; the lin/log and flip buttons are square; the panes can be put in any order by dragging their label ("Hz", "dB", "wave") up or down, and View -> Layout is removed (`pane_order` in `config.toml`; an old `meter_on_top = true` becomes the level meter above the spectrogram); View -> Level meter offers RMS and Peak, E cycles RMS, Peak and hidden (`show_spectrogram`, `show_level_meter`, `show_waveform`, `waveform_flip` and `waveform_fraction` in `config.toml`; `envelope = "off"` becomes a hidden level meter)
- level meter: the readout at the top right shows the level under the mouse pointer in dB (read off the meter's scale) when it is over the level meter, like it shows Hz over the spectrogram
- note marks: hovering the note ticks at the right edge of the spectrogram (or the note names right of the frequency scrollbar) picks the nearest note (any semitone), draws its line across the whole spectrogram and shows its name and frequency (e.g. "A4  440.0 Hz") at the right edge
- playback: O (only where the tracks differ) and L (only where they match) are removed; the keys now choose what is played: P only the second track, O both tracks mixed, L the original on the left and the second track on the right, Shift+P only the original (Ctrl+P is gone); the play button repeats the mode of the last key, and the play mode dropdown is removed (the keys are listed in the Playback menu under Length and in F1)
- spectrogram: 10% of the visible width on both sides is computed in the background after each picture, so scrolling shows ready columns sooner; the column cache drops the least recently used columns instead of clearing everything when it is full
- gaps filled from the original: the original track has a gain and a dynamic range compressor (threshold, ratio, knee, attack, release; off by default) that apply to every original fill, in playback and in the export; set them with the Original button next to the playback controls (it shows the gain and whether the compressor is on, e.g. "Original +9.2 dB · DRC"); the level meter and waveform show the original track and its fills with the gain and the compressor applied, the spectrogram the fills (the original itself stays unchanged there for the pitch comparison); changes can be undone, and they are saved in the project file (`original_gain_db`, `original_drc` and the `original_drc_*` keys; older project files load with the defaults); the compressor listens to the original's mono mixdown, the gain comes after it, and the spectrogram shows only the gain
- export: Ctrl+E, File -> Export audio and project... and the Export button open an Export window first: format WAV (16-bit with triangular dither, 24-bit or 32-bit float), FLAC (16/24 bit, compression level), AC-3 and E-AC-3 (bitrate, dialnorm; up to 5.1, other sample rates are resampled to 48 kHz), AAC (.m4a) or Opus (bitrate); formats the second track's channels cannot use are greyed out with the reason; normalize Off, Peak (target dBFS, true or sample peak) or LUFS (integrated loudness target with a true-peak ceiling; when the ceiling holds the gain back, the finished message says so); normalizing measures the whole export first without writing anything (ffmpeg ebur128) and then encodes it with one gain; the settings are kept in `config.toml` (`export_*` keys)
- export: every export counts the samples over full scale in what it writes; when there are any, the finished message is a warning with the count and the peak ("clipped" for WAV 16/24-bit and FLAC, "over full scale" for 32-bit float WAV and the lossy formats, which clip when played) and what to lower
- gaps filled from the original have no level of their own any more, only a crossfade: the Original button's gain and compressor set how loud every fill is (the level of older projects' gaps is ignored)
- the menu next to the scissors button stays open while you change its settings and closes on a click outside it or Escape
- playback: the Original and Second track volumes are removed from the Playback menu (each track plays at its own level, and the `.settings` files they were kept in are no longer used); a volume slider next to the Playback button sets the level of everything you hear, also while playing, from -40 to 0 dB (its dB value has a fixed width, so the controls next to it stay in place while you slide; a click on the speaker mutes and unmutes playback, keeping the level (the slider and its value are greyed out while muted, and hdsync always starts unmuted), a double click on the slider goes back to 0 dB; `play_volume_db` in `config.toml`); it does not change the export
- playback: with the compressor on, it starts running before the play position (10 x (attack + release), 1 to 30 s, never before the start of the file), so the fills sound from the first moment as they will in the export
- install scripts: `.hdsync` project files are associated with hdsync, so double-clicking one opens it: Windows registers the file type for the current user, Linux adds a MIME type (`application/x-hdsync-project`) and lists it in the desktop entry, macOS registers the app, whose Info.plist now declares the type
- macOS: project and audio files opened from Finder (double click, dropped on the Dock icon, `open file.hdsync`) are opened like files dropped on the window, also when hdsync is not running yet
- documentation: the README is short now (description, screenshot, install commands, credits); the manual, the install details and the `config.toml` reference moved to `docs/manual.md`, `docs/install.md` and `docs/configuration.md`
- install scripts: the Linux menu entry's comment and the Windows shortcut's description now read "Sync a dub to the original audio track"

# hdsync 0.10.2 - 2026.12.10.:
- note marks: anchored on A (the note of the chosen reference pitch, 440 or 432 Hz) instead of C: the A notes are always marked and named, and more notes are named wherever there is room (E, then the other white keys, then the sharps), so a crowded part of the axis no longer limits the rest; a small tick for every note when they are far enough apart

# hdsync 0.10.1 - 2026.12.10.:
- Linux/macOS install script: adds the program's folder to PATH in the shell's startup file (`~/.bashrc`, `~/.zshrc`, fish's `conf.d/hdsync.fish` or `~/.profile`, macOS: `~/.bash_profile` for bash), like deew's installer, instead of a symlink (Linux) or a launcher script (macOS) in `~/.local/bin`; the old symlink or launcher is removed; `--no-path` leaves PATH unchanged
- Linux: downloaded tools (ffmpeg, ffprobe, sox) are saved in the `tools` folder next to hdsync (`~/.local/share/hdsync/tools`), so they are not on the PATH; the install script moves tools from the old place there; the Tools setup mode is now called "Download to the tools folder"

# hdsync 0.10.0 - 2026.12.10.:
- Windows: the window contents no longer jitter while the window is resized; DX12 now shows its frames through DirectComposition (`WGPU_DX12_PRESENTATION_SYSTEM=hwnd` switches back to the older swap chain)
- command line: the graphics settings as options, overriding the environment variables: `-wb`/`--wgpu-backend` (`WGPU_BACKEND`), `-wp`/`--wgpu-power` (`WGPU_POWER_PREF`) and on Windows `-wd`/`--wgpu-dx12-present` (`WGPU_DX12_PRESENTATION_SYSTEM`)
- command line: `-h`/`--help` is colored like deew's (no colors when the output is not a terminal or `NO_COLOR` is set); wrong options print the usage and `hdsync: error: …`
- command line: the version is shown with `-v` (was `-V`) or `--version`
- Download tools: ffmpeg and ffprobe download again on Windows and Linux ("no stable win64 GPL build in the latest BtbN/FFmpeg-Builds release"): the builds are taken from the release tagged `latest` of FFmpeg-Builds/FFmpeg-Builds (the repository's new name), since GitHub's latest release is now a dated autobuild with differently named files
- Windows: `hdsync.exe` started from a WSL terminal prints its output there (help, version, tool downloads and the log while the window is open); before, nothing was shown because the console was released at startup
- Decoding -> "Tools setup…" (also in Help, the welcome box and the message bar) replaces "Download tools…", "ffmpeg folder…" and "Find ffmpeg automatically": one window to find ffmpeg, ffprobe and sox automatically, set them up manually (ffmpeg/ffprobe folder and sox file) or download them next to hdsync and use only those; it also shows which tools are in use (`tools_mode` = `auto`, `manual` or `downloaded` and the new `sox_path` in `config.toml`; an earlier `ffmpeg_path` keeps working as manual)
- Tools setup: the window can be moved, and the versions and paths in the downloads table no longer wrap into a narrow column
- Decoding: "Clear cache folder" is at the bottom of the menu
- menus stay open when an option is changed (decoding mode, theme, scaling, frequency axis and the others); actions still close them
- View -> "Icons" replaces "Icon colors": Icons with colors, Monochrome icons or No icons (`icons` = `colored`, `monochrome` or `none` in `config.toml`; `icon_colors = false` becomes monochrome)
- small text (paths, hints, notes in menus and windows) is only slightly smaller than normal text
- music note marks at the right side of the spectrogram, labelled as densely as they fit; View -> "Note marks": A = 440 Hz (default), A = 432 Hz or Off (`note_marks` in `config.toml`)
- scrolling and zooming: the spectrogram moves together with the time ruler, grid and lines instead of lagging behind until the new picture is ready
- Windows install script: also creates a desktop shortcut (`-NoShortcut` / `HDSYNC_NO_SHORTCUT=1` skips both shortcuts)
- install scripts: shorter output like deew's installer: one "Installing hdsync X..." line with cycling dots while it downloads and installs, then where it was installed and the PATH change (Linux/macOS: whether `~/.local/bin` is on the PATH)
- install scripts: the tools (ffmpeg, ffprobe, sox) are no longer downloaded by default; `--tools` (`-Tools` or `HDSYNC_TOOLS=1` on Windows) downloads them too (on Windows the download's output is only shown when it fails); `--no-tools` / `-NoTools` are still accepted
- install scripts: start with the hdsync logo (the name in a red-yellow-green gradient over a level meter of two tracks); only shown with colors (not with `NO_COLOR` or when the output is redirected)

# hdsync 0.9.0 - 2026.12.10.:
- renamed to hdsync (repository: https://github.com/pcrlnd/hdsync); the self-update from pitchcompare 0.8.0 still works, and the cache with the per-file playback volumes is moved over on the first start
- project files are now `.hdsync` files; `.pitchcompare` files made by 0.8.0 still open
- README: how the `WGPU_BACKEND` environment variable chooses the graphics backend (e.g. when the window stays blank)
- undo and redo (Ctrl+Z, Ctrl+Y or Ctrl+Shift+Z, and the new Edit menu) for cuts, deleted cuts, segment moves, delay resets, searches and gap settings; a whole drag or quickly repeated nudges are one step; the history starts over when a second track or a project is opened
- DRC is never applied: `-drc_scale 0` is used for every decode (spectrogram, playback and both tracks in the export)
- Decoding -> "Gap original fill downmix": how the original is brought to the second track's channels when a gap is filled from it, e.g. 5.1 original with a 2.0 dub: "ffmpeg (-ac N)" (default) or "Dolby coefficients" (center and surrounds at -3 dB, LFE dropped, not normalized); saved as `fill_downmix` in `config.toml`
- the titles of the in-app windows (Keyboard shortcuts, Gap and the others) use slightly smaller text
- Download tools: Decoding -> "Download tools…" (also in Help, and offered when ffmpeg or sox is missing) downloads ffmpeg, ffprobe and sox, only what is missing or out of date, checked against their SHA-256: ffmpeg/ffprobe are the latest stable GPL builds from BtbN (Windows, Linux) and martin-riedl.de (macOS), sox is sox_ng from https://github.com/pcrlnd/sox-builds; they are saved next to hdsync (macOS app: `~/Library/Application Support/hdsync/tools`) and used right away
- command line: `hdsync --get-tools` (`-gt`) downloads the tools in the console, `--get-tools --force` downloads them again
- install scripts: `irm https://pcro.land/hdsync-install.ps1 | iex` (Windows) and `curl -fsSL https://pcro.land/hdsync-install | sh` (macOS, Linux) install or update hdsync and download the tools

# pitchcompare 0.8.0 - 2026.12.09.:
- Windows: the window is no longer blank white when used through remote desktop software such as RustDesk; the program now draws with DirectX 12 (the `WGPU_BACKEND` environment variable can still choose another backend)
- Cutting: C or the scissors button (left of Export) cuts the second track into segments
- Cutting: how C and the scissors button cut is chosen in the menu right of the scissors button: "Cut where you click" (default) switches to the cut tool, and one click on the comparison area cuts there; "Cut at the position line" cuts instantly at the position line (saved as `cut_at` = `click` or `position` in `config.toml`)
- Cutting: each segment moves on its own: Shift+arrows and Shift+drag move the segment under the mouse (the one at the position line when the mouse is not over the picture), which is highlighted; S, Shift+S and Ctrl+S search and adjust the delay of that same highlighted segment, around the mouse position (around the position line when the mouse is not over the picture)
- S, Shift+S and Ctrl+S: every search flashes its search range for a second where it searched; View -> Search range lines (`show_search_range`) is removed
- Cutting: moving a segment later leaves a gap, filled in one of three ways, set per gap (click the gap's label: the popup shows each mode with its settings under it, those the chosen mode doesn't use greyed out)
- Cutting: "New gaps default" in the menu right of the scissors button sets what new gaps get: Repeat, Silence or Fill from original with the settings shown there (editing a gap doesn't change them), or "Same as the last cut or edited gap" (`gap_default`, `gap_menu_mode`, `gap_fade_ms`, `gap_crossfade_ms`, `gap_fill_level_db` and the remembered `[gap_last]` table in `config.toml`)
- Gap mode Silence (default): the segments fade out and in around the gap, with one adjustable fade length for both sides (5 ms by default)
- Gap mode Repeat: the audio before the gap is played again, like hdcut, with a 5 ms crossfade
- Gap mode Fill from the original: the original track fills the gap, with an adjustable crossfade into and out of it (200 ms by default, so a 1 s gap plays 1.4 s of the original) and an adjustable level
- Cutting: moving a segment earlier crossfades the overlap (at least 5 ms)
- Cutting: cuts, gaps and overlaps are drawn on the spectrogram (with the real fade and crossfade curves, in the colour of the track they apply to; gap and overlap labels that would collide move down a row) and the overview bar, and the spectrogram and playback follow the segments
- Cutting: Shift+C lines the segment under the mouse up with the one before it again, Backspace jumps to the last cut and back, Delete removes the cut at the position line
- Export (Ctrl+E): stretches the second track's original file and stream (all channels, not the mixdown) with sox (speed or tempo, like the toolbar), applies the segments and writes a 24-bit WAV and a project file next to it
- Export: the Export button offers "Audio and project…" (Ctrl+E) or "Project only…" (Ctrl+Shift+E, also works without sox)
- Export: the progress is shown in a monospace font, so the percentage doesn't jump, with an ETA after the first 2 seconds
- Project file (`<second track>.pitchcompare`): it stores both tracks (path and audio stream), the stretch settings, the position and one line per cut with its place on the timeline, the delay change (gap or overlap), what fills a gap, its fade and level; drop it onto the window, give it on the command line (`pitchcompare <name>.pitchcompare`) or use File -> Open project… to get the same session back; the format is described in `project_file.md`
- Playback, like compare2: P plays from the mouse position (from the position line when the mouse is not over the picture, and with the play button), with the second track's delay and stretch; Shift+P / Ctrl+P only the original / only the second track, O and L only the parts where the tracks differ or match, Esc or Space stops; the part being played is highlighted on the spectrogram; a play button and a Playback menu (length, 5 s by default, a volume for each track from -24 to +12 dB, remembered per audio file in a `.settings` file in the cache folder) next to Steps
- Playback: a switch right of the play button sets what P, O, L and the play button play: only the second track, both tracks mixed, or the original left and the second track right (default; `play_mode` = `second` / `both` / `split` in `config.toml`)
- Playback: View -> Normalize tracks only changes the level meters, not the playback
- the keyboard shortcuts window (F1) wraps the descriptions when it is narrow, instead of scrolling sideways
- the title bars of the windows inside the program (keyboard shortcuts, gap settings, About, …) are about 30% lower
- Steps button next to Brightness: sets how far the arrows, PgUp/PgDn and [ ] move, in columns or in ms (e.g. 1 ms to line up the second track finely)
- command line: `pitchcompare [original] [second track]` opens the files given; it is a console program now, so a shell waits for it and shows a short log, and Ctrl+C closes the window (no console window stays open when started from Explorer)
- Home and newly opened files put the position line at 0 instead of around 10 s in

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
