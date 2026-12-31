//! Zero-dependency Win32 FFI bindings for `tinyasr-dictate` (x86-64 Windows).
//!
//! Uses direct `extern "system"` links to `winmm.dll`, `user32.dll`, and
//! `kernel32.dll` for 16 kHz mono s16le microphone capture (`waveIn`),
//! global hotkey polling (`GetAsyncKeyState`), Unicode clipboard I/O,
//! `Ctrl+V` injection (`SendInput`), console UTF-8/Ctrl+C handling, and
//! short status beeps.

#![cfg(all(target_os = "windows", target_arch = "x86_64"))]

use core::ffi::c_void;
use core::mem::{self, offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering, fence};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Public API types
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicDevice {
    pub id: u32,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hotkey {
    RightCtrl,
    RightAlt,
    CtrlSpace,
    F8,
    F9,
}

// ---------------------------------------------------------------------------
// Win32 constants
// ---------------------------------------------------------------------------

const SAMPLE_RATE: u32 = 16_000;
const CHANNELS: u16 = 1;
const BITS_PER_SAMPLE: u16 = 16;
const BLOCK_ALIGN: u16 = CHANNELS * (BITS_PER_SAMPLE / 8); // 2 bytes
const AVG_BYTES_PER_SEC: u32 = SAMPLE_RATE * BLOCK_ALIGN as u32; // 32_000 B/s

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_MAPPER: u32 = u32::MAX; // (UINT)-1 = 0xFFFF_FFFF
const MMSYSERR_NOERROR: u32 = 0;
const CALLBACK_NULL: u32 = 0;
const WHDR_DONE: u32 = 0x0000_0001;
const MAXPNAMELEN: usize = 32;

// 8 rolling 100 ms buffers = 800 ms tolerance against scheduling jitter on low-power CPUs.
const BUF_BYTES: usize = 3_200; // 16_000 Hz * 2 B * 0.1 s
const NUM_BUFS: usize = 8;
const POLL_INTERVAL_MS: u64 = 20;

const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
const CLIPBOARD_RETRIES: usize = 5;
const CLIPBOARD_RETRY_MS: u64 = 10;

const INPUT_KEYBOARD: u32 = 1;
const KEYEVENTF_KEYUP: u32 = 0x0002;

const VK_SHIFT: i32 = 0x10;
const VK_CONTROL: i32 = 0x11;
const VK_MENU: i32 = 0x12; // Alt
const VK_SPACE: i32 = 0x20;
const VK_V: u16 = 0x56;
const VK_LWIN: i32 = 0x5B;
const VK_RWIN: i32 = 0x5C;
const VK_F8: i32 = 0x77;
const VK_F9: i32 = 0x78;
const VK_LSHIFT: i32 = 0xA0;
const VK_RSHIFT: i32 = 0xA1;
const VK_LCONTROL: i32 = 0xA2;
const VK_RCONTROL: i32 = 0xA3;
const VK_LMENU: i32 = 0xA4;
const VK_RMENU: i32 = 0xA5;

const CP_UTF8: u32 = 65_001;
const CTRL_C_EVENT: u32 = 0;
const CTRL_BREAK_EVENT: u32 = 1;
const CTRL_CLOSE_EVENT: u32 = 2;

const MODIFIER_WAIT_MS: u64 = 250;
const MODIFIER_POLL_MS: u64 = 5;

// ---------------------------------------------------------------------------
// Win64 ABI structs (mmreg.h / mmeapi.h / winuser.h)
// ---------------------------------------------------------------------------

type HWAVEIN = *mut c_void;
type HWND = *mut c_void;
type HANDLE = *mut c_void;
type HGLOBAL = *mut c_void;
type MMRESULT = u32;
type BOOL = i32;

/// `mmreg.h` wraps `WAVEFORMATEX` in `pshpack1.h` (18 bytes, no tail padding).
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct WAVEFORMATEX {
    w_format_tag: u16,
    n_channels: u16,
    n_samples_per_sec: u32,
    n_avg_bytes_per_sec: u32,
    n_block_align: u16,
    w_bits_per_sample: u16,
    cb_size: u16,
}

/// `mmeapi.h` `WAVEHDR` (48 bytes on x64; all fields naturally aligned).
#[repr(C)]
struct WAVEHDR {
    lp_data: *mut u8,
    dw_buffer_length: u32,
    dw_bytes_recorded: u32,
    dw_user: usize,
    dw_flags: u32,
    dw_loops: u32,
    lp_next: *mut WAVEHDR,
    reserved: usize,
}

/// `mmeapi.h` `WAVEINCAPSW` (80 bytes on x64; all fields naturally aligned).
#[repr(C)]
struct WAVEINCAPSW {
    w_mid: u16,
    w_pid: u16,
    v_driver_version: u32,
    sz_pname: [u16; MAXPNAMELEN],
    dw_formats: u32,
    w_channels: u16,
    w_reserved1: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MOUSEINPUT {
    dx: i32,
    dy: i32,
    mouse_data: u32,
    dw_flags: u32,
    time: u32,
    dw_extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KEYBDINPUT {
    w_vk: u16,
    w_scan: u16,
    dw_flags: u32,
    time: u32,
    dw_extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HARDWAREINPUT {
    u_msg: u32,
    w_param_l: u16,
    w_param_h: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
union InputUnion {
    #[allow(dead_code)]
    mi: MOUSEINPUT,
    ki: KEYBDINPUT,
    #[allow(dead_code)]
    hi: HARDWAREINPUT,
}

/// `winuser.h` `INPUT` (40 bytes on x64 because `MOUSEINPUT` is 32 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
struct INPUT {
    r#type: u32,
    u: InputUnion,
}

// Compile-time Win64 x86_64 ABI verification.
const _: () = {
    assert!(size_of::<WAVEFORMATEX>() == 18);
    assert!(offset_of!(WAVEFORMATEX, w_format_tag) == 0);
    assert!(offset_of!(WAVEFORMATEX, n_channels) == 2);
    assert!(offset_of!(WAVEFORMATEX, n_samples_per_sec) == 4);
    assert!(offset_of!(WAVEFORMATEX, n_avg_bytes_per_sec) == 8);
    assert!(offset_of!(WAVEFORMATEX, n_block_align) == 12);
    assert!(offset_of!(WAVEFORMATEX, w_bits_per_sample) == 14);
    assert!(offset_of!(WAVEFORMATEX, cb_size) == 16);

    assert!(size_of::<WAVEHDR>() == 48);
    assert!(offset_of!(WAVEHDR, lp_data) == 0);
    assert!(offset_of!(WAVEHDR, dw_buffer_length) == 8);
    assert!(offset_of!(WAVEHDR, dw_bytes_recorded) == 12);
    assert!(offset_of!(WAVEHDR, dw_user) == 16);
    assert!(offset_of!(WAVEHDR, dw_flags) == 24);
    assert!(offset_of!(WAVEHDR, dw_loops) == 28);
    assert!(offset_of!(WAVEHDR, lp_next) == 32);
    assert!(offset_of!(WAVEHDR, reserved) == 40);

    assert!(size_of::<WAVEINCAPSW>() == 80);
    assert!(offset_of!(WAVEINCAPSW, w_mid) == 0);
    assert!(offset_of!(WAVEINCAPSW, w_pid) == 2);
    assert!(offset_of!(WAVEINCAPSW, v_driver_version) == 4);
    assert!(offset_of!(WAVEINCAPSW, sz_pname) == 8);
    assert!(offset_of!(WAVEINCAPSW, dw_formats) == 72);
    assert!(offset_of!(WAVEINCAPSW, w_channels) == 76);
    assert!(offset_of!(WAVEINCAPSW, w_reserved1) == 78);

    assert!(size_of::<MOUSEINPUT>() == 32);
    assert!(offset_of!(MOUSEINPUT, dw_extra_info) == 24);

    assert!(size_of::<KEYBDINPUT>() == 24);
    assert!(offset_of!(KEYBDINPUT, w_vk) == 0);
    assert!(offset_of!(KEYBDINPUT, w_scan) == 2);
    assert!(offset_of!(KEYBDINPUT, dw_flags) == 4);
    assert!(offset_of!(KEYBDINPUT, time) == 8);
    assert!(offset_of!(KEYBDINPUT, dw_extra_info) == 16);

    assert!(size_of::<HARDWAREINPUT>() == 8);
    assert!(size_of::<InputUnion>() == 32);

    assert!(size_of::<INPUT>() == 40);
    assert!(offset_of!(INPUT, r#type) == 0);
    assert!(offset_of!(INPUT, u) == 8);
};

// ---------------------------------------------------------------------------
// External Win32 functions
// ---------------------------------------------------------------------------

#[link(name = "winmm")]
unsafe extern "system" {
    fn waveInGetNumDevs() -> u32;
    fn waveInGetDevCapsW(u_device_id: usize, pwic: *mut WAVEINCAPSW, cbwic: u32) -> MMRESULT;
    fn waveInOpen(
        phwi: *mut HWAVEIN,
        u_device_id: u32,
        pwfx: *const WAVEFORMATEX,
        dw_callback: usize,
        dw_instance: usize,
        fdw_open: u32,
    ) -> MMRESULT;
    fn waveInPrepareHeader(hwi: HWAVEIN, pwh: *mut WAVEHDR, cbwh: u32) -> MMRESULT;
    fn waveInUnprepareHeader(hwi: HWAVEIN, pwh: *mut WAVEHDR, cbwh: u32) -> MMRESULT;
    fn waveInAddBuffer(hwi: HWAVEIN, pwh: *mut WAVEHDR, cbwh: u32) -> MMRESULT;
    fn waveInStart(hwi: HWAVEIN) -> MMRESULT;
    fn waveInStop(hwi: HWAVEIN) -> MMRESULT;
    fn waveInReset(hwi: HWAVEIN) -> MMRESULT;
    fn waveInClose(hwi: HWAVEIN) -> MMRESULT;
    fn waveInGetErrorTextW(mmr_error: MMRESULT, psz_text: *mut u16, cch_text: u32) -> MMRESULT;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetAsyncKeyState(v_key: i32) -> i16;
    fn OpenClipboard(h_wnd_new_owner: HWND) -> BOOL;
    fn CloseClipboard() -> BOOL;
    fn EmptyClipboard() -> BOOL;
    fn SetClipboardData(u_format: u32, h_mem: HANDLE) -> HANDLE;
    fn GetClipboardData(u_format: u32) -> HANDLE;
    fn SendInput(c_inputs: u32, p_inputs: *const INPUT, cb_size: i32) -> u32;
}

type ConsoleCtrlHandler = unsafe extern "system" fn(ctrl_type: u32) -> BOOL;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> HGLOBAL;
    fn GlobalLock(h_mem: HGLOBAL) -> *mut c_void;
    fn GlobalUnlock(h_mem: HGLOBAL) -> BOOL;
    fn GlobalFree(h_mem: HGLOBAL) -> HGLOBAL;
    fn GlobalSize(h_mem: HGLOBAL) -> usize;
    fn SetConsoleOutputCP(w_code_page_id: u32) -> BOOL;
    fn SetConsoleCP(w_code_page_id: u32) -> BOOL;
    fn SetConsoleCtrlHandler(handler_routine: Option<ConsoleCtrlHandler>, add: BOOL) -> BOOL;
    fn Beep(dw_freq: u32, dw_duration: u32) -> BOOL;
    fn GetLastError() -> u32;
}

// ---------------------------------------------------------------------------
// Pure testable helpers
// ---------------------------------------------------------------------------

pub fn encode_utf16_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(core::iter::once(0)).collect()
}

pub fn decode_utf16_nul(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn pcm_s16_to_f32(bytes: &[u8]) -> Vec<f32> {
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.chunks_exact(2) {
        let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
        out.push(sample as f32 / 32_768.0);
    }
    out
}

// ---------------------------------------------------------------------------
// Console setup & Ctrl+C handling
// ---------------------------------------------------------------------------

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn ctrl_handler(ctrl_type: u32) -> BOOL {
    match ctrl_type {
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT => {
            STOP_REQUESTED.store(true, Ordering::SeqCst);
            1
        }
        _ => 0,
    }
}

pub fn init_utf8_console() {
    // SAFETY: stateless Win32 calls; failure is harmless when stdout/stdin are redirected.
    unsafe {
        let _ = SetConsoleOutputCP(CP_UTF8);
        let _ = SetConsoleCP(CP_UTF8);
    }
}

pub fn install_ctrl_c_handler() -> Result<(), String> {
    STOP_REQUESTED.store(false, Ordering::SeqCst);
    // SAFETY: `ctrl_handler` has the exact Win32 signature and only writes an `AtomicBool`.
    let ok = unsafe { SetConsoleCtrlHandler(Some(ctrl_handler), 1) };
    if ok == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("SetConsoleCtrlHandler failed (error {err})"));
    }
    Ok(())
}

pub fn stop_requested() -> bool {
    STOP_REQUESTED.load(Ordering::SeqCst)
}

// ---------------------------------------------------------------------------
// Microphone enumeration & waveIn recording
// ---------------------------------------------------------------------------

fn wave_in_error(prefix: &str, code: MMRESULT) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: `buf` is a valid writable buffer of 256 UTF-16 code units.
    let rc = unsafe { waveInGetErrorTextW(code, buf.as_mut_ptr(), buf.len() as u32) };
    if rc == MMSYSERR_NOERROR {
        format!("{prefix}: {} (mmr={code})", decode_utf16_nul(&buf))
    } else {
        format!("{prefix}: mmr={code}")
    }
}

pub fn list_mics() -> Vec<MicDevice> {
    // SAFETY: stateless WinMM query.
    let count = unsafe { waveInGetNumDevs() };
    let mut devices = Vec::with_capacity(count as usize);
    for id in 0..count {
        // SAFETY: `WAVEINCAPSW` is plain integer data; zero-initialization is valid.
        let mut caps: WAVEINCAPSW = unsafe { mem::zeroed() };
        let rc = unsafe {
            waveInGetDevCapsW(id as usize, &mut caps, size_of::<WAVEINCAPSW>() as u32)
        };
        if rc == MMSYSERR_NOERROR {
            devices.push(MicDevice {
                id,
                name: decode_utf16_nul(&caps.sz_pname),
            });
        }
    }
    devices
}

/// Heap-allocated buffer owned via raw pointer so `winmm.dll` can write to `hdr`
/// and `data` concurrently without violating Rust `&mut` aliasing rules.
#[repr(C)]
struct WaveBuf {
    hdr: WAVEHDR,
    data: [u8; BUF_BYTES],
}

struct BufSlot {
    ptr: *mut WaveBuf,
    prepared: bool,
    queued: bool,
}

// SAFETY: `BufSlot` pointers have unique ownership inside `CaptureState` and are only
// accessed by one thread at a time (polling thread while running, caller after join).
unsafe impl Send for BufSlot {}

struct CaptureState {
    hwi: HWAVEIN,
    slots: Vec<BufSlot>,
    pcm: Arc<Mutex<Vec<u8>>>,
    stop: Arc<AtomicBool>,
}

// SAFETY: `CaptureState` exclusively owns `hwi` and `slots`; ownership moves into
// the polling thread and returns on `join()` before reset/unprepare/close.
unsafe impl Send for CaptureState {}

impl CaptureState {
    fn drain_done(&mut self, requeue: bool) {
        let mut local_bytes = Vec::new();
        for slot in &mut self.slots {
            if !slot.queued {
                continue;
            }
            // SAFETY: `slot.ptr` is a live heap allocation returned by `Box::into_raw`;
            // volatile reads avoid cached loads of fields written by WinMM.
            let flags = unsafe { ptr::read_volatile(ptr::addr_of!((*slot.ptr).hdr.dw_flags)) };
            if flags & WHDR_DONE == 0 {
                continue;
            }
            fence(Ordering::Acquire);
            let recorded =
                unsafe { ptr::read_volatile(ptr::addr_of!((*slot.ptr).hdr.dw_bytes_recorded)) };
            let n = (recorded as usize).min(BUF_BYTES);
            if n > 0 {
                // SAFETY: driver finished writing `n <= BUF_BYTES` bytes before setting `WHDR_DONE`.
                let slice = unsafe { core::slice::from_raw_parts(ptr::addr_of!((*slot.ptr).data) as *const u8, n) };
                local_bytes.extend_from_slice(slice);
            }
            slot.queued = false;

            if requeue && !self.stop.load(Ordering::Acquire) {
                unsafe {
                    let hdr = ptr::addr_of_mut!((*slot.ptr).hdr);
                    ptr::write_volatile(ptr::addr_of_mut!((*hdr).dw_bytes_recorded), 0);
                    // Preserve WHDR_PREPARED and other driver flags; clear only WHDR_DONE.
                    ptr::write_volatile(ptr::addr_of_mut!((*hdr).dw_flags), flags & !WHDR_DONE);
                    let rc = waveInAddBuffer(self.hwi, hdr, size_of::<WAVEHDR>() as u32);
                    if rc == MMSYSERR_NOERROR {
                        slot.queued = true;
                    }
                }
            }
        }
        if !local_bytes.is_empty() {
            if let Ok(mut guard) = self.pcm.lock() {
                guard.extend_from_slice(&local_bytes);
            }
        }
    }

    fn cleanup(&mut self) {
        if !self.hwi.is_null() {
            // SAFETY: polling thread has already exited; `hwi` is owned exclusively here.
            unsafe {
                let _ = waveInStop(self.hwi);
                let _ = waveInReset(self.hwi);
            }
            // Collect any audio captured in buffers returned by `waveInReset`.
            self.drain_done(false);

            let mut all_unprepared = true;
            for slot in &mut self.slots {
                if slot.prepared {
                    // SAFETY: buffer header is still live and `waveInReset` returned queued buffers.
                    let hdr = unsafe { ptr::addr_of_mut!((*slot.ptr).hdr) };
                    let rc = unsafe { waveInUnprepareHeader(self.hwi, hdr, size_of::<WAVEHDR>() as u32) };
                    if rc == MMSYSERR_NOERROR {
                        slot.prepared = false;
                        slot.queued = false;
                    } else {
                        all_unprepared = false;
                    }
                }
            }
            // SAFETY: closing releases driver ownership of headers; if unprepare failed unexpectedly,
            // leak only that slot's box after close instead of risking a use-after-free.
            let close_rc = unsafe { waveInClose(self.hwi) };
            self.hwi = ptr::null_mut();

            if close_rc == MMSYSERR_NOERROR || all_unprepared {
                for slot in self.slots.drain(..) {
                    if !slot.prepared {
                        // SAFETY: header is no longer prepared or owned by WinMM.
                        unsafe { drop(Box::from_raw(slot.ptr)) };
                    }
                }
            } else {
                self.slots.clear();
            }
        } else {
            for slot in self.slots.drain(..) {
                if !slot.prepared {
                    // SAFETY: never handed to WinMM or already unprepared.
                    unsafe { drop(Box::from_raw(slot.ptr)) };
                }
            }
        }
    }
}

impl Drop for CaptureState {
    fn drop(&mut self) {
        self.cleanup();
    }
}

pub struct MicRecorder {
    stop: Arc<AtomicBool>,
    pcm: Arc<Mutex<Vec<u8>>>,
    worker: Option<JoinHandle<CaptureState>>,
}

impl MicRecorder {
    pub fn start(device_id: Option<u32>) -> Result<Self, String> {
        let dev_id = device_id.unwrap_or(WAVE_MAPPER);
        let fmt = WAVEFORMATEX {
            w_format_tag: WAVE_FORMAT_PCM,
            n_channels: CHANNELS,
            n_samples_per_sec: SAMPLE_RATE,
            n_avg_bytes_per_sec: AVG_BYTES_PER_SEC,
            n_block_align: BLOCK_ALIGN,
            w_bits_per_sample: BITS_PER_SAMPLE,
            cb_size: 0,
        };

        let mut hwi: HWAVEIN = ptr::null_mut();
        // SAFETY: `fmt` is initialized for 16 kHz mono s16le PCM and lives across `waveInOpen`.
        let rc = unsafe {
            waveInOpen(
                &mut hwi,
                dev_id,
                &fmt,
                0,
                0,
                CALLBACK_NULL,
            )
        };
        if rc != MMSYSERR_NOERROR {
            return Err(wave_in_error("waveInOpen failed", rc));
        }

        let pcm = Arc::new(Mutex::new(Vec::with_capacity(AVG_BYTES_PER_SEC as usize * 4)));
        let stop = Arc::new(AtomicBool::new(false));
        let mut state = CaptureState {
            hwi,
            slots: Vec::with_capacity(NUM_BUFS),
            pcm: Arc::clone(&pcm),
            stop: Arc::clone(&stop),
        };

        for _ in 0..NUM_BUFS {
            let raw = Box::into_raw(Box::new(WaveBuf {
                hdr: WAVEHDR {
                    lp_data: ptr::null_mut(),
                    dw_buffer_length: BUF_BYTES as u32,
                    dw_bytes_recorded: 0,
                    dw_user: 0,
                    dw_flags: 0,
                    dw_loops: 0,
                    lp_next: ptr::null_mut(),
                    reserved: 0,
                },
                data: [0u8; BUF_BYTES],
            }));
            // SAFETY: `raw` is uniquely owned here and points inside the heap allocation.
            let hdr = unsafe {
                let data_ptr = ptr::addr_of_mut!((*raw).data) as *mut u8;
                let hdr_ptr = ptr::addr_of_mut!((*raw).hdr);
                (*hdr_ptr).lp_data = data_ptr;
                hdr_ptr
            };
            let mut slot = BufSlot {
                ptr: raw,
                prepared: false,
                queued: false,
            };

            let prep_rc = unsafe { waveInPrepareHeader(state.hwi, hdr, size_of::<WAVEHDR>() as u32) };
            if prep_rc != MMSYSERR_NOERROR {
                state.slots.push(slot);
                state.cleanup();
                return Err(wave_in_error("waveInPrepareHeader failed", prep_rc));
            }
            slot.prepared = true;

            let add_rc = unsafe { waveInAddBuffer(state.hwi, hdr, size_of::<WAVEHDR>() as u32) };
            if add_rc != MMSYSERR_NOERROR {
                state.slots.push(slot);
                state.cleanup();
                return Err(wave_in_error("waveInAddBuffer failed", add_rc));
            }
            slot.queued = true;
            state.slots.push(slot);
        }

        // SAFETY: all buffers are prepared and queued on `state.hwi`.
        let start_rc = unsafe { waveInStart(state.hwi) };
        if start_rc != MMSYSERR_NOERROR {
            state.cleanup();
            return Err(wave_in_error("waveInStart failed", start_rc));
        }

        let stop_bg = Arc::clone(&stop);
        let handle = thread::Builder::new()
            .name("tinyasr-wavein".to_string())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    state.drain_done(true);
                    thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
                }
                state
            });

        match handle {
            Ok(worker) => Ok(Self {
                stop,
                pcm,
                worker: Some(worker),
            }),
            Err(e) => Err(format!("failed to spawn waveIn polling thread: {e}")),
        }
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            if let Ok(mut state) = worker.join() {
                state.cleanup();
            }
        }
    }

    pub fn stop(mut self) -> Vec<f32> {
        self.shutdown();
        let bytes = self
            .pcm
            .lock()
            .map(|mut g| mem::take(&mut *g))
            .unwrap_or_default();
        pcm_s16_to_f32(&bytes)
    }
}

