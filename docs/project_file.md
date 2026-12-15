# The hdsync project file

Export writes `<second track name>.hdsync` (the extension and the default name are set in one place in the program; you can rename the file). It is plain text. Open it by dropping it on the window, as the only command-line argument (`hdsync file.hdsync`) or File > Open project.... Files written by 0.9.0 to 0.12.0 have the page's old address (without `docs/`) in the first line and open as well; 0.12.0 and older do not open files written by 0.13.0 or newer.

Example:

```
# .hdsync file documentation: https://github.com/pcrlnd/hdsync/blob/main/docs/project_file.md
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
#   pos (input)         in timeline,   delay,   action, (cross)fade, repeats
cut=2.0012500096857555, 00:00:02.001s, 0.5,     repeat, 0.005, 1
cut=3.5037500228732825, 00:00:04.004s, 0.49625, repeat, 0.005, 1
```

Lines starting with `#`, empty lines and unknown keys are ignored. Spaces around the fields of a `cut=` line are ignored.

## Keys

- `version`: the format version: `1`, or `2` when audio was removed (a deleted segment, see below). Any other version is refused, and versions before 0.16.0 refuse a version 2 file ("unsupported project version 2") rather than play the deleted parts.
- `start`, `end`: only in version 2, only when set. The position `u` where the first segment starts (after its first segment was deleted) and where the last one ends (after the last one was deleted). Without them the first segment starts at the beginning of the second track and the last one ends at its end. Before `start` and after `end` there is silence, with a 5 ms fade at both. `start` must be before the first cut's position and `end` after the last `next segment` (or `start` before `end` when there are no cuts).
- `original`, `original_stream`: absolute path and audio stream number of the original track. Left out when there is no original.
- `original_downmix`: `ffmpeg` or `dolby` (optional): how the original's channels are brought to the second track's when it has more of them (ffmpeg's `-ac N`, or the Dolby coefficients). A project without it makes hdsync ask when it is needed.
- `second`, `second_stream`: the same for the second track.
- `video`: absolute path of the external video for the preview (optional, only written when one is set, see the Video preview section of the [manual](manual.md)). It takes the place of the original's own video. If the file is missing when the project is opened, the message bar says so and the rest of the project opens normally. Older projects have none.
- `stretch_mode`: `resample`, `time-stretch` or `untouched`.
- `fps_in`, `fps_out`: the input and output frame rates as typed in the toolbar (`25`, `24000/1001`).
- `pos`: position of the position line, in seconds, on the second track (the input).
- `offset`: offset of the first segment, in seconds. A position `t` of the second track is at `u = t + offset` on the common timeline; the delay shown in the toolbar is `-offset`. Rounded to 1 ns.
- `original_gain_db`: gain in dB (-24 to 24, default `0.0`) of the original track, applied after the compressor: heard whenever the original plays, and used for every gap filled from it.
- `original_drc`: `on` or `off` (default `off`): the dynamic range compressor of the original.
- `original_drc_threshold_db` (-60 to 0, default `-24.0`), `original_drc_ratio` (1 to 20, default `3.0`, meaning ratio:1), `original_drc_knee_db` (0 to 24, default `6.0`), `original_drc_attack_ms` (0.1 to 200, default `10.0`), `original_drc_release_ms` (10 to 2000, default `200.0`): the compressor's settings. Like the gain they are heard whenever the original plays, and used for every gap filled from it, in playback and in the export. The compressor listens to the original's mono mixdown.

- `pitch_cents`: the pitch shift of the second track in cents (-1200 to 1200, written only when it is not `0`; a file without it reads as 0). It is what sox's `pitch` effect takes and is used in Resample and Untouched mode (the export runs `sox speed <factor> pitch <cents>`, or `sox pitch <cents>`); Time-stretch keeps the value but does not apply it. Values outside the range are clamped. Versions before 0.18.0 ignore the key and play without the shift.

The seven `original_*` keys are optional: a file without them (written by an older version) opens with the defaults. Values outside the ranges are clamped.

## Cuts

One `cut=` line per cut, in order of position, with these fields:

1. `pos (input)`: the cut position `u` in seconds, full precision.
2. `in timeline`: where the cut is on the original's timeline, `HH:MM:SS.mmms`. Only for reading and for other programs; hdsync ignores it.
3. `delay`: the offset of the segment before the cut minus the offset of the segment after it, in seconds, rounded to 1 ns. Without removed audio: positive is a gap, negative an overlap, 0 a seamless join. With removed audio the join on the timeline is the removed length plus the delay (see `next segment`), so `action` tells which it is; for `joined` the delay is minus the removed length. The offset of every segment after the first is the previous one minus this delay.
4. `action`: what happens at the join on the timeline: `repeat`, `silence` or `original` for a gap (what fills it), `overlap`, `joined` (the ends meet exactly but audio between them was removed: a plain cut, no crossfade) or `seamless` otherwise.
5. `(cross)fade`: in seconds, the one length the action uses: `silence` its fade, `original` its crossfade, `repeat` its crossfade at both ends of the copied audio and between its copies. 0.15.0 and older had a single crossfade centred on the start of the gap: they always wrote 0.005 and ignore the value when reading. `0` for `overlap`, `joined` and `seamless`.
6. `repeats`: for `repeat` lines the number of times the copied audio plays in the gap (1 to 100, always written; empty or missing means 1; anything that is not a whole number is an error). It is written as limited for the gap: the crossfades between the copies must not overlap, so at most `(a + gap + b) / crossfade - 1` (`a`, `b`: the crossfade at the two ends, shorter next to short segments). Empty for the other actions and ignored there. Up to 0.15.0 the field was called `dB` and was always empty (even older versions stored a per-gap fill level there); versions that do not know the number play one repeat.
7. `next segment` (version 2 only, then on every cut line, with a comma after `repeats`): the position `u` in seconds, full precision, where the segment after the cut starts. Equal to the first field for an ordinary cut; larger when the audio between them was deleted (that audio is never played). It must not be before the cut's position and must be before the next cut's position. A repeat copies the audio before the first field's position. Version 1 lines have 6 fields.

Example of version 2 (the second segment of three was deleted; the gap is filled with silence):

```
version=2
...
offset=0.0
#   pos (input) in timeline,   delay, action,  (cross)fade, repeats, next segment
cut=2.0,        00:00:02.000s, 0.0,   silence, 0.01, , 3.5
cut=6.0,        00:00:06.000s, 0.0,   seamless, 0, , 6.0
```

## Moving files

If a stored path does not exist, hdsync looks for a file with the same name next to the project file.
