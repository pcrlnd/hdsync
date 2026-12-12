# Installing hdsync

## Install

Windows (PowerShell):

```powershell
irm https://pcro.land/hdsync-install.ps1 | iex
```

Linux / macOS:

```sh
curl -fsSL https://pcro.land/hdsync-install | sh
```

The scripts download the latest release from GitHub (checking its SHA-256) and install it. With `--tools` (`-Tools` on Windows, or `$env:HDSYNC_TOOLS = 1` before `irm | iex`) they also run `hdsync --get-tools` to download ffmpeg, ffprobe and sox; otherwise download them later with `hdsync --get-tools` or in the app (Tools > Tools setup). Run the command again to update. They never use sudo.

- Windows: `%LOCALAPPDATA%\Programs\hdsync\hdsync.exe`; the folder is added to the user PATH (not the machine PATH) and a Start menu and a desktop shortcut are created.
- Linux (x86-64): `~/.local/share/hdsync/hdsync`, with config.toml next to it and the downloaded tools in `~/.local/share/hdsync/tools` (so they never shadow your system's ffmpeg or sox); that folder is added to your PATH in `~/.bashrc`, `~/.zshrc`, fish's `conf.d/hdsync.fish` or `~/.profile`, like deew, plus an application menu entry, `~/.local/share/applications/hdsync.desktop`. An older install in `~/.local/bin` (regular file or symlink) is migrated (its config.toml is moved).
- macOS: `/Applications/hdsync.app`, or `~/Applications/hdsync.app` if `/Applications` is not writable; the quarantine flag is removed. The app's `Contents/MacOS` folder is added to your PATH (in `~/.bash_profile`, `~/.zshrc`, fish's `conf.d/hdsync.fish` or `~/.profile`) so `hdsync` starts it from a terminal; an old launcher script in `~/.local/bin` is removed.

The installers also associate `.hdsync` project files with hdsync, so double-clicking a project opens it: on Windows per user in the registry (`HKCU\Software\Classes`, without overriding a choice you made in Explorer), on Linux with a MIME type (`~/.local/share/mime/packages/hdsync.xml`) and the `MimeType` of the desktop entry, and on macOS the app declares the file type and is registered with Launch Services.

Options: `--tools` (`-Tools` on Windows, or `$env:HDSYNC_TOOLS = 1` before `irm | iex`) also downloads the tools; `--no-path` (`-NoPath` on Windows) does not touch PATH; `-NoShortcut` skips the shortcuts on Windows. Piping into sh: `curl -fsSL https://pcro.land/hdsync-install | sh -s -- --tools`.

To install by hand, see [Download](#download).

## Download

Prebuilt packages are on the [GitHub Releases](https://github.com/pcrlnd/hdsync/releases) page:

- Windows x64
- Linux x64
- macOS universal

The one-line installers in [Install](#install) do this for you. The macOS app is not signed. On first launch, right-click it and choose Open, or allow it in System Settings > Privacy & Security.

## Requirements

ffmpeg and ffprobe are needed to open files; sox is needed to export with Resample or Time-stretch. hdsync can download all three (see below), or you can install them yourself.

### Downloading the tools

Tools > Tools setup… (also in the welcome box when a tool is missing, and in the message bar when an export needs sox and it is missing) opens a window where you choose how ffmpeg, ffprobe and sox are found: *Find automatically* (the places listed below), *Set up manually* (choose the folder of ffmpeg and ffprobe, and optionally sox's file) or *Download to the tools folder* (only the downloaded tools are used). The choice applies at once, and the window always shows which ffmpeg, ffprobe and sox are in use. In the download mode the window lists the three tools with the installed version and where it is, the latest version and the status, with a progress bar per tool while it downloads. One button below handles the three as a set: Download (something is missing) or Update (something is out of date) fetches everything that is missing or out of date, Download again (all up to date) fetches all of them again, and Cancel (while downloading) stops all running downloads. The welcome box warns "Tools were not found" when any of the three is missing; without sox, opening files, playback, exporting only the project and exporting without stretching (Untouched) still work, and only Resample and Time-stretch exports need it. `hdsync --get-tools` (`-gt`) does the same from a command line: it downloads what is missing or out of date, with a progress line, and exits; `--force` downloads everything again. Every download is verified with its SHA-256. After a download hdsync uses the new tools at once.

- ffmpeg and ffprobe: the latest stable GPL static build (the release tagged `latest`) from [BtbN's FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds) on Windows and Linux (x86-64), from [ffmpeg.martin-riedl.de](https://ffmpeg.martin-riedl.de/) on macOS (the build for the Mac's architecture, arm64 or x86-64).
- sox: [pcrlnd/sox-builds](https://github.com/pcrlnd/sox-builds), static builds of [sox_ng](https://codeberg.org/sox_ng/sox_ng) (the maintained fork of SoX) for Windows x86-64, Linux x86-64 and macOS (universal).

Only what is missing or out of date is downloaded. A tool that is only found in PATH or next to the program but not in the tools folder counts as not installed, so it is downloaded (a build that does not come from the sources above, such as a distribution's ffmpeg, is replaced too, but only in the tools folder: nothing outside it is touched).

Where the tools are saved:

- Windows: the `tools` folder in the folder of the hdsync executable, next to `config.toml`.
- Linux: the `tools` folder in the folder of the hdsync executable (`~/.local/share/hdsync/tools`), so the tools are not on the PATH.
- macOS: `~/Library/Application Support/hdsync/tools` when hdsync runs from an `.app` bundle (the signed bundle is never written to); otherwise the `tools` folder in the folder of the executable.

Earlier versions saved the tools directly in the folder of the executable (Windows, macOS outside a bundle). At startup, if the `tools` folder does not exist yet, hdsync moves `ffmpeg`, `ffprobe` and `sox` (`.exe` on Windows) from there into it, once; nothing else is touched, and a file that cannot be moved stays where it is (*Find automatically* still finds it). Nothing is moved either while `ffmpeg_path` or `sox_path` in `config.toml` points into the folder of the executable. It is not done in `/usr/bin`, `/usr/local/bin` or `/opt/homebrew/bin`, which hold other programs' files.

A new file is written next to the destination and renamed into place. On Windows a running (locked) tool is renamed to `<name>.exe.old` first; the leftover is removed the next time.

In *Find automatically* mode hdsync looks for the tools in this order:

1. the tools folder (above);
2. the folder of the hdsync executable;
3. PATH (and, on macOS, `/opt/homebrew/bin` and `/usr/local/bin`).

ffprobe is taken from the folder of the ffmpeg that was found, sox is looked up the same way (and next to ffmpeg). *Set up manually* uses only the chosen ffmpeg folder (and ffprobe in it), and sox from the chosen file, or searched as above if none is chosen. *Download to the tools folder* uses only the tools folder.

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