impl Drop for MicRecorder {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------
// Hotkeys & SendInput
// ---------------------------------------------------------------------------

#[inline]
fn is_vk_down(vk: i32) -> bool {
    // SAFETY: stateless Win32 key state query.
    unsafe { GetAsyncKeyState(vk) < 0 }
}

pub fn is_hotkey_down(hk: Hotkey) -> bool {
    match hk {
        Hotkey::RightCtrl => is_vk_down(VK_RCONTROL),
        Hotkey::RightAlt => is_vk_down(VK_RMENU),
        Hotkey::CtrlSpace => {
            (is_vk_down(VK_CONTROL) || is_vk_down(VK_LCONTROL) || is_vk_down(VK_RCONTROL))
                && is_vk_down(VK_SPACE)
        }
        Hotkey::F8 => is_vk_down(VK_F8),
        Hotkey::F9 => is_vk_down(VK_F9),
    }
}

pub fn wait_modifiers_released(timeout_ms: u64) {
    const MODS: [i32; 11] = [
        VK_CONTROL,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_MENU,
        VK_LMENU,
        VK_RMENU,
        VK_SHIFT,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LWIN,
        VK_RWIN,
    ];
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        if !MODS.iter().any(|&vk| is_vk_down(vk)) {
            return;
        }
        if Instant::now() >= deadline {
            return;
        }
        thread::sleep(Duration::from_millis(MODIFIER_POLL_MS));
    }
}

