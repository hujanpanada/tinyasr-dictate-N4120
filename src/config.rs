use std::env;
use std::path::{Path, PathBuf};

use crate::win32::Hotkey;

pub const DEFAULT_THREADS: usize = 4;
pub const DEFAULT_BEAM: usize = 4;
pub const DEFAULT_MIN_MS: u64 = 250;
pub const DEFAULT_MAX_SEC: u64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub model: Option<PathBuf>,
    pub vad: Option<PathBuf>,
    pub lang: Option<String>,
    pub hotkey: Hotkey,
    pub toggle: bool,
    pub mic: Option<u32>,
    pub threads: usize,
    pub beam: usize,
    pub min_ms: u64,
    pub max_sec: u64,
    pub no_paste: bool,
    pub restore_clipboard: bool,
    pub no_beep: bool,
    pub list_mics: bool,
    pub check: bool,
    pub dry_run_wav: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: None,
            vad: None,
            lang: None,
            hotkey: Hotkey::RightCtrl,
            toggle: false,
            mic: None,
            threads: DEFAULT_THREADS,
            beam: DEFAULT_BEAM,
            min_ms: DEFAULT_MIN_MS,
            max_sec: DEFAULT_MAX_SEC,
            no_paste: false,
            restore_clipboard: false,
            no_beep: false,
            list_mics: false,
            check: false,
            dry_run_wav: None,
        }
    }
}

pub fn usage(program: &str) -> String {
    format!(
        "Usage: {program} [OPTIONS]\n\
         \n\
         Options:\n\
           --model <path>         Path to .tzf recognizer model (auto-detected if omitted)\n\
           --vad <path>           Path to silero_vad.onnx (auto-detected if omitted)\n\
           --lang <code>          Language code (default: \"id\" if available, else first)\n\
           --hotkey <key>         right-ctrl | right-alt | ctrl-space | f8 | f9 (default: right-ctrl)\n\
           --toggle               Tap hotkey to start/stop instead of holding\n\
           --mic <id>             Microphone device ID from --list-mics (default: system default)\n\
           --threads <N>          Worker threads, >= 1 (default: {DEFAULT_THREADS})\n\
           --beam <N>             Full-context beam width, >= 1 (default: {DEFAULT_BEAM})\n\
           --min-ms <N>           Ignore recordings shorter than N ms (default: {DEFAULT_MIN_MS})\n\
           --max-sec <N>          Auto-stop recording cap in seconds, >= 1 (default: {DEFAULT_MAX_SEC})\n\
           --no-paste             Copy transcript to clipboard only (skip Ctrl+V)\n\
           --restore-clipboard    Restore prior clipboard text 150 ms after Ctrl+V\n\
           --no-beep              Disable audio feedback beeps\n\
           --list-mics            List capture devices and exit\n\
           --check                Load model, print mics and config, then exit\n\
           --dry-run-wav <path>   Transcribe WAV with warm model and exit (no clipboard/paste)\n\
           -h, --help             Show this help message"
    )
}

pub fn hotkey_label(hk: Hotkey) -> &'static str {
    match hk {
        Hotkey::RightCtrl => "right-ctrl",
        Hotkey::RightAlt => "right-alt",
        Hotkey::CtrlSpace => "ctrl-space",
        Hotkey::F8 => "f8",
        Hotkey::F9 => "f9",
    }
}

pub fn parse_hotkey(s: &str) -> Result<Hotkey, String> {
    let norm = s.trim().to_ascii_lowercase().replace('_', "-");
    match norm.as_str() {
        "right-ctrl" | "rctrl" => Ok(Hotkey::RightCtrl),
        "right-alt" | "ralt" => Ok(Hotkey::RightAlt),
        "ctrl-space" => Ok(Hotkey::CtrlSpace),
        "f8" => Ok(Hotkey::F8),
        "f9" => Ok(Hotkey::F9),
        _ => Err(format!(
            "invalid --hotkey '{s}' (expected: right-ctrl, right-alt, ctrl-space, f8, f9)"
        )),
    }
}

