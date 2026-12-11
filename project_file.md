# The hdsync project file

Export writes `<second track name>.hdsync` (the extension and the default name are set in one place in the program; you can rename the file). It is plain text. Open it by dropping it on the window, as the only command-line argument (`hdsync file.hdsync`) or File > Open project.... Files written by 0.8.0, when the program was still called pitchcompare, have the extension `.pitchcompare` and the first line `# .pitchcompare file documentation: https://github.com/pcrlnd/pitchcompare/blob/main/project_file.md`; they have the same content (version=1) and still open.

Example:

```
# .hdsync file documentation: https://github.com/pcrlnd/hdsync/blob/main/project_file.md
version=1
original=X:\code\hdsync\test\eng.ec3
original_stream=0
second=X:\code\hdsync\test\hun_pal_tempo.wav
second_stream=0
stretch_mode=resample
fps_in=25
fps_out=24000/1001
pos=3.0000000228732824
offset=0.0
original_gain_db=0.0
original_drc=off
original_drc_threshold_db=-24.0
original_drc_ratio=3.0
original_drc_knee_db=6.0
original_drc_attack_ms=10.0
original_drc_release_ms=200.0
#   pos (input)         in timeline,   delay,   action, (cross)fade, dB
cut=2.0012500096857555, 00:00:02.001s, 0.5,     repeat, 0.005,
cut=3.5037500228732825, 00:00:04.004s, 0.49625, repeat, 0.005,
```

Lines starting with `#`, empty lines and unknown keys are ignored. Spaces around the fields of a `cut=` line are ignored.

## Keys

- `version`: the format version, `1`. Any other version is refused.
- `original`, `original_stream`: absolute path and audio stream number of the original track. Left out when there is no original.
- `original_downmix`: `ffmpeg` or `dolby` (optional): how the original's channels are brought to the second track's when it has more of them (ffmpeg's `-ac N`, or the Dolby coefficients). A project without it makes hdsync ask when it is needed.
- `second`, `second_stream`: the same for the second track.
- `stretch_mode`: `resample`, `time-stretch` or `untouched`.
- `fps_in`, `fps_out`: the input and output frame rates as typed in the toolbar (`25`, `24000/1001`).
- `pos`: position of the position line, in seconds, on the second track (the input).
- `offset`: offset of the first segment, in seconds. A position `t` of the second track is at `u = t + offset` on the common timeline; the delay shown in the toolbar is `-offset`. Rounded to 1 ns.
- `original_gain_db`: gain in dB (-24 to 24, default `0.0`) of every gap filled from the original, applied after the compressor.
- `original_drc`: `on` or `off` (default `off`): the dynamic range compressor of the fills from the original.
- `original_drc_threshold_db` (-60 to 0, default `-24.0`), `original_drc_ratio` (1 to 20, default `3.0`, meaning ratio:1), `original_drc_knee_db` (0 to 24, default `6.0`), `original_drc_attack_ms` (0.1 to 200, default `10.0`), `original_drc_release_ms` (10 to 2000, default `200.0`): the compressor's settings. Like the gain they apply to every gap filled from the original, in playback and in the export. The compressor listens to the original's mono mixdown.

The seven `original_*` keys are optional: a file without them (written by an older version) opens with the defaults. Values outside the ranges are clamped.

## Cuts

One `cut=` line per cut, in order of position, with these fields:

1. `pos (input)`: the cut position `u` in seconds, full precision.
2. `in timeline`: where the cut is on the original's timeline, `HH:MM:SS.mmms`. Only for reading and for other programs; hdsync ignores it.
3. `delay`: the offset of the segment before the cut minus the offset of the segment after it, in seconds, rounded to 1 ns. Positive: a gap, negative: an overlap, 0: a seamless join. The offset of every segment after the first is the previous one minus this delay.
4. `action`: what happens at the join: `repeat`, `silence` or `original` for a gap (what fills it), `overlap` or `seamless` otherwise.
5. `(cross)fade`: in seconds, the one length the action uses: `silence` its fade, `original` its crossfade, `repeat` the fixed 0.005. `0` for `overlap` and `seamless`.
6. `dB`: empty; older versions stored a per-gap fill level here, which is ignored now (use `original_gain_db`).

## Moving files

If a stored path does not exist, hdsync looks for a file with the same name next to the project file.
