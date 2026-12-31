#![deny(unsafe_code)]

mod config;
#[allow(unsafe_code)]
mod win32;

use std::env;
use std::fs;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use config::{Config, hotkey_label, parse_args, resolve_model_path, resolve_vad_path};
use tinyasr::{Models, SAMPLE_RATE, Transcription, Word};
use win32::MicRecorder;

const POLL_INTERVAL: Duration = Duration::from_millis(15);
const RESTORE_CLIPBOARD_DELAY: Duration = Duration::from_millis(150);

const KSDATAFORMAT_SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleFmt {
    Pcm16,
    Float32,
}

impl SampleFmt {
    fn as_str(self) -> &'static str {
        match self {
            SampleFmt::Pcm16 => "PCM16",
            SampleFmt::Float32 => "FLOAT32",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct WavFmt {
    sample_fmt: SampleFmt,
    channels: u16,
    sample_rate: u32,
    block_align: usize,
}

struct WavAudio {
    samples: Vec<f32>,
    src_fmt: SampleFmt,
    src_channels: u16,
    src_sample_rate: u32,
    resampled: bool,
}

fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16, String> {
    let end = off.checked_add(2).ok_or("WAV offset overflow reading u16")?;
    let s = bytes.get(off..end).ok_or("WAV truncated reading u16")?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, String> {
    let end = off.checked_add(4).ok_or("WAV offset overflow reading u32")?;
    let s = bytes.get(off..end).ok_or("WAV truncated reading u32")?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn parse_fmt_chunk(payload: &[u8]) -> Result<WavFmt, String> {
    if payload.len() < 16 {
        return Err(format!("WAV fmt chunk too short: {} bytes", payload.len()));
    }
    let audio_format = read_u16_le(payload, 0)?;
    let channels = read_u16_le(payload, 2)?;
    let sample_rate = read_u32_le(payload, 4)?;
    let block_align = read_u16_le(payload, 12)? as usize;
    let bits_per_sample = read_u16_le(payload, 14)?;

    let sample_fmt = match audio_format {
        1 if bits_per_sample == 16 => SampleFmt::Pcm16,
        3 if bits_per_sample == 32 => SampleFmt::Float32,
        0xFFFE => {
            let subfmt = payload
                .get(24..40)
                .ok_or("WAV extensible fmt chunk too short (need >= 40 bytes)")?;
            if subfmt == KSDATAFORMAT_SUBTYPE_PCM && bits_per_sample == 16 {
                SampleFmt::Pcm16
            } else if subfmt == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits_per_sample == 32 {
                SampleFmt::Float32
            } else {
                return Err(format!("unsupported WAV extensible format (bits={bits_per_sample})"));
            }
        }
        other => {
            return Err(format!(
                "unsupported WAV format={other} bits={bits_per_sample} (need PCM16 or FLOAT32)"
            ));
        }
    };

    if channels != 1 && channels != 2 {
        return Err(format!("unsupported channel count: {channels} (need 1 or 2)"));
    }
    if sample_rate == 0 {
        return Err("invalid WAV sample rate: 0".to_string());
    }
    let expected = (channels as usize)
        .checked_mul((bits_per_sample / 8) as usize)
        .ok_or("WAV block align overflow")?;
    if block_align != expected || block_align == 0 {
        return Err(format!("invalid WAV block_align: {block_align} (expected {expected})"));
    }

    Ok(WavFmt { sample_fmt, channels, sample_rate, block_align })
}

fn resample_linear(samples: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if src_rate == dst_rate || samples.is_empty() {
        return samples.to_vec();
    }
    if samples.len() == 1 {
        let n = ((dst_rate as f64 / src_rate as f64).round() as usize).max(1);
        return vec![samples[0]; n];
    }
    let out_len = (((samples.len() as u128) * (dst_rate as u128)) / (src_rate as u128)).max(1)
        as usize;
    let ratio = src_rate as f64 / dst_rate as f64;
    let last = samples.len() - 1;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = (i as f64) * ratio;
        let idx = pos as usize;
        if idx >= last {
            out.push(samples[last]);
        } else {
            let frac = (pos - idx as f64) as f32;
            out.push(samples[idx] + (samples[idx + 1] - samples[idx]) * frac);
        }
    }
    out
}

fn parse_wav(bytes: &[u8]) -> Result<WavAudio, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a valid RIFF/WAVE file".to_string());
    }
    let mut off = 12usize;
    let mut fmt: Option<WavFmt> = None;
    let mut data: Option<&[u8]> = None;

    while off < bytes.len() {
        let header_end = off.checked_add(8).ok_or("WAV header offset overflow")?;
        if header_end > bytes.len() {
            if fmt.is_some() && data.is_some() {
                break;
            }
            return Err("WAV chunk header truncated".to_string());
        }
        let id = &bytes[off..off + 4];
        let size = read_u32_le(bytes, off + 4)? as usize;
        let payload_end = header_end.checked_add(size).ok_or("WAV chunk size overflow")?;
        let payload = bytes
            .get(header_end..payload_end)
            .ok_or("WAV chunk extends past end of file")?;

        if id == b"fmt " {
            fmt = Some(parse_fmt_chunk(payload)?);
        } else if id == b"data" {
            data = Some(payload);
        }
        let padded = size.checked_add(size & 1).ok_or("WAV padding overflow")?;
        off = header_end.checked_add(padded).ok_or("WAV offset overflow")?;
    }

    let fmt = fmt.ok_or("WAV missing fmt chunk")?;
    let data = data.ok_or("WAV missing data chunk")?;
    let aligned_len = data.len() - (data.len() % fmt.block_align);
    let aligned = &data[..aligned_len];

    let mono = match (fmt.sample_fmt, fmt.channels) {
        (SampleFmt::Pcm16, 1) => win32::pcm_s16_to_f32(aligned),
        (SampleFmt::Pcm16, 2) => aligned
            .chunks_exact(4)
            .map(|f| {
                let l = i16::from_le_bytes([f[0], f[1]]) as f32 / 32768.0;
                let r = i16::from_le_bytes([f[2], f[3]]) as f32 / 32768.0;
                0.5 * (l + r)
            })
            .collect(),
        (SampleFmt::Float32, 1) => aligned
            .chunks_exact(4)
            .map(|f| {
                let s = f32::from_le_bytes([f[0], f[1], f[2], f[3]]);
                if s.is_finite() { s } else { 0.0 }
            })
            .collect(),
        (SampleFmt::Float32, 2) => aligned
            .chunks_exact(8)
            .map(|f| {
                let l = f32::from_le_bytes([f[0], f[1], f[2], f[3]]);
                let r = f32::from_le_bytes([f[4], f[5], f[6], f[7]]);
                let l = if l.is_finite() { l } else { 0.0 };
                let r = if r.is_finite() { r } else { 0.0 };
                0.5 * (l + r)
            })
            .collect(),
        _ => unreachable!("validated by parse_fmt_chunk"),
    };

    let resampled = fmt.sample_rate != SAMPLE_RATE;
    let samples = if resampled {
        resample_linear(&mono, fmt.sample_rate, SAMPLE_RATE)
    } else {
        mono
    };
    Ok(WavAudio {
        samples,
        src_fmt: fmt.sample_fmt,
        src_channels: fmt.channels,
        src_sample_rate: fmt.sample_rate,
        resampled,
    })
}

fn format_words(words: &[Word]) -> String {
    let mut out = String::new();
    for w in words {
        if !out.is_empty() && !w.join {
            out.push(' ');
        }
        out.push_str(&w.text);
    }
    out
}

fn select_lang(models: &Models, requested: Option<&str>) -> Result<String, String> {
    if let Some(code) = requested {
        return Ok(code.to_string());
    }
    let langs = models.langs();
    if langs.is_empty() {
        return Err("model exposes no languages".to_string());
    }
    if let Some(&id) = langs.iter().find(|c| c.eq_ignore_ascii_case("id")) {
        return Ok(id.to_string());
    }
    Ok(langs[0].to_string())
}

fn transcribe_samples(
    models: &Models,
    lang: &str,
    beam: usize,
    samples: &[f32],
) -> Result<(String, usize, f64), String> {
    let t0 = Instant::now();
    let mut tx = Transcription::new(models, lang, beam)?;
    tx.push(samples);
    tx.finish();
    let mut words = Vec::new();
    for piece in tx {
        words.extend(piece);
    }
    let wall_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let count = words.len();
    Ok((format_words(&words), count, wall_ms))
}

fn print_mics() {
    let mics = win32::list_mics();
    if mics.is_empty() {
        println!("mics: (tidak ada perangkat mikrofon terdeteksi)");
        return;
    }
    println!("mics ({}):", mics.len());
    for m in mics {
        println!("  [{}] {}", m.id, m.name);
    }
}

fn load_models(cfg: &Config) -> Result<(Models, String, f64, std::path::PathBuf, std::path::PathBuf), String> {
    let model_path = resolve_model_path(cfg.model.as_deref())?;
    let vad_path = resolve_vad_path(&model_path, cfg.vad.as_deref())?;
    let t0 = Instant::now();
    let mut models = Models::load_file(&model_path, &vad_path)
        .map_err(|e| format!("failed to load models: {e}"))?;
    models.set_threads(cfg.threads);
    let load_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let lang = select_lang(&models, cfg.lang.as_deref())?;
    Ok((models, lang, load_ms, model_path, vad_path))
}

fn beep(enabled: bool, kind: u8) {
    if !enabled {
        return;
    }
    match kind {
        0 => win32::beep_start(),
        1 => win32::beep_done(),
        _ => win32::beep_error(),
    }
}

/// Pure hotkey state transition logic for both hold and toggle modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KeyState {
    recording: bool,
    prev_down: bool,
    wait_release: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    None,
    Start,
    Stop(&'static str),
}

impl KeyState {
    fn new() -> Self {
        Self { recording: false, prev_down: false, wait_release: false }
    }