fn parse_pos_usize(flag: &str, val: &str) -> Result<usize, String> {
    let n = val
        .parse::<usize>()
        .map_err(|_| format!("invalid integer for {flag}: {val}"))?;
    if n == 0 {
        return Err(format!("{flag} must be >= 1"));
    }
    Ok(n)
}

fn parse_pos_u64(flag: &str, val: &str) -> Result<u64, String> {
    let n = val
        .parse::<u64>()
        .map_err(|_| format!("invalid integer for {flag}: {val}"))?;
    if n == 0 {
        return Err(format!("{flag} must be >= 1"));
    }
    Ok(n)
}

pub fn parse_args<I, S>(args: I) -> Result<Option<Config>, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut it = args.into_iter().map(Into::into);
    let program = it.next().unwrap_or_else(|| "tinyasr-dictate".to_string());
    let mut cfg = Config::default();

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{}", usage(&program));
                return Ok(None);
            }
            "--model" => {
                let v = it.next().ok_or("missing value for --model")?;
                cfg.model = Some(PathBuf::from(v));
            }
            "--vad" => {
                let v = it.next().ok_or("missing value for --vad")?;
                cfg.vad = Some(PathBuf::from(v));
            }
            "--lang" => {
                let v = it.next().ok_or("missing value for --lang")?;
                cfg.lang = Some(v);
            }
            "--hotkey" => {
                let v = it.next().ok_or("missing value for --hotkey")?;
                cfg.hotkey = parse_hotkey(&v)?;
            }
            "--toggle" => cfg.toggle = true,
            "--mic" => {
                let v = it.next().ok_or("missing value for --mic")?;
                let id = v
                    .parse::<u32>()
                    .map_err(|_| format!("invalid device id for --mic: {v}"))?;
                cfg.mic = Some(id);
            }
            "--threads" => {
                let v = it.next().ok_or("missing value for --threads")?;
                cfg.threads = parse_pos_usize("--threads", &v)?;
            }
            "--beam" => {
                let v = it.next().ok_or("missing value for --beam")?;
                cfg.beam = parse_pos_usize("--beam", &v)?;
            }
            "--min-ms" => {
                let v = it.next().ok_or("missing value for --min-ms")?;
                cfg.min_ms = v
                    .parse::<u64>()
                    .map_err(|_| format!("invalid integer for --min-ms: {v}"))?;
            }
            "--max-sec" => {
                let v = it.next().ok_or("missing value for --max-sec")?;
                cfg.max_sec = parse_pos_u64("--max-sec", &v)?;
            }
            "--no-paste" => cfg.no_paste = true,
            "--restore-clipboard" => cfg.restore_clipboard = true,
            "--no-beep" => cfg.no_beep = true,
            "--list-mics" => cfg.list_mics = true,
            "--check" => cfg.check = true,
            "--dry-run-wav" => {
                let v = it.next().ok_or("missing value for --dry-run-wav")?;
                cfg.dry_run_wav = Some(PathBuf::from(v));
            }
            other => {
                return Err(format!("unknown argument: {other}\n\n{}", usage(&program)));
            }
        }
    }

    Ok(Some(cfg))
}

fn exe_dir() -> Option<PathBuf> {
    env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf))
}

pub fn resolve_model_path(explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!("model file not found: {}", p.display()));
    }

    let mut candidates = vec![
        PathBuf::from("../tinyasr/test_data/id-ms.tzf"),
        PathBuf::from("models/id-ms.tzf"),
        PathBuf::from("id-ms.tzf"),
    ];
    if let Some(dir) = exe_dir() {
        candidates.push(dir.join("models/id-ms.tzf"));
        if let Some(p2) = dir.parent().and_then(Path::parent) {
            candidates.push(p2.join("../tinyasr/test_data/id-ms.tzf"));
            candidates.push(p2.join("models/id-ms.tzf"));
        }
    }

    for c in &candidates {
        if c.is_file() {
            return Ok(c.clone());
        }
    }
    let checked = candidates
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!("model file not found (pass --model <path.tzf>); checked: {checked}"))
}

