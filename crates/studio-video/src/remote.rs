//! One local USB MIDI input. Scanning does not arm anything. The device
//! handle owns the only input port and disconnects on drop.

const LOST: &str = "MIDI inputs changed. Choose a controller again.";
pub const ACTIONS: usize = 9;

fn label(name: &[u8], uid: i32) -> String {
    let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    let name: String = String::from_utf8_lossy(&name[..end])
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(64)
        .collect();
    format!("{} · {uid}", name.trim())
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
#[inline]
fn apply_channel_voice_msg(status: u8, d1: u8, d2: u8, held: &mut u32) -> u32 {
    if (status & 0x0F) != 0 {
        return 0;
    }
    match status & 0xF0 {
        0x90 if d2 > 0 => {
            if (60..=68).contains(&d1) {
                let bit = 1u32 << (d1 - 60);
                let prev = *held;
                *held = prev | bit;
                if (prev & bit) == 0 { bit } else { 0 }
            } else {
                0
            }
        }
        0x80 | 0x90 => {
            if (60..=68).contains(&d1) {
                *held &= !(1u32 << (d1 - 60));
            }
            0
        }
        0xB0 => {
            if (20..=28).contains(&d1) {
                let idx = d1 - 20;
                let held_bit = 1u32 << (ACTIONS + usize::from(idx));
                if d2 >= 64 {
                    let prev = *held;
                    *held = prev | held_bit;
                    if (prev & held_bit) == 0 {
                        1u32 << idx
                    } else {
                        0
                    }
                } else {
                    *held &= !held_bit;
                    0
                }
            } else {
                0
            }
        }
        _ => 0,
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct MidiDecoder {
    running_status: u8,
    data_needed: u8,
    data: [u8; 2],
    data_len: u8,
    in_sysex: bool,
    held: u32,
}

#[cfg(any(target_os = "linux", test))]
impl MidiDecoder {
    fn feed(&mut self, bytes: &[u8]) -> u32 {
        let mut mask = 0u32;
        for &b in bytes {
            if b >= 0xF8 {
                // System Real-Time bytes do not alter running status or SysEx state.
                continue;
            }
            if b >= 0x80 {
                self.data_len = 0;
                if b == 0xF0 {
                    self.in_sysex = true;
                    self.running_status = 0;
                    self.data_needed = 0;
                } else if b == 0xF7 {
                    self.in_sysex = false;
                    self.running_status = 0;
                    self.data_needed = 0;
                } else if b >= 0xF1 {
                    self.in_sysex = false;
                    self.running_status = 0;
                    self.data_needed = match b {
                        0xF2 => 2,
                        0xF1 | 0xF3 => 1,
                        _ => 0,
                    };
                } else {
                    self.in_sysex = false;
                    self.running_status = b;
                    self.data_needed = if (0xC0..=0xDF).contains(&b) { 1 } else { 2 };
                }
                continue;
            }
            if self.in_sysex || self.data_needed == 0 || self.running_status == 0 {
                continue;
            }
            self.data[self.data_len as usize] = b;
            self.data_len += 1;
            if self.data_len == self.data_needed {
                if self.data_needed == 2 {
                    mask |= apply_channel_voice_msg(
                        self.running_status,
                        self.data[0],
                        self.data[1],
                        &mut self.held,
                    );
                }
                self.data_len = 0;
            }
        }
        mask
    }
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
mod mailbox {
    use super::{ACTIONS, LOST};
    use std::{
        sync::{
            OnceLock,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
        time::Instant,
    };

    const MASK: u64 = (1 << ACTIONS) - 1;
    static EPOCH: OnceLock<Instant> = OnceLock::new();

    pub(super) fn millis_now() -> u64 {
        EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    pub(super) struct PressMailbox {
        // Upper 55 bits: monotonic stamp_ms when last pushed. Low 9 bits: pending edge mask.
        pending: AtomicU64,
        disconnected: AtomicBool,
    }

    impl PressMailbox {
        pub fn new() -> Self {
            let _ = millis_now();
            Self {
                pending: AtomicU64::new(0),
                disconnected: AtomicBool::new(false),
            }
        }

        pub fn push_at(&self, mask: u32, now_ms: u64) {
            let mask = u64::from(mask) & MASK;
            if mask == 0 {
                return;
            }
            let _ = self
                .pending
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                    let prev_mask = cur & MASK;
                    let prev_ms = cur >> ACTIONS;
                    let combined = if prev_mask != 0 && now_ms.saturating_sub(prev_ms) <= 250 {
                        prev_mask | mask
                    } else {
                        mask
                    };
                    Some((now_ms << ACTIONS) | combined)
                });
        }

        pub fn push(&self, mask: u32) {
            if (u64::from(mask) & MASK) != 0 {
                self.push_at(mask, millis_now());
            }
        }

        pub fn mark_disconnected(&self) {
            self.disconnected.store(true, Ordering::Release);
        }

        pub fn poll_at(&self, now_ms: u64) -> Result<[bool; ACTIONS], &'static str> {
            let word = self.pending.swap(0, Ordering::AcqRel);
            if self.disconnected.load(Ordering::Acquire) {
                return Err(LOST);
            }
            let mask = (word & MASK) as u32;
            if mask == 0 {
                return Ok([false; ACTIONS]);
            }
            let stamp_ms = word >> ACTIONS;
            if now_ms.saturating_sub(stamp_ms) > 250 {
                return Ok([false; ACTIONS]);
            }
            Ok(std::array::from_fn(|i| mask & (1 << i) != 0))
        }

        pub fn poll(&self) -> Result<[bool; ACTIONS], &'static str> {
            self.poll_at(millis_now())
        }
    }
}

#[cfg(target_os = "macos")]
mod backend {
    use super::{LOST, label};
    use std::{ffi::c_void, ptr::NonNull};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RawSource {
        endpoint: u32,
        uid: i32,
        generation: u64,
        name: [u8; 256],
    }

    const _: () = assert!(size_of::<RawSource>() == 272);

    unsafe extern "C" {
        fn sf_midi_list(out: *mut RawSource, capacity: u32) -> i32;
        fn sf_midi_arm(chosen: *const RawSource) -> *mut c_void;
        fn sf_midi_poll(input: *mut c_void) -> i32;
        fn sf_midi_close(input: *mut c_void);
    }

    pub struct Source {
        raw: RawSource,
        pub label: String,
    }

    pub fn inputs() -> Result<Vec<Source>, &'static str> {
        const EMPTY: RawSource = RawSource {
            endpoint: 0,
            uid: 0,
            generation: 0,
            name: [0; 256],
        };
        let mut slots = [EMPTY; 32];
        // SAFETY: the synchronous call writes up to the given number of complete
        // records, retaining no pointers. Only read the initialised prefix.
        let n = unsafe { sf_midi_list(slots.as_mut_ptr(), slots.len() as u32) };
        let found = slots
            .get(..n as usize)
            .ok_or("Could not scan USB MIDI inputs. Try again.")?;
        Ok(found
            .iter()
            .map(|&raw| Source {
                label: label(&raw.name, raw.uid),
                raw,
            })
            .collect())
    }

    pub struct Input(NonNull<c_void>);

    impl Source {
        pub fn arm(&self) -> Result<Input, &'static str> {
            // SAFETY: the native call rechecks the endpoint, driver, unique ID
            // and generation, copies the record and returns one retained handle.
            NonNull::new(unsafe { sf_midi_arm(&self.raw) })
                .map(Input)
                .ok_or("Could not arm this MIDI input. Reconnect it and scan again.")
        }
    }

    impl Input {
        /// New presses since the last poll across all 9 actions.
        pub fn poll(&mut self) -> Result<[bool; super::ACTIONS], &'static str> {
            // SAFETY: only this input owns the retained handle. Native delivery
            // uses an independent, bounded atomic mailbox with no Rust pointers.
            let mask = unsafe { sf_midi_poll(self.0.as_ptr()) };
            let bound = 1i32 << super::ACTIONS;
            if !(0..bound).contains(&mask) {
                return Err(LOST);
            }
            Ok(std::array::from_fn(|i| mask & (1 << i) != 0))
        }
    }

    impl Drop for Input {
        fn drop(&mut self) {
            // SAFETY: exactly one release of the handle retained by sf_midi_arm.
            unsafe { sf_midi_close(self.0.as_ptr()) }
        }
    }
}

