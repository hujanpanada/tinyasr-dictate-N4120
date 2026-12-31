# tinyasr-dictate

Zero-extra-dependency Windows push-to-talk voice dictation app built on top of [`tinyasr-N4120`](https://github.com/hujanpanada/tinyasr-N4120) (fork of `tinyasr` patched with native SSSE3/SSE2 SIMD for non-AVX x86-64 CPUs such as Intel Celeron N4120).

Uses only Win32 system DLLs via direct `extern "system"` FFI (`winmm.dll`, `user32.dll`, `kernel32.dll`) — no external crates.io dependencies.

## Clone & Build

`Cargo.toml` references `tinyasr = { path = "../tinyasr" }`, so clone the fork into a sibling directory named `tinyasr`:

```powershell
git clone https://github.com/hujanpanada/tinyasr-N4120.git tinyasr
git clone https://github.com/hujanpanada/tinyasr-dictate-N4120.git tinyasr-dictate
cd tinyasr-dictate
cargo build --release
```

## Quick Checks (Safe, No Hotkey Loop / No Paste)

```powershell
.\target\release\tinyasr-dictate.exe --list-mics
.\target\release\tinyasr-dictate.exe --check
.\target\release\tinyasr-dictate.exe --dry-run-wav ..\tinyasr\test_data\sample.wav
```

## Usage (Push-to-Talk)

```powershell
# Hold Right Ctrl to speak, release to transcribe and paste via Ctrl+V
.\target\release\tinyasr-dictate.exe

# Tap F8 to start/stop, restore prior clipboard text after paste
.\target\release\tinyasr-dictate.exe --hotkey f8 --toggle --restore-clipboard

# Clipboard only (no Ctrl+V) with custom mic device ID
.\target\release\tinyasr-dictate.exe --mic 0 --no-paste
```

## Options

| Flag | Default | Description |
|---|---|---|
| `--model <path>` | auto-detected (`../tinyasr/test_data/id-ms.tzf`) | `.tzf` recognizer model |
| `--vad <path>` | auto-detected (`silero_vad.onnx`) | Silero VAD v5/v6 ONNX file |
| `--lang <code>` | `"id"` if present, else first | Language code |
| `--hotkey <key>` | `right-ctrl` | `right-ctrl`, `right-alt`, `ctrl-space`, `f8`, `f9` |
| `--toggle` | off (hold mode) | Tap to start/stop instead of hold |
| `--mic <id>` | system default | Capture device ID from `--list-mics` |
| `--threads <N>` | `4` | Worker threads (`>= 1`) |
| `--beam <N>` | `4` | Full-context beam width (`>= 1`) |
| `--min-ms <N>` | `250` | Ignore accidental short taps |
| `--max-sec <N>` | `60` | Auto-stop recording safety cap |
| `--no-paste` | off | Copy to clipboard only |
| `--restore-clipboard` | off | Restore prior clipboard text 150 ms after Ctrl+V |
| `--no-beep` | off | Disable beep feedback |
| `--list-mics` | — | Print microphones and exit |
| `--check` | — | Load model, print mics and config, exit |
| `--dry-run-wav <path>` | — | Transcribe WAV with warm model and exit |

## Status Tags

- `[READY]` — model warm and hotkey listener active
- `[REC]` — capturing 16 kHz mono s16le audio from microphone
- `[ASR]` — transcribing captured audio
- `[PASTED]` / `[CLIP]` — transcript pasted or copied
- `[SKIP]` — too short or silent audio (clipboard untouched)
- `[ERR]` — recoverable device/clipboard/input error