fn key_input(vk: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        u: InputUnion {
            ki: KEYBDINPUT {
                w_vk: vk,
                w_scan: 0,
                dw_flags: flags,
                time: 0,
                dw_extra_info: 0,
            },
        },
    }
}

pub fn send_ctrl_v() -> Result<(), String> {
    wait_modifiers_released(MODIFIER_WAIT_MS);
    let inputs = [
        key_input(VK_CONTROL as u16, 0),
        key_input(VK_V, 0),
        key_input(VK_V, KEYEVENTF_KEYUP),
        key_input(VK_CONTROL as u16, KEYEVENTF_KEYUP),
    ];
    // SAFETY: `inputs` contains 4 initialized `INPUT` structs sized identically to Win64 `INPUT`.
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        let err = unsafe { GetLastError() };
        return Err(format!("SendInput sent {sent}/{} events (error {err})", inputs.len()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Unicode clipboard
// ---------------------------------------------------------------------------

struct ClipboardGuard;

impl ClipboardGuard {
    fn open() -> Result<Self, String> {
        let mut last_err = 0u32;
        for attempt in 0..CLIPBOARD_RETRIES {
            // SAFETY: null HWND associates clipboard ownership with the current task.
            if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                return Ok(Self);
            }
            last_err = unsafe { GetLastError() };
            if attempt + 1 < CLIPBOARD_RETRIES {
                thread::sleep(Duration::from_millis(CLIPBOARD_RETRY_MS));
            }
        }
        Err(format!("OpenClipboard failed after {CLIPBOARD_RETRIES} retries (error {last_err})"))
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: only constructed when `OpenClipboard` succeeded.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let _guard = ClipboardGuard::open()?;
    // SAFETY: clipboard is open and owned by this guard.
    if unsafe { EmptyClipboard() } == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("EmptyClipboard failed (error {err})"));
    }

    let utf16 = encode_utf16_nul(text);
    let byte_len = utf16
        .len()
        .checked_mul(size_of::<u16>())
        .ok_or_else(|| "clipboard text too large".to_string())?;

    // SAFETY: `GMEM_MOVEABLE` is required by `SetClipboardData`.
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) };
    if hmem.is_null() {
        let err = unsafe { GetLastError() };
        return Err(format!("GlobalAlloc({byte_len}) failed (error {err})"));
    }

    // SAFETY: `hmem` is a valid global memory block we still own.
    let dst = unsafe { GlobalLock(hmem) } as *mut u16;
    if dst.is_null() {
        let err = unsafe { GetLastError() };
        unsafe {
            let _ = GlobalFree(hmem);
        }
        return Err(format!("GlobalLock failed (error {err})"));
    }

    // SAFETY: `dst` has capacity `byte_len == utf16.len() * 2`; `utf16` is disjoint.
    unsafe {
        ptr::copy_nonoverlapping(utf16.as_ptr(), dst, utf16.len());
        let _ = GlobalUnlock(hmem);
    }

    // SAFETY: ownership of `hmem` transfers to Windows on success; free ONLY on failure.
    let res = unsafe { SetClipboardData(CF_UNICODETEXT, hmem) };
    if res.is_null() {
        let err = unsafe { GetLastError() };
        unsafe {
            let _ = GlobalFree(hmem);
        }
        return Err(format!("SetClipboardData failed (error {err})"));
    }
    Ok(())
}