#[cfg(target_os = "linux")]
mod backend {
    use super::{MidiDecoder, label, mailbox::PressMailbox};
    use std::{
        ffi::{CString, c_char},
        fs,
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread::{self, JoinHandle},
    };

    unsafe extern "C" {
        fn sf_midi_linux_open(path: *const c_char) -> i32;
        fn sf_midi_linux_read(fd: i32, buf: *mut u8, cap: usize, timeout_ms: i32) -> i32;
        fn sf_midi_linux_close(fd: i32);
    }

    pub struct Source {
        card: i32,
        dev_name: String,
        sysfs_path: PathBuf,
        dev_path: CString,
        pub label: String,
    }

    fn parse_midi_entry(name: &str) -> Option<(i32, i32)> {
        let rest = name.strip_prefix("midiC")?;
        let (card_s, dev_s) = rest.split_once('D')?;
        Some((card_s.parse().ok()?, dev_s.parse().ok()?))
    }

    fn verify_usb_card(card: i32) -> Option<String> {
        let card_dir = PathBuf::from(format!("/sys/class/sound/card{card}"));
        let device_link = fs::canonicalize(card_dir.join("device")).ok()?;
        let device_str = device_link.to_string_lossy().to_ascii_lowercase();
        if !device_str.contains("/usb")
            || device_str.contains("virmidi")
            || device_str.contains("/virtual")
        {
            return None;
        }
        let id_bytes = fs::read(card_dir.join("id")).ok()?;
        let trimmed = String::from_utf8_lossy(&id_bytes).trim().to_owned();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("virmidi") {
            return None;
        }
        Some(trimmed)
    }

