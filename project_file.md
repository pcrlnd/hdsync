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
#   pos (input)         in timeline,   delay,   action, (cross)fade, dB
cut=2.0012500096857555, 00:00:02.001s, 0.5,     repeat, 0.005,
cut=3.5037500228732825, 00:00:04.004s, 0.49625, repeat, 0.005,
```

Lines starting with `#`, empty lines and unknown keys are ignored. Spaces around the fields of a `cut=` line are ignored.

## Keys

- `version`: the format version, `1`. Any other version is refused.
- `original`, `original_stream`: absolute path and audio stream number of the original track. Left out when there is no original.
- `second`, `second_stream`: the same for the second track.
- `stretch_mode`: `resample`, `time-stretch` or `untouched`.
- `fps_in`, `fps_out`: the input and output frame rates as typed in the toolbar (`25`, `24000/1001`).
- `pos`: position of the position line, in seconds, on the second track (the input).
- `offset`: offset of the first segment, in seconds. A position `t` of the second track is at `u = t + offset` on the common timeline; the delay shown in the toolbar is `-offset`. Rounded to 1 ns.

## Cuts

One `cut=` line per cut, in order of position, with these fields:

1. `pos (input)`: the cut position `u` in seconds, full precision.
2. `in timeline`: where the cut is on the original's timeline, `HH:MM:SS.mmms`. Only for reading and for other programs; hdsync ignores it.
3. `delay`: the offset of the segment before the cut minus the offset of the segment after it, in seconds, rounded to 1 ns. Positive: a gap, negative: an overlap, 0: a seamless join. The offset of every segment after the first is the previous one minus this delay.
4. `action`: what happens at the join: `repeat`, `silence` or `original` for a gap (what fills it), `overlap` or `seamless` otherwise.
5. `(cross)fade`: in seconds, the one length the action uses: `silence` its fade, `original` its crossfade, `repeat` the fixed 0.005. `0` for `overlap` and `seamless`.
6. `dB`: the level of the fill, only for `original`; empty for the others.

## Moving files

If a stored path does not exist, hdsync looks for a file with the same name next to the project file.