pub fn get_clipboard_text() -> Option<String> {
    let _guard = ClipboardGuard::open().ok()?;
    // SAFETY: clipboard is open; returned handle is owned by the OS and must NOT be freed.
    let hmem = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if hmem.is_null() {
        return None;
    }
    let byte_len = unsafe { GlobalSize(hmem) };
    if byte_len < size_of::<u16>() {
        return None;
    }
    let ptr = unsafe { GlobalLock(hmem) } as *const u16;
    if ptr.is_null() {
        return None;
    }
    let u16_len = byte_len / size_of::<u16>();
    // SAFETY: `ptr` is locked until `GlobalUnlock` and `CloseClipboard` run below.
    let text = unsafe {
        let slice = core::slice::from_raw_parts(ptr, u16_len);
        let decoded = decode_utf16_nul(slice);
        let _ = GlobalUnlock(hmem);
        decoded
    };
    Some(text)
}

// ---------------------------------------------------------------------------
// Audio feedback
// ---------------------------------------------------------------------------

pub fn beep_start() {
    // SAFETY: stateless Win32 audio cue.
    unsafe {
        let _ = Beep(880, 60);
    }
}

pub fn beep_done() {
    // SAFETY: stateless Win32 audio cue.
    unsafe {
        let _ = Beep(1_175, 80);
    }
}

