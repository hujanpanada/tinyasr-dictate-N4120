# tinyasr-dictate

> **Unofficial personal project / disclaimer:** `tinyasr-dictate-N4120` is an unofficial personal hobby wrapper for local Windows push-to-talk dictation on an Intel Celeron N4120. It is **not affiliated with, endorsed by, or official from Telegram, `TelegramMessenger/TinyASR`, Dmytro Karaush (`dkaraush`), or Silero**.
>
> Full credit for the ASR engine and models belongs to [`dkaraush/tinyasr`](https://github.com/dkaraush/tinyasr) (Dmytro Karaush, Apache-2.0) and [`TelegramMessenger/TinyASR`](https://huggingface.co/TelegramMessenger/TinyASR) (Apache-2.0), and for voice activity detection to [`snakers4/silero-vad`](https://github.com/snakers4/silero-vad) (MIT). **No model weights (`.tzf`) or VAD binaries (`.onnx`) are bundled or redistributed in this repository.** See [`NOTICE`](NOTICE) and [`LICENSE`](LICENSE).

Zero-extra-dependency Windows push-to-talk voice dictation app built on top of [`tinyasr`](https://github.com/dkaraush/tinyasr) (using the unofficial [`tinyasr-N4120`](https://github.com/hujanpanada/tinyasr-N4120) fork for native SSSE3/SSE2 SIMD on non-AVX x86-64 CPUs such as Intel Celeron N4120).

Uses only Win32 system DLLs via direct `extern "system"` FFI (`winmm.dll`, `user32.dll`, `kernel32.dll`) — no external crates.io dependencies.

## Clone & Build

`Cargo.toml` references `tinyasr = { path = "../tinyasr" }`, so clone either the unofficial SSSE3 fork (needed for non-AVX CPUs like Celeron N4120) or upstream [`dkaraush/tinyasr`](https://github.com/dkaraush/tinyasr) (for AVX+ CPUs) into a sibling directory named `tinyasr`, respecting its Apache-2.0 license:

```powershell
# For non-AVX CPUs (Celeron N4120 / SSSE3):
git clone https://github.com/hujanpanada/tinyasr-N4120.git tinyasr
# Or for AVX+ CPUs (original upstream):
# git clone https://github.com/dkaraush/tinyasr.git tinyasr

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