    fn step(&mut self, toggle: bool, down: bool, hit_max_sec: bool) -> Action {
        let rising = down && !self.prev_down;
        self.prev_down = down;

        if self.wait_release {
            if !down {
                self.wait_release = false;
            }
            return Action::None;
        }

        if toggle {
            if !self.recording {
                if rising {
                    Action::Start
                } else {
                    Action::None
                }
            } else if rising {
                Action::Stop("toggle")
            } else if hit_max_sec {
                Action::Stop("max-sec")
            } else {
                Action::None
            }
        } else if !self.recording {
            if rising { Action::Start } else { Action::None }
        } else if !down {
            Action::Stop("released")
        } else if hit_max_sec {
            self.wait_release = true;
            Action::Stop("max-sec")
        } else {
            Action::None
        }
    }
}

fn handle_captured_audio(
    models: &Models,
    lang: &str,
    cfg: &Config,
    samples: Vec<f32>,
    elapsed: Duration,
    reason: &str,
) {
    let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
    let min_samples = (cfg.min_ms as usize * SAMPLE_RATE as usize) / 1000;
    if elapsed_ms < cfg.min_ms as f64 || samples.is_empty() || samples.len() < min_samples {
        println!(
            "[SKIP] Rekaman terlalu singkat ({elapsed_ms:.0} ms / {} samp, min {} ms, {reason}).",
            samples.len(),
            cfg.min_ms
        );
        return;
    }

    let audio_s = samples.len() as f64 / SAMPLE_RATE as f64;
    println!("[ASR] Memproses {audio_s:.2} s audio ({reason})...");
    let (text, _words, asr_ms) = match transcribe_samples(models, lang, cfg.beam, &samples) {
        Ok(r) => r,
        Err(e) => {
            println!("[ERR] Transkripsi gagal: {e}");
            beep(!cfg.no_beep, 2);
            return;
        }
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        println!("[SKIP] Tidak ada ucapan terdeteksi ({audio_s:.2} s, {asr_ms:.0} ms).");
        return;
    }
    let speed = if asr_ms > 0.0 { audio_s / (asr_ms / 1000.0) } else { 0.0 };

    if cfg.no_paste {
        match win32::set_clipboard_text(trimmed) {
            Ok(()) => {
                println!("[CLIP] ({audio_s:.2} s -> {asr_ms:.0} ms, {speed:.2}x) {trimmed}");
                beep(!cfg.no_beep, 1);
            }
            Err(e) => {
                println!("[ERR] Gagal menyalin ke clipboard: {e}");
                beep(!cfg.no_beep, 2);
            }
        }
        return;
    }

    let prev_clip = if cfg.restore_clipboard { win32::get_clipboard_text() } else { None };
    if let Err(e) = win32::set_clipboard_text(trimmed) {
        println!("[ERR] Gagal menyalin ke clipboard: {e}");
        beep(!cfg.no_beep, 2);
        return;
    }
    match win32::send_ctrl_v() {
        Ok(()) => {
            if cfg.restore_clipboard {
                thread::sleep(RESTORE_CLIPBOARD_DELAY);
                if let Some(old) = prev_clip {
                    if let Err(e) = win32::set_clipboard_text(&old) {
                        println!("[WARN] Gagal memulihkan clipboard sebelumnya: {e}");
                    }
                }
            }
            println!("[PASTED] ({audio_s:.2} s -> {asr_ms:.0} ms, {speed:.2}x) {trimmed}");
            beep(!cfg.no_beep, 1);
        }
        Err(e) => {
            println!("[ERR] Teks disalin ke clipboard, tetapi SendInput Ctrl+V gagal: {e}");
            beep(!cfg.no_beep, 2);
        }
    }
}

fn run_check(cfg: &Config) -> Result<(), String> {
    let (models, lang, load_ms, model_path, vad_path) = load_models(cfg)?;
    let mode = if cfg.toggle { "toggle" } else { "hold" };
    println!("[CHECK] tinyasr-dictate OK");
    println!("  model: {}", model_path.display());
    println!("  vad: {}", vad_path.display());
    println!("  model_langs: [{}]", models.langs().join(", "));
    println!("  selected_lang: {lang} (model_chunk_ms={})", models.chunk_ms());
    println!("  model_load_ms: {load_ms:.2}");
    println!(
        "  config: hotkey={} mode={mode} mic={} threads={} beam={} min_ms={} max_sec={} paste={} restore_clipboard={} beep={}",
        hotkey_label(cfg.hotkey),
        cfg.mic.map_or_else(|| "default".to_string(), |id| id.to_string()),
        cfg.threads,
        cfg.beam,
        cfg.min_ms,
        cfg.max_sec,
        !cfg.no_paste,
        cfg.restore_clipboard,
        !cfg.no_beep
    );
    print_mics();
    Ok(())
}

fn run_dry_run_wav(cfg: &Config, wav_path: &std::path::Path) -> Result<(), String> {
    let bytes = fs::read(wav_path)
        .map_err(|e| format!("failed to read WAV {}: {e}", wav_path.display()))?;
    let wav = parse_wav(&bytes)?;
    let (models, lang, load_ms, model_path, vad_path) = load_models(cfg)?;
    let audio_s = wav.samples.len() as f64 / SAMPLE_RATE as f64;
    let (text, words, wall_ms) = transcribe_samples(&models, &lang, cfg.beam, &wav.samples)?;
    let wall_s = wall_ms / 1000.0;
    let rtf = if audio_s > 0.0 { wall_s / audio_s } else { 0.0 };
    let speed = if wall_s > 0.0 { audio_s / wall_s } else { 0.0 };

    println!("[DRY-RUN] model={} vad={} lang={lang}", model_path.display(), vad_path.display());
    println!("  model_load_ms: {load_ms:.2}");
    println!(
        "  audio: {} ({}, {} ch, {} Hz{} -> {:.3} s)",
        wav_path.display(),
        wav.src_fmt.as_str(),
        wav.src_channels,
        wav.src_sample_rate,
        if wav.resampled { ", resampled" } else { "" },
        audio_s
    );
    println!("  wall_ms={wall_ms:.2} rtf={rtf:.4} speed={speed:.2}x realtime words={words}");
    println!("  transcript: {text}");
    Ok(())
}

fn run_live(cfg: &Config) -> Result<(), String> {
    let (models, lang, load_ms, model_path, _vad_path) = load_models(cfg)?;
    let mode_label = if cfg.toggle {
        format!("tekan {} untuk mulai/berhenti", hotkey_label(cfg.hotkey))
    } else {
        format!("tahan {} untuk bicara", hotkey_label(cfg.hotkey))
    };
    let mic_label = cfg.mic.map_or_else(|| "default".to_string(), |id| format!("id={id}"));
    println!(
        "[READY] model={} lang={lang} load={load_ms:.0} ms threads={} beam={} mic={mic_label}",
        model_path.display(),
        cfg.threads,
        cfg.beam
    );
    println!(
        "[READY] Mode: {mode_label} (min={} ms, max={} s, paste={}, restore_clip={}). Tekan Ctrl+C untuk keluar.",
        cfg.min_ms,
        cfg.max_sec,
        !cfg.no_paste,
        cfg.restore_clipboard
    );
    print_mics();

    if let Err(e) = win32::install_ctrl_c_handler() {
        println!("[WARN] Gagal memasang handler Ctrl+C: {e}");
    }

    let max_dur = Duration::from_secs(cfg.max_sec);
    let mut state = KeyState::new();
    let mut active: Option<(MicRecorder, Instant)> = None;

    while !win32::stop_requested() {
        let down = win32::is_hotkey_down(cfg.hotkey);
        let hit_max_sec = active.as_ref().is_some_and(|(_, t)| t.elapsed() >= max_dur);
        match state.step(cfg.toggle, down, hit_max_sec) {
            Action::None => {}
            Action::Start => match MicRecorder::start(cfg.mic) {
                Ok(rec) => {
                    state.recording = true;
                    active = Some((rec, Instant::now()));
                    beep(!cfg.no_beep, 0);
                    println!("[REC] Merekam ({})...", hotkey_label(cfg.hotkey));
                }
                Err(e) => {
                    state.recording = false;
                    println!("[ERR] Gagal membuka mikrofon: {e}");
                    beep(!cfg.no_beep, 2);
                }
            },
            Action::Stop(reason) => {
                state.recording = false;
                if let Some((rec, started)) = active.take() {
                    let elapsed = started.elapsed();
                    let samples = rec.stop();
                    handle_captured_audio(&models, &lang, cfg, samples, elapsed, reason);
                }
            }
        }
        thread::sleep(POLL_INTERVAL);
    }

    if let Some((rec, _)) = active.take() {
        drop(rec);
    }
    println!("[EXIT] Keluar dengan bersih.");
    Ok(())
}

fn run() -> Result<(), String> {
    win32::init_utf8_console();
    let Some(cfg) = parse_args(env::args())? else {
        return Ok(());
    };
    if cfg.list_mics && !cfg.check && cfg.dry_run_wav.is_none() {
        print_mics();
        return Ok(());
    }
    if cfg.check {
        return run_check(&cfg);
    }
    if let Some(wav_path) = cfg.dry_run_wav.clone() {
        return run_dry_run_wav(&cfg, &wav_path);
    }
    run_live(&cfg)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[ERR] {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_wav(format: u16, channels: u16, sample_rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let block_align = channels * (bits / 8);
        let byte_rate = sample_rate * block_align as u32;
        let pad = data.len() & 1;
        let riff_size = 4 + (8 + 16) + (8 + data.len() + pad);
        let mut out = Vec::with_capacity(8 + riff_size);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(riff_size as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&format.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        if pad == 1 {
            out.push(0);
        }
        out
    }

    #[test]
    fn hold_state_machine_respects_max_sec_guard() {
        let mut s = KeyState::new();
        assert_eq!(s.step(false, false, false), Action::None);
        assert_eq!(s.step(false, true, false), Action::Start);
        s.recording = true;
        assert_eq!(s.step(false, true, false), Action::None);
        assert_eq!(s.step(false, true, true), Action::Stop("max-sec"));
        s.recording = false;
        // Still holding past max-sec must not immediately restart.
        assert_eq!(s.step(false, true, false), Action::None);
        assert_eq!(s.step(false, false, false), Action::None);
        assert_eq!(s.step(false, true, false), Action::Start);
    }

    #[test]
    fn toggle_state_machine_works() {
        let mut s = KeyState::new();
        assert_eq!(s.step(true, true, false), Action::Start);
        s.recording = true;
        assert_eq!(s.step(true, true, false), Action::None);
        assert_eq!(s.step(true, false, false), Action::None);
        assert_eq!(s.step(true, true, false), Action::Stop("toggle"));
        s.recording = false;
        assert_eq!(s.step(true, true, false), Action::None);
        assert_eq!(s.step(true, false, false), Action::None);
    }

    #[test]
    fn wav_parser_checks_bounds_and_resamples() {
        assert!(parse_wav(b"bad").is_err());
        assert!(parse_wav(&make_wav(1, 1, 0, 16, &[0, 0])).is_err());
        let mut bad = make_wav(1, 1, 16000, 16, &[0, 0, 0, 0]);
        bad.truncate(bad.len() - 2);
        assert!(parse_wav(&bad).is_err());

        let mut stereo = Vec::new();
        stereo.extend_from_slice(&16384i16.to_le_bytes());
        stereo.extend_from_slice(&(-16384i16).to_le_bytes());
        let wav = parse_wav(&make_wav(1, 2, 16000, 16, &stereo)).unwrap();
        assert_eq!(wav.samples.len(), 1);
        assert!(wav.samples[0].abs() < 1e-6);

        let mut f32_data = Vec::new();
        for v in [0.0f32, 1.0f32] {
            f32_data.extend_from_slice(&v.to_le_bytes());
        }
        let wav2 = parse_wav(&make_wav(3, 1, 8000, 32, &f32_data)).unwrap();
        assert!(wav2.resampled);
        assert_eq!(wav2.samples.len(), 4);
        assert!((wav2.samples[1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn format_words_honors_join() {
        let ws = vec![
            Word { text: "Halo".into(), start: 0.0, end: 0.2, join: false },
            Word { text: "dunia".into(), start: 0.2, end: 0.5, join: false },
            Word { text: ".".into(), start: 0.5, end: 0.6, join: true },
        ];
        assert_eq!(format_words(&ws), "Halo dunia.");
    }
}
