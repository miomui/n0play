# n0play

Minimal, ultra-lightweight local music player for Windows.  
Runs a tiny native Rust HTTP server in the system tray and opens a clean browser tab for playback — no frameworks, no Electron, no background bloat.

## Footprint

Measured on Windows (x64, native Rust `std`-only build, zero external crates):

- **Executable:** ~474 KB (`n0play.exe`, UI and icon embedded)
- **Idle RAM (tray):** ~**1.2 MB** Private Memory / ~**6.5 MB** Working Set
- **Idle CPU:** **0%**
- **Audio streaming:** 64 KB stack buffer with HTTP `Range` (`206 Partial Content`)

## Features

- Two-column minimalist dark UI with embedded album art (MP3 ID3v2, FLAC, M4A/MP4 `covr`, or folder `cover.jpg` / `cover.png` / `folder.jpg` / `folder.png` / `front.jpg`)
- Crisp pixelated fallback cover & favicon using `src/n0play.png` (8×8)
- Subtle cover-tinted ambient glow (computed once per track load)
- **Multiple music folders** — saved in `n0play.cfg`, switchable from the bottom-right `| path |` menu (add via Windows dialog or paste path, remove with `×`)
- Windows Explorer natural sorting (`StrCmpLogicalW`) and stable FNV-1a 64-bit track IDs
- Supported formats: `MP3`, `FLAC`, `OGG`, `OPUS`, `WAV`, `M4A` (both AAC and ALAC), `AAC`, `WEBM`, `WMA`
  - ALAC `.m4a` and `.wma` are transcoded once on demand to lossless FLAC via `ffmpeg` (into `%TEMP%\n0playCache`) for full duration and instant seeking; cache is automatically deleted on exit
- Native Win32 system tray icon (built from `src/n0play_32.png`) with menu: `Open n0play`, `Add folder...`, `Quit`
- Windows Media Session API support (hardware media keys)
- Live search (`/`), subfolder chips, shuffle, repeat (off / all / one)

## Usage

1. Run `n0play.exe` (or drag and drop a music folder onto it).
2. The browser opens automatically at `http://127.0.0.1:8765` (falls back to a free port if busy).
3. Click **`| add folder |`** / **`| path |`** in the bottom-right corner to add or switch between folders.
4. Double-click the tray icon to reopen the tab, or right-click → **`Quit`** to stop the server.

### CLI Flags

```text
n0play.exe [folder] [--port <N>] [--no-browser]
```

- `[folder]` — add and open the given folder on launch
- `--port <N>` — bind to a custom local port (default `8765`)
- `--no-browser` — run headless without opening a browser tab or tray icon

## Keyboard Shortcuts

| Key | Action |
|---|---|
| `Space` | Play / Pause |
| `←` / `→` | Seek -5s / +5s |
| `↑` / `↓` | Volume +5% / -5% |
| `N` / `P` | Next / Previous track |
| `S` | Toggle shuffle |
| `R` | Cycle repeat (off / all / one) |
| `M` | Mute / Unmute |
| `/` | Open search |
| `Esc` | Close search / folder menu |

## Building from Source

Requires Rust with the `x86_64-pc-windows-gnu` target and MinGW libraries (no Visual Studio C++ Build Tools needed):

```powershell
rustup target add x86_64-pc-windows-gnu

$lib1 = "$env:USERPROFILE\scoop\apps\mingw\current\x86_64-w64-mingw32\lib"
$lib2 = (Get-ChildItem "$env:USERPROFILE\scoop\apps\mingw\current\lib\gcc\x86_64-w64-mingw32" -Directory | Select-Object -First 1).FullName

rustc --edition 2021 --target x86_64-pc-windows-gnu `
  -C opt-level=s -C lto=yes -C codegen-units=1 -C strip=symbols `
  -C linker=rust-lld -C link-self-contained=no `
  -C link-arg="$lib1\crt2.o" -C link-arg="$lib2\crtbegin.o" -C link-arg="$lib2\crtend.o" `
  -L "native=$lib1" -L "native=$lib2" `
  -o n0play.exe src\main.rs
```

### Project Layout

```text
n0play.exe          Standalone Windows binary
n0play.cfg          Saved folders and active folder (auto-created)
src/
  main.rs           HTTP server, cover/ALAC handlers, Win32 tray
  index.html        Embedded single-page player UI
  n0play.png        8x8 fallback cover & favicon
  n0play_32.png     32x32 nearest-neighbor tray icon
```