    pub fn inputs() -> Result<Vec<Source>, &'static str> {
        let Ok(entries) = fs::read_dir("/sys/class/sound") else {
            return Ok(Vec::new());
        };
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((card, dev)) = parse_midi_entry(&name) else {
                continue;
            };
            let Some(card_name) = verify_usb_card(card) else {
                continue;
            };
            let dev_node = format!("/dev/snd/{name}");
            let Ok(dev_cstr) = CString::new(dev_node.as_str()) else {
                continue;
            };
            if fs::metadata(&dev_node).is_err() {
                continue;
            }
            let uid = (card << 8) | dev;
            found.push(Source {
                card,
                dev_name: card_name.clone(),
                sysfs_path: entry.path(),
                dev_path: dev_cstr,
                label: label(card_name.as_bytes(), uid),
            });
            if found.len() >= 32 {
                break;
            }
        }
        found.sort_by(|a, b| a.label.cmp(&b.label));
        Ok(found)
    }

    pub struct Input {
        mailbox: Arc<PressMailbox>,
        stop: Arc<AtomicBool>,
        worker: Option<JoinHandle<()>>,
    }

    impl Source {
        pub fn arm(&self) -> Result<Input, &'static str> {
            let current_name = verify_usb_card(self.card);
            if current_name.as_deref() != Some(self.dev_name.as_str()) || !self.sysfs_path.exists()
            {
                return Err("Could not arm this MIDI input. Reconnect it and scan again.");
            }
            let fd = unsafe { sf_midi_linux_open(self.dev_path.as_ptr()) };
            if fd < 0 {
                return Err("Could not arm this MIDI input. Reconnect it and scan again.");
            }
            let mailbox = Arc::new(PressMailbox::new());
            let stop = Arc::new(AtomicBool::new(false));
            let worker_mailbox = mailbox.clone();
            let worker_stop = stop.clone();
            let sysfs = self.sysfs_path.clone();
            let Ok(worker) = thread::Builder::new()
                .name("Studio MIDI".into())
                .spawn(move || {
                    let mut decoder = MidiDecoder::default();
                    let mut buf = [0u8; 256];
                    while !worker_stop.load(Ordering::Acquire) {
                        let n = unsafe { sf_midi_linux_read(fd, buf.as_mut_ptr(), buf.len(), 50) };
                        if n > 0 {
                            let mask = decoder.feed(&buf[..n as usize]);
                            worker_mailbox.push(mask);
                        } else if n < 0 {
                            worker_mailbox.mark_disconnected();
                            break;
                        } else if !sysfs.exists() {
                            worker_mailbox.mark_disconnected();
                            break;
                        }
                    }
                    unsafe { sf_midi_linux_close(fd) };
                })
            else {
                unsafe { sf_midi_linux_close(fd) };
                return Err("Could not arm this MIDI input. Reconnect it and scan again.");
            };
            Ok(Input {
                mailbox,
                stop,
                worker: Some(worker),
            })
        }
    }

    impl Input {
        /// New presses since the last poll across all 9 actions.
        pub fn poll(&mut self) -> Result<[bool; super::ACTIONS], &'static str> {
            self.mailbox.poll()
        }
    }

    impl Drop for Input {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

#[cfg(windows)]
mod backend {
    use super::{apply_channel_voice_msg, label, mailbox::PressMailbox};
    use std::{
        ffi::{c_char, c_void},
        mem::size_of,
        sync::{
            Arc,
            atomic::{AtomicU32, Ordering},
        },
    };

    const MAXPNAMELEN: usize = 32;
    const CALLBACK_FUNCTION: u32 = 0x0003_0000;
    const MIM_CLOSE: u32 = 0x3C2;
    const MIM_DATA: u32 = 0x3C3;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MidiInCapsW {
        w_mid: u16,
        w_pid: u16,
        v_driver_version: u32,
        sz_pname: [u16; MAXPNAMELEN],
        dw_support: u32,
    }

    const _: () = assert!(size_of::<MidiInCapsW>() == 76);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(lpLibFileName: *const u16) -> *mut c_void;
        fn GetProcAddress(hModule: *mut c_void, lpProcName: *const c_char) -> *const c_void;
        fn FreeLibrary(hLibModule: *mut c_void) -> i32;
    }

    type MidiInGetNumDevsFn = unsafe extern "system" fn() -> u32;
    type MidiInGetDevCapsWFn = unsafe extern "system" fn(usize, *mut MidiInCapsW, u32) -> u32;
    type MidiInOpenFn = unsafe extern "system" fn(*mut *mut c_void, u32, usize, usize, u32) -> u32;
    type MidiInCtrlFn = unsafe extern "system" fn(*mut c_void) -> u32;

    struct WinmmApi {
        lib: *mut c_void,
        get_num_devs: MidiInGetNumDevsFn,
        get_dev_caps: MidiInGetDevCapsWFn,
        open: MidiInOpenFn,
        start: MidiInCtrlFn,
        stop: MidiInCtrlFn,
        reset: MidiInCtrlFn,
        close: MidiInCtrlFn,
    }

    unsafe fn resolve_sym(lib: *mut c_void, name: &[u8]) -> Option<*const c_void> {
        let ptr = unsafe { GetProcAddress(lib, name.as_ptr().cast()) };
        (!ptr.is_null()).then_some(ptr)
    }

    impl WinmmApi {
        fn load() -> Option<Self> {
            let name: [u16; 10] = [
                b'w' as u16,
                b'i' as u16,
                b'n' as u16,
                b'm' as u16,
                b'm' as u16,
                b'.' as u16,
                b'd' as u16,
                b'l' as u16,
                b'l' as u16,
                0,
            ];
            let lib = unsafe { LoadLibraryW(name.as_ptr()) };
            if lib.is_null() {
                return None;
            }
            let api = unsafe {
                let Some(p1) = resolve_sym(lib, b"midiInGetNumDevs\0") else {
                    FreeLibrary(lib);
                    return None;
                };
                let Some(p2) = resolve_sym(lib, b"midiInGetDevCapsW\0") else {
                    FreeLibrary(lib);
                    return None;
                };
                let Some(p3) = resolve_sym(lib, b"midiInOpen\0") else {
                    FreeLibrary(lib);
                    return None;
                };
                let Some(p4) = resolve_sym(lib, b"midiInStart\0") else {
                    FreeLibrary(lib);
                    return None;
                };
                let Some(p5) = resolve_sym(lib, b"midiInStop\0") else {
                    FreeLibrary(lib);
                    return None;
                };
                let Some(p6) = resolve_sym(lib, b"midiInReset\0") else {
                    FreeLibrary(lib);
                    return None;
                };
                let Some(p7) = resolve_sym(lib, b"midiInClose\0") else {
                    FreeLibrary(lib);
                    return None;
                };
                Self {
                    lib,
                    get_num_devs: std::mem::transmute::<*const c_void, MidiInGetNumDevsFn>(p1),
                    get_dev_caps: std::mem::transmute::<*const c_void, MidiInGetDevCapsWFn>(p2),
                    open: std::mem::transmute::<*const c_void, MidiInOpenFn>(p3),
                    start: std::mem::transmute::<*const c_void, MidiInCtrlFn>(p4),
                    stop: std::mem::transmute::<*const c_void, MidiInCtrlFn>(p5),
                    reset: std::mem::transmute::<*const c_void, MidiInCtrlFn>(p6),
                    close: std::mem::transmute::<*const c_void, MidiInCtrlFn>(p7),
                }
            };
            Some(api)
        }
    }

    impl Drop for WinmmApi {
        fn drop(&mut self) {
            if !self.lib.is_null() {
                unsafe { FreeLibrary(self.lib) };
            }
        }
    }

    fn caps_name(caps: &MidiInCapsW) -> String {
        let end = caps
            .sz_pname
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(MAXPNAMELEN);
        String::from_utf16_lossy(&caps.sz_pname[..end])
    }

    fn is_virtual_name(name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        [
            "loopmidi",
            "microsoft gs",
            "midi mapper",
            "virtual",
            "synth",
            "wavetable",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
    }

    pub struct Source {
        id: u32,
        w_mid: u16,
        w_pid: u16,
        pname: [u16; MAXPNAMELEN],
        pub label: String,
    }

    pub fn inputs() -> Result<Vec<Source>, &'static str> {
        let Some(api) = WinmmApi::load() else {
            return Ok(Vec::new());
        };
        let count = unsafe { (api.get_num_devs)() }.min(32);
        let mut out = Vec::new();
        for id in 0..count {
            let mut caps = MidiInCapsW {
                w_mid: 0,
                w_pid: 0,
                v_driver_version: 0,
                sz_pname: [0; MAXPNAMELEN],
                dw_support: 0,
            };
            if unsafe {
                (api.get_dev_caps)(id as usize, &mut caps, size_of::<MidiInCapsW>() as u32)
            } != 0
            {
                continue;
            }
            let name = caps_name(&caps);
            if name.trim().is_empty() || is_virtual_name(&name) {
                continue;
            }
            let uid = i32::from(caps.w_mid) << 16 | i32::from(caps.w_pid);
            out.push(Source {
                id,
                w_mid: caps.w_mid,
                w_pid: caps.w_pid,
                pname: caps.sz_pname,
                label: label(name.as_bytes(), uid ^ id as i32),
            });
        }
        Ok(out)
    }

    struct WinMidiState {
        held: AtomicU32,
        mailbox: PressMailbox,
    }

    unsafe extern "system" fn midi_in_proc(
        _hmi: *mut c_void,
        w_msg: u32,
        dw_instance: usize,
        dw_param1: usize,
        _dw_param2: usize,
    ) {
        if dw_instance == 0 {
            return;
        }
        let state = unsafe { &*(dw_instance as *const WinMidiState) };
        if w_msg == MIM_CLOSE {
            state.mailbox.mark_disconnected();
        } else if w_msg == MIM_DATA {
            let msg = dw_param1 as u32;
            let status = (msg & 0xFF) as u8;
            let d1 = ((msg >> 8) & 0xFF) as u8;
            let d2 = ((msg >> 16) & 0xFF) as u8;
            let mut held = state.held.load(Ordering::Acquire);
            let mask = apply_channel_voice_msg(status, d1, d2, &mut held);
            state.held.store(held, Ordering::Release);
            state.mailbox.push(mask);
        }
    }

    pub struct Input {
        api: WinmmApi,
        handle: *mut c_void,
        state_ptr: *const WinMidiState,
        state: Arc<WinMidiState>,
    }

    // SAFETY: handle and state are owned exclusively by Input on one thread;
    // winmm.dll handle close executes cleanly in Drop on the owning thread.
    unsafe impl Send for Input {}

    impl Source {
        pub fn arm(&self) -> Result<Input, &'static str> {
            let api = WinmmApi::load()
                .ok_or("Could not arm this MIDI input. Reconnect it and scan again.")?;
            let mut caps = MidiInCapsW {
                w_mid: 0,
                w_pid: 0,
                v_driver_version: 0,
                sz_pname: [0; MAXPNAMELEN],
                dw_support: 0,
            };
            if unsafe {
                (api.get_dev_caps)(self.id as usize, &mut caps, size_of::<MidiInCapsW>() as u32)
            } != 0
                || caps.w_mid != self.w_mid
                || caps.w_pid != self.w_pid
                || caps.sz_pname != self.pname
            {
                return Err("Could not arm this MIDI input. Reconnect it and scan again.");
            }
            let state = Arc::new(WinMidiState {
                held: AtomicU32::new(0),
                mailbox: PressMailbox::new(),
            });
            let state_ptr = Arc::into_raw(state.clone());
            let mut handle: *mut c_void = std::ptr::null_mut();
            let opened = unsafe {
                (api.open)(
                    &mut handle,
                    self.id,
                    midi_in_proc as *const () as usize,
                    state_ptr as usize,
                    CALLBACK_FUNCTION,
                )
            };
            if opened != 0 || handle.is_null() {
                unsafe { drop(Arc::from_raw(state_ptr)) };
                return Err("Could not arm this MIDI input. Reconnect it and scan again.");
            }
            if unsafe { (api.start)(handle) } != 0 {
                unsafe {
                    let _ = (api.close)(handle);
                    drop(Arc::from_raw(state_ptr));
                }
                return Err("Could not arm this MIDI input. Reconnect it and scan again.");
            }
            Ok(Input {
                api,
                handle,
                state_ptr,
                state,
            })
        }
    }

    impl Input {
        /// New presses since the last poll across all 9 actions.
        pub fn poll(&mut self) -> Result<[bool; super::ACTIONS], &'static str> {
            self.state.mailbox.poll()
        }
    }

    impl Drop for Input {
        fn drop(&mut self) {
            unsafe {
                let _ = (self.api.stop)(self.handle);
                let _ = (self.api.reset)(self.handle);
                let _ = (self.api.close)(self.handle);
                drop(Arc::from_raw(self.state_ptr));
            }
        }
    }
}

