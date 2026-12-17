[![builds](https://img.shields.io/github/actions/workflow/status/pcrlnd/hdsync/build.yaml?logo=github&style=flat-square)](https://github.com/pcrlnd/hdsync/actions/workflows/build.yaml)
[![github_release](https://img.shields.io/github/v/release/pcrlnd/hdsync?logo=github&color=70920c&style=flat-square)](https://github.com/pcrlnd/hdsync/releases)
[![license](https://img.shields.io/github/license/pcrlnd/hdsync?color=blueviolet&style=flat-square)](https://github.com/pcrlnd/hdsync/blob/main/LICENSE)
\
[![commits](https://img.shields.io/github/last-commit/pcrlnd/hdsync?color=355ab8&logo=github&style=flat-square)](https://github.com/pcrlnd/hdsync/commits/main)
[![open_issues](https://img.shields.io/github/issues/pcrlnd/hdsync?color=718bcd&logo=github&style=flat-square)](https://github.com/pcrlnd/hdsync/issues)
[![closed_issues](https://img.shields.io/github/issues-closed/pcrlnd/hdsync?color=253e80&logo=github&style=flat-square)](https://github.com/pcrlnd/hdsync/issues?q=is%3Aissue+is%3Aclosed)
\
[![name](https://img.shields.io/badge/platform-win%20%7C%20linux%20%7C%20osx-eeeeee?style=flat-square)](https://github.com/pcrlnd/hdsync)
<hr>

<p align="center"><img src="assets/icon-256.png" width="128" alt="hdsync icon"></p>

# hdsync

Sync a dub to the original audio track: compare them on an overlaid spectrogram and waveform, find the speed change and delay, cut and realign, check it against the picture with the video preview, and export.

![img](assets/image.webp)

## Install

Windows (PowerShell):

```powershell
irm https://pcro.land/hdsync.ps1 | iex
```

Linux / macOS:

```sh
curl -fsSL https://pcro.land/hdsync | sh
```

Options, install locations and manual downloads: [docs/install.md](docs/install.md).

## What it does

- compares a dub to the original audio with overlaid spectrogram, levels and waveform
- fixes speed differences (PAL, NTSC, 24 or any custom frame rate) with resampling or pitch-preserving time-stretch
- sets the delay by hand or searches for it, and plays both tracks together or original left / dub right to check, for 5 s or (Space) until stopped, with edits heard while it plays
- [video preview](docs/manual.md#video-preview) (V): shows the picture of files with video, in sync with the sound while playing, in one of two players:
  - mpv, started and controlled by hdsync; seeking, stepping, pausing and playing in mpv is followed too
  - a built-in window that needs no extra player, decoding on the graphics card or the processor; if only the dub has video, it shows that with the cuts and delays applied
- cuts the dub so each part can be moved or deleted separately, with different ways to fill the gaps:
  - silence with configurable fade-in/fade-out
  - repeating the dub from before the gap, with configurable crossfade and number of repeats
  - the original audio with configurable crossfades; its gain and DRC can be matched to the dub with one click
- exports to WAV, FLAC, AC-3, E-AC-3, AAC or Opus, with optional peak or LUFS normalization
- saves the work as a project file to continue later

[Manual](docs/manual.md) · [Install](docs/install.md) · [Configuration](docs/configuration.md) · [Project file](docs/project_file.md) · [Changelog](changelog.md)

## Credits

- Inspired by compare2 from [hdaudio-tools](https://github.com/gereoffy/hdaudio-tools) by A'rpi.
- Icons: [Lucide](https://lucide.dev)
- Fonts: Fira Sans, Fira Code, IBM Plex, Inter, JetBrains Mono, Geist