pub fn beep_error() {
    // SAFETY: stateless Win32 audio cue.
    unsafe {
        let _ = Beep(300, 140);
    }
}

// ---------------------------------------------------------------------------
// Unit tests (no live audio/clipboard/SendInput side effects)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win64_struct_layouts() {
        assert_eq!(size_of::<WAVEFORMATEX>(), 18);
        assert_eq!(offset_of!(WAVEFORMATEX, w_format_tag), 0);
        assert_eq!(offset_of!(WAVEFORMATEX, n_channels), 2);
        assert_eq!(offset_of!(WAVEFORMATEX, n_samples_per_sec), 4);
        assert_eq!(offset_of!(WAVEFORMATEX, n_avg_bytes_per_sec), 8);
        assert_eq!(offset_of!(WAVEFORMATEX, n_block_align), 12);
        assert_eq!(offset_of!(WAVEFORMATEX, w_bits_per_sample), 14);
        assert_eq!(offset_of!(WAVEFORMATEX, cb_size), 16);

        assert_eq!(size_of::<WAVEHDR>(), 48);
        assert_eq!(offset_of!(WAVEHDR, lp_data), 0);
        assert_eq!(offset_of!(WAVEHDR, dw_buffer_length), 8);
        assert_eq!(offset_of!(WAVEHDR, dw_bytes_recorded), 12);
        assert_eq!(offset_of!(WAVEHDR, dw_user), 16);
        assert_eq!(offset_of!(WAVEHDR, dw_flags), 24);
        assert_eq!(offset_of!(WAVEHDR, dw_loops), 28);
        assert_eq!(offset_of!(WAVEHDR, lp_next), 32);
        assert_eq!(offset_of!(WAVEHDR, reserved), 40);

        assert_eq!(size_of::<WAVEINCAPSW>(), 80);
        assert_eq!(offset_of!(WAVEINCAPSW, w_mid), 0);
        assert_eq!(offset_of!(WAVEINCAPSW, w_pid), 2);
        assert_eq!(offset_of!(WAVEINCAPSW, v_driver_version), 4);
        assert_eq!(offset_of!(WAVEINCAPSW, sz_pname), 8);
        assert_eq!(offset_of!(WAVEINCAPSW, dw_formats), 72);
        assert_eq!(offset_of!(WAVEINCAPSW, w_channels), 76);
        assert_eq!(offset_of!(WAVEINCAPSW, w_reserved1), 78);

        assert_eq!(size_of::<MOUSEINPUT>(), 32);
        assert_eq!(size_of::<KEYBDINPUT>(), 24);
        assert_eq!(offset_of!(KEYBDINPUT, dw_extra_info), 16);
        assert_eq!(size_of::<HARDWAREINPUT>(), 8);
        assert_eq!(size_of::<INPUT>(), 40);
        assert_eq!(offset_of!(INPUT, u), 8);
    }

    #[test]
    fn utf16_roundtrip_and_nul_truncation() {
        for s in ["", "Halo dunia!", "Apa kabar? — Baiknya…", "Emoji 😀✓"] {
            let enc = encode_utf16_nul(s);
            assert_eq!(enc.last(), Some(&0));
            assert_eq!(decode_utf16_nul(&enc), s);
        }
        let with_tail = [b'H' as u16, b'i' as u16, 0, b'X' as u16, b'Y' as u16];
        assert_eq!(decode_utf16_nul(&with_tail), "Hi");
        let without_nul = [b'O' as u16, b'K' as u16];
        assert_eq!(decode_utf16_nul(&without_nul), "OK");
    }

    #[test]
    fn pcm_s16_conversion_bounds_and_odd_tail() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0i16.to_le_bytes());
        bytes.extend_from_slice(&i16::MIN.to_le_bytes());
        bytes.extend_from_slice(&i16::MAX.to_le_bytes());
        bytes.extend_from_slice(&16_384i16.to_le_bytes());
        bytes.push(0xAA); // trailing odd byte ignored safely

        let samples = pcm_s16_to_f32(&bytes);
        assert_eq!(samples.len(), 4);
        assert_eq!(samples[0], 0.0);
        assert_eq!(samples[1], -1.0);
        assert!((samples[2] - (32_767.0 / 32_768.0)).abs() < 1e-7);
        assert_eq!(samples[3], 0.5);
        assert!(samples.iter().all(|&v| (-1.0..=1.0).contains(&v)));
    }
}