pub use backend::{Input, Source, inputs};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn midi1_decoder_handles_notes_ccs_running_status_sysex_and_expiry() {
        let mut dec = MidiDecoder::default();
        // Note 60..63 on Channel 1.
        assert_eq!(dec.feed(&[0x90, 60, 127, 61, 1, 62, 1, 63, 66]), 15);
        // Repeated Note On while held must not retrigger until Note Off.
        assert_eq!(dec.feed(&[0x90, 60, 64, 61, 127]), 0);
        // Note Off (0x80 and 0x90 vel 0) then re-press.
        assert_eq!(dec.feed(&[0x80, 60, 64, 0x90, 61, 0]), 0);
        assert_eq!(dec.feed(&[0x90, 60, 64, 61, 127]), 3);
        // CC 20..23 >= 64 edge detection is independent from Note held bits.
        assert_eq!(dec.feed(&[0xB0, 20, 63, 21, 64, 22, 127, 23, 64]), 14);
        // Real-time Clock (0xF8) inside stream preserves running status (still 0xB0).
        assert_eq!(dec.feed(&[0xF8, 20, 64, 21, 127]), 1);
        // SysEx and wrong channels/controllers are ignored safely.
        assert_eq!(
            dec.feed(&[0xF0, 0x7E, 0x90, 62, 127, 0xF7, 0x91, 60, 127, 0xC0, 5]),
            0
        );

        let mb = mailbox::PressMailbox::new();
        mb.push_at(0b1_0000_0101, 100);
        let mut expected = [false; ACTIONS];
        expected[0] = true;
        expected[2] = true;
        expected[8] = true;
        assert_eq!(mb.poll_at(200), Ok(expected));
        mb.push_at(0b0010, 100);
        assert_eq!(mb.poll_at(400), Ok([false; ACTIONS]));
        mb.mark_disconnected();
        assert_eq!(mb.poll_at(401), Err(LOST));
        // Expanded notes 64..68 & CCs 24..28 map to actions 4..=8.
        assert_eq!(dec.feed(&[0x90, 64, 127, 68, 64]), (1 << 4) | (1 << 8));
        assert_eq!(dec.feed(&[0xB0, 25, 127, 27, 64]), (1 << 5) | (1 << 7));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn press_edges_ignore_repeats_until_a_release() {
        use std::sync::atomic::AtomicU32;
        unsafe extern "C" {
            fn sf_midi_edges(words: *const u32, count: u32, held: *mut AtomicU32) -> u32;
        }
        let mut held = AtomicU32::new(0);
        let mut edges = |words: &[u32]| {
            // SAFETY: the native decoder reads only these complete words
            // synchronously. AtomicU32 matches C's _Atomic(uint32_t) on Mac.
            unsafe { sf_midi_edges(words.as_ptr(), words.len() as u32, &mut held) }
        };
        assert_eq!(edges(&[0x20903c7f, 0x20903d01, 0x20903e01, 0x20903f42]), 15);
        assert_eq!(edges(&[0x20903c40, 0x20903d7f]), 0);
        assert_eq!(edges(&[0x20803c40, 0x20903d00]), 0);
        assert_eq!(edges(&[0x20903c40, 0x20903d7f]), 3);
        assert_eq!(edges(&[0x20b0143f, 0x20b01540, 0x20b0167f, 0x20b01740]), 14);
        assert_eq!(edges(&[0x20b01440, 0x20b0157f]), 1);
        assert_eq!(edges(&[0x20b0153f, 0x20b01540]), 2);
        assert_eq!(edges(&[0x2090407f, 0x20904440, 0x20b0197f]), 0x130);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn unrelated_messages_and_payload_words_cannot_trigger_actions() {
        use std::sync::atomic::AtomicU32;
        unsafe extern "C" {
            fn sf_midi_edges(words: *const u32, count: u32, held: *mut AtomicU32) -> u32;
        }
        let mut held = AtomicU32::new(0);
        let words = [
            0x20913c7f, 0x21903c7f, 0x20903b7f, 0x2090457f, 0x20b0137f, 0x20b01d7f, 0x20c03c7f,
            0x20903cff, 0x10fa0000, 0x30000000, 0x20903c7f,
        ];
        // SAFETY: same native word decoder as the press edge test.
        assert_eq!(
            unsafe { sf_midi_edges(words.as_ptr(), words.len() as u32, &mut held) },
            0
        );
        assert_eq!(held.into_inner(), 0);
    }

    #[test]
    fn source_label_disambiguates_devices_and_drops_control_characters() {
        assert_eq!(label("A\n\u{202e}B\0ignored".as_bytes(), -2), "AB · -2");
        assert_ne!(label(b"Keys", 1), label(b"Keys", 2));
    }
}