pub fn resolve_vad_path(model_path: &Path, explicit: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!("VAD file not found: {}", p.display()));
    }

    let mut candidates = Vec::new();
    if let Some(dir) = model_path.parent() {
        let base = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        candidates.push(base.join("silero_vad.onnx"));
        if let Some(parent) = base.parent() {
            if !parent.as_os_str().is_empty() {
                candidates.push(parent.join("silero_vad.onnx"));
                candidates.push(parent.join("models/silero_vad.onnx"));
            }
        }
    }
    candidates.push(PathBuf::from("../tinyasr/test_data/silero_vad.onnx"));
    candidates.push(PathBuf::from("models/silero_vad.onnx"));
    candidates.push(PathBuf::from("silero_vad.onnx"));

    for c in &candidates {
        if c.is_file() {
            return Ok(c.clone());
        }
    }
    let checked = candidates
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "silero_vad.onnx not found (pass --vad <path.onnx>); checked: {checked}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_sensible() {
        let cfg = parse_args(["tinyasr-dictate"]).unwrap().unwrap();
        assert_eq!(cfg.hotkey, Hotkey::RightCtrl);
        assert!(!cfg.toggle);
        assert_eq!(cfg.threads, 4);
        assert_eq!(cfg.beam, 4);
        assert_eq!(cfg.min_ms, 250);
        assert_eq!(cfg.max_sec, 60);
        assert!(!cfg.no_paste);
        assert!(!cfg.restore_clipboard);
        assert!(!cfg.no_beep);
        assert!(!cfg.list_mics);
        assert!(!cfg.check);
        assert!(cfg.dry_run_wav.is_none());
    }

    #[test]
    fn parses_all_flags() {
        let cfg = parse_args([
            "tinyasr-dictate",
            "--model",
            "m.tzf",
            "--vad",
            "v.onnx",
            "--lang",
            "id",
            "--hotkey",
            "ctrl-space",
            "--toggle",
            "--mic",
            "2",
            "--threads",
            "3",
            "--beam",
            "1",
            "--min-ms",
            "400",
            "--max-sec",
            "45",
            "--no-paste",
            "--restore-clipboard",
            "--no-beep",
            "--list-mics",
            "--check",
            "--dry-run-wav",
            "a.wav",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(cfg.model.as_deref(), Some(Path::new("m.tzf")));
        assert_eq!(cfg.vad.as_deref(), Some(Path::new("v.onnx")));
        assert_eq!(cfg.lang.as_deref(), Some("id"));
        assert_eq!(cfg.hotkey, Hotkey::CtrlSpace);
        assert!(cfg.toggle);
        assert_eq!(cfg.mic, Some(2));
        assert_eq!(cfg.threads, 3);
        assert_eq!(cfg.beam, 1);
        assert_eq!(cfg.min_ms, 400);
        assert_eq!(cfg.max_sec, 45);
        assert!(cfg.no_paste);
        assert!(cfg.restore_clipboard);
        assert!(cfg.no_beep);
        assert!(cfg.list_mics);
        assert!(cfg.check);
        assert_eq!(cfg.dry_run_wav.as_deref(), Some(Path::new("a.wav")));
    }

    #[test]
    fn parses_all_hotkeys() {
        assert_eq!(parse_hotkey("right-ctrl").unwrap(), Hotkey::RightCtrl);
        assert_eq!(parse_hotkey("Right_Alt").unwrap(), Hotkey::RightAlt);
        assert_eq!(parse_hotkey("CTRL-SPACE").unwrap(), Hotkey::CtrlSpace);
        assert_eq!(parse_hotkey("f8").unwrap(), Hotkey::F8);
        assert_eq!(parse_hotkey("F9").unwrap(), Hotkey::F9);
        assert!(parse_hotkey("win-h").is_err());
    }

    #[test]
    fn rejects_invalid_args() {
        assert!(parse_args(["app", "--threads", "0"]).is_err());
        assert!(parse_args(["app", "--beam", "0"]).is_err());
        assert!(parse_args(["app", "--max-sec", "0"]).is_err());
        assert!(parse_args(["app", "--mic", "abc"]).is_err());
        assert!(parse_args(["app", "--hotkey"]).is_err());
        assert!(parse_args(["app", "--bogus"]).is_err());
        assert!(parse_args(["app", "positional.wav"]).is_err());
        assert_eq!(parse_args(["app", "--help"]).unwrap(), None);
    }
}
