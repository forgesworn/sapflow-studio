use crate::{Input, PREVIEW_BYTES, Take};
use crate::{MasterStatus, Stream, StreamStatus, master::Master, relay};
#[cfg(test)]
use std::fs;
use std::{
    ffi::{CStr, CString, c_char, c_void},
    fs::File,
    io::{self, Read},
    path::Path,
    ptr::{self, NonNull},
};
use studio_stream::Progress;

use studio_audio::{Format, Soundcheck};

// Keep the snapshot layout in sync with native/Studio.h.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Status {
    problem: i64,
    done: i64,
    pub preview: i64,
    recording: i64,
    pub frames: i64,
    pub milliseconds: i64,
    pub dropped: i64,
    hardware: i64,
    audio: i64,
    pub peak: i64,
    pub audio_buffers: i64,
    pub peak_right: i64,
    pub clips: i64,
    pub soundcheck: Soundcheck,
    movie_issue: i64,
    pub movie_skipped: u64,
    pub stream_skipped: u64,
    camera_absent: i64,
    pub camera_losses: u64,
    pub holding_frames: u64,
    master_frame: i64,
    video_pending: i64,
}

// SAFETY: SFCamera serialises calls. The block contains interleaved,
// little-endian float32 stereo. CoreMedia can supply unaligned bytes.
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_measure(
    check: &mut Soundcheck,
    data: *const u8,
    bytes: usize,
    peaks: &mut [i64; 2],
) -> bool {
    if data.is_null() || !(8..=384000).contains(&bytes) || !bytes.is_multiple_of(8) {
        return false;
    }
    let raw = unsafe { std::slice::from_raw_parts(data, bytes) };
    let samples = raw
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let Some(block) = check.observe(CAMERA_FORMAT, samples) else {
        return false;
    };
    *peaks = block;
    true
}

const CAMERA_FORMAT: Format = Format {
    rate: 48000,
    channels: 2,
};

impl Status {
    pub fn audio_format(self) -> Option<Format> {
        self.has_audio().then_some(CAMERA_FORMAT)
    }

    pub fn finished(self) -> bool {
        self.done != 0
    }
    pub fn active(self) -> bool {
        self.recording != 0 && self.problem == 0
    }
    pub fn hardware(self) -> bool {
        self.hardware != 0
    }
    pub fn has_audio(self) -> bool {
        self.audio != 0
    }
    pub fn camera_absent(self) -> bool {
        self.camera_absent == 1
    }
    pub fn camera_switching(self) -> bool {
        self.camera_absent == 2
    }
    pub fn camera_notice(self) -> Option<&'static str> {
        if self.problem != 0 {
            return None;
        }
        if self.finished() {
            (self.camera_losses > 0).then_some(
                "Camera dropped out during the take. Holding picture covered the gap while sound continued.",
            )
        } else if self.camera_switching() {
            Some("Switching camera. Holding picture active while sound continues.")
        } else if self.camera_absent() {
            Some("Camera signal lost. Holding picture active while sound continues.")
        } else {
            None
        }
    }
    pub fn movie_error(self) -> Option<&'static str> {
        match self.movie_issue {
            0 => None,
            2 => Some(crate::SLOW_MOVIE),
            3 => Some(crate::LOW_MOVIE),
            4 => Some("Local H.264 encoder failed. Check the MP4 and WAV separately."),
            _ => Some(crate::FAILED_MOVIE),
        }
    }

    pub fn error(self) -> Option<&'static str> {
        Some(match self.problem {
            0 => return self.finished().then(|| self.movie_error()).flatten(),
            1 => {
                "Access denied. Check Camera and Microphone in System Settings → Privacy & Security."
            }
            2 => "The selected device is unavailable. Reconnect it or choose another input.",
            3 => {
                "This device combination cannot supply 720p video and the selected sound. Try a different input."
            }
            4 => {
                "Hardware H.264 encoding is unavailable or busy. Close other encoders and try again."
            }
            5 => "Could not finish the MP4. Check disk space and the take folder.",
            6 => "The encoder or drive fell behind. The take is incomplete.",
            7 => "The selected input stopped sending media. Check the end of the take.",
            8 => "No complete recording was received. Check the inputs and try again.",
            9 => "Open the packaged Mac app to request camera or microphone access.",
            10 => "Input timestamps changed unexpectedly. Check the end of the take.",
            _ => "Camera capture failed.",
        })
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NativeSwitchSnapshot {
    outcome: i64,
    problem: i64,
    seq: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraSwitch {
    Idle,
    Switching {
        target: Option<String>,
    },
    Switched {
        camera: Option<String>,
    },
    RolledBack {
        target: Option<String>,
        reason: &'static str,
    },
    Stayed {
        target: Option<String>,
        reason: &'static str,
    },
    RollbackFailed {
        target: Option<String>,
        reason: &'static str,
    },
}

impl CameraSwitch {
    pub fn is_switching(&self) -> bool {
        matches!(self, Self::Switching { .. })
    }
}

fn switch_problem_reason(problem: i64) -> &'static str {
    match problem {
        3 => "cannot supply 720p video",
        10 => "unexpected camera timing",
        _ => "camera unavailable",
    }
}

fn classify_switch(snapshot: NativeSwitchSnapshot, target_name: Option<&str>) -> CameraSwitch {
    let target = target_name.map(str::to_owned);
    match snapshot.outcome {
        1 => CameraSwitch::Switching { target },
        2 => CameraSwitch::Switched { camera: target },
        3 => CameraSwitch::RolledBack {
            target,
            reason: switch_problem_reason(snapshot.problem),
        },
        4 => CameraSwitch::Stayed {
            target,
            reason: switch_problem_reason(snapshot.problem),
        },
        5 => CameraSwitch::RollbackFailed {
            target,
            reason: switch_problem_reason(snapshot.problem),
        },
        _ => CameraSwitch::Idle,
    }
}

fn map_switch_request_code(code: i64) -> Result<(), &'static str> {
    match code {
        0 => Ok(()),
        1 => Err("Live camera switching requires an active camera with sound."),
        2 => Err("That camera is already live."),
        3 => Err("A camera switch is already in progress."),
        _ => Err("Could not start the camera switch."),
    }
}

unsafe extern "C" {
    fn sf_readback(path: *const c_char, audio: bool, bgra: *mut u8) -> i64;
    fn sf_recover(source: *const c_char, destination: *const c_char) -> i64;
    fn sf_devices() -> *mut c_char;
    fn sf_free(text: *mut c_char);
    fn sf_open(
        camera: *const c_char,
        mic: *const c_char,
        tone: bool,
        bus: *mut c_void,
    ) -> *mut c_void;
    fn sf_record(
        session: *mut c_void,
        path: *const c_char,
        owner: *mut c_void,
        master: *mut c_void,
        adaptive: bool,
    );
    fn sf_read(session: *mut c_void, bytes: *mut u8, after: i64) -> Status;
    fn sf_reset_soundcheck(session: *mut c_void);
    fn sf_cut_card(session: *mut c_void, bgra: *const u8, len: usize) -> bool;
    fn sf_switch_camera(session: *mut c_void, camera: *const c_char) -> i64;
    fn sf_switch_snapshot(
        session: *mut c_void,
        known_seq: u64,
        active_camera: *mut *mut c_char,
    ) -> NativeSwitchSnapshot;
    fn sf_stop(session: *mut c_void);
    fn sf_release(session: *mut c_void);
}

pub struct Playback {
    pub rgba: Vec<u8>,
    pub peak: Option<i64>,
}

/// Read back the start of a private rehearsal copy on a worker thread.
pub fn readback(path: &Path, audio: bool) -> Result<Playback, &'static str> {
    let path =
        CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| "Invalid stream path.")?;
    let mut rgba = vec![0; PREVIEW_BYTES];
    // SAFETY: the synchronous native reader holds neither pointer after
    // return and writes a single 640 x 360 BGRA thumbnail into this buffer.
    let peak = unsafe { sf_readback(path.as_ptr(), audio, rgba.as_mut_ptr()) };
    if peak < 0 {
        return Err("Could not check the stream copy. Try playing it.");
    }
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Ok(Playback {
        rgba,
        peak: audio.then_some(peak),
    })
}

/// Export complete fragments without re-encoding. Call on a worker thread.
pub fn recover(source: &Path, destination: &Path) -> Result<u64, &'static str> {
    fn movie_path(path: &Path) -> Result<CString, &'static str> {
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"))
        {
            return Err("Choose a local MP4 file.");
        }
        CString::new(path.to_str().ok_or("Choose a UTF-8 file name.")?)
            .map_err(|_| "Invalid file name.")
    }
    let input = movie_path(source)?;
    let output = movie_path(destination)?;
    if !matches!(destination.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        return Err("Choose a new name. Existing files are kept.");
    }
    let mut header = [0u8; 8];
    if !source.is_file()
        || File::open(source)
            .and_then(|mut f| f.read_exact(&mut header))
            .is_err()
        || &header[4..] != b"ftyp"
    {
        return Err("Choose a Studio MP4 with a readable header.");
    }
    // SAFETY: both paths remain valid until the synchronous export returns.
    match unsafe { sf_recover(input.as_ptr(), output.as_ptr()) } {
        ms if ms > 0 => Ok(ms as u64),
        -2 => Err("Could not save the copy. Check free space and choose a new name."),
        _ => Err("No complete Studio video fragments found. Keep the original."),
    }
}

#[derive(Clone)]
pub struct Device {
    pub name: String,
    id: CString,
    pub audio: bool,
}

impl Device {
    pub fn id(&self) -> &str {
        self.id.to_str().unwrap_or("")
    }
}

pub fn devices() -> Vec<Device> {
    // SAFETY: the native side returns a malloc-owned NUL-terminated JSON
    // string. Parse into owned values before freeing the original allocation.
    let list = unsafe {
        let text = sf_devices();
        if text.is_null() {
            return Vec::new();
        }
        let devices =
            serde_json::from_slice::<Vec<serde_json::Value>>(CStr::from_ptr(text).to_bytes());
        sf_free(text);
        devices.unwrap_or_default()
    };
    list.into_iter()
        .filter_map(|v| {
            Some(Device {
                name: v["name"].as_str()?.to_owned(),
                id: CString::new(v["id"].as_str()?).ok()?,
                audio: v["audio"].as_bool()?,
            })
        })
        .collect()
}

static NEXT_SESSION_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct Session {
    id: u64,
    native: NonNull<c_void>,
    take: Option<Take>,
    stream: Option<Progress>,
    master: Option<Master>,
    rate: Option<std::sync::Arc<std::sync::atomic::AtomicU32>>,
    stopping: bool,
    pub(crate) pattern: bool,
    pub(crate) mix: studio_audio::programme::Control,
    active_camera: Option<String>,
    switch_target: Option<String>,
    switch_seq: u64,
}

impl Session {
    pub fn open(input: Input) -> Result<Self, &'static str> {
        let (camera, audio, tone, active_camera) = match input {
            Input::Pattern { tone } => (ptr::null(), ptr::null(), tone, None),
            Input::Camera { camera, microphone } => {
                if camera.audio || microphone.is_some_and(|m| !m.audio) {
                    return Err("Choose the matching input type.");
                }
                (
                    camera.id.as_ptr(),
                    microphone.map_or(ptr::null(), |m| m.id.as_ptr()),
                    false,
                    Some(camera.id().to_owned()),
                )
            }
        };
        let (mix, processor) = studio_audio::programme::programme();
        let bus = crate::master::Bus::into_owner(processor);
        // SAFETY: sf_open copies both strings and consumes the bus even on
        // failure. Its retained session serialises all mixer callbacks.
        let native = NonNull::new(unsafe { sf_open(camera, audio, tone, bus) })
            .ok_or("Cannot start preview.")?;
        Ok(Self {
            id: NEXT_SESSION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            native,
            take: None,
            stream: None,
            master: None,
            rate: None,
            stopping: false,
            pattern: camera.is_null(),
            mix,
            active_camera,
            switch_target: None,
            switch_seq: 0,
        })
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn select_card(&self, card: Option<&crate::SceneCard>) -> Result<(), &'static str> {
        let (data, len) = card.map_or((ptr::null(), 0), |c| (c.0.as_ptr(), c.0.len()));
        // SAFETY: this live session owns its handle. Native copies the exact
        // 720p BGRA frame before returning. No Rust reference escapes.
        unsafe { sf_cut_card(self.native.as_ptr(), data, len) }
            .then_some(())
            .ok_or("Could not change the picture. Check the take and try again.")
    }

    /// Queue a programme title on the current movie. Empty lines clear it.
    pub fn set_lower_third(&self, title: &str, detail: &str) -> Result<(), &'static str> {
        // SAFETY: self owns a live camera session and the native call copies both strings.
        unsafe { crate::lower_third::set_on_session(self.native, title, detail) }
    }

    /// Queue a non-empty programme title and monitor its local compositing status.
    /// A fade, when requested, lasts 200 ms of picture time. Clearing is immediate.
    pub fn show_lower_third(
        &self,
        title: &str,
        detail: &str,
        fade_in: bool,
    ) -> Result<crate::lower_third::TitleTally, &'static str> {
        let title = crate::lower_third::LowerThird::new(title, Some(detail))?;
        // SAFETY: this live camera copies both strings before the call returns.
        unsafe { crate::lower_third::show_on_session(self.native, &title, fade_in) }
    }

    fn sync_switch_state(&mut self) -> NativeSwitchSnapshot {
        let mut active_ptr: *mut c_char = ptr::null_mut();
        // SAFETY: self owns the live native camera handle. Native reads both the
        // switch snapshot and matching active camera ID under one lock, returning
        // a malloc-owned NUL-terminated UTF-8 string only when seq advances.
        let snap =
            unsafe { sf_switch_snapshot(self.native.as_ptr(), self.switch_seq, &mut active_ptr) };
        if !active_ptr.is_null() {
            // SAFETY: active_ptr was allocated with strdup by native and is freed once here.
            let current = unsafe {
                let value = CStr::from_ptr(active_ptr).to_str().ok().map(str::to_owned);
                sf_free(active_ptr);
                value
            };
            if current.is_some() {
                self.active_camera = current;
            }
        }
        if snap.seq != self.switch_seq {
            self.switch_seq = snap.seq;
            if snap.outcome == 0 {
                self.switch_target = None;
            }
        }
        snap
    }

    pub fn active_camera_id(&mut self) -> Option<&str> {
        self.sync_switch_state();
        self.active_camera.as_deref()
    }

    pub fn camera_switch(&mut self) -> CameraSwitch {
        let snap = self.sync_switch_state();
        classify_switch(snap, self.switch_target.as_deref())
    }

    pub fn switch_camera(&mut self, camera: &Device) -> Result<(), &'static str> {
        if camera.audio {
            return Err("Choose a camera, not an audio input.");
        }
        if self.pattern {
            return Err("Camera switching is unavailable on the test pattern.");
        }
        if self.stopping {
            return Err("Cannot switch camera while stopping.");
        }
        let s = self.status();
        if s.finished() || s.error().is_some() {
            return Err("The camera session is no longer active.");
        }
        if !s.has_audio() {
            return Err("Live camera switching requires an active audio input.");
        }
        if s.preview == 0 {
            return Err("Wait for a picture before switching cameras.");
        }
        let snap = self.sync_switch_state();
        if snap.outcome == 1 {
            return Err("A camera switch is already in progress.");
        }
        if self.active_camera.as_deref() == Some(camera.id()) {
            return Err("That camera is already live.");
        }
        // SAFETY: sf_switch_camera copies the C string during this call and never retains it.
        let code = unsafe { sf_switch_camera(self.native.as_ptr(), camera.id.as_ptr()) };
        map_switch_request_code(code)?;
        self.switch_target = Some(camera.name.clone());
        Ok(())
    }

    pub fn reset_soundcheck(&mut self) {
        if self.take.is_none() && !self.stopping {
            self.mix.reset_meters();
            // SAFETY: the session owns the live camera. Reset runs on its serial queue.
            unsafe { sf_reset_soundcheck(self.native.as_ptr()) }
        }
    }

    pub fn video_target(&self) -> Option<u32> {
        self.rate
            .as_ref()
            .map(|rate| rate.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub fn master_status(&self) -> Option<MasterStatus> {
        self.master.as_ref().map(Master::poll_status)
    }

    pub(crate) fn backup_clock_warning(&self) -> bool {
        self.master
            .as_ref()
            .is_some_and(Master::backup_clock_warning)
    }

    pub fn alerts(&self) -> studio_audio::Alerts {
        self.master
            .as_ref()
            .map(|m| m.progress.alerts())
            .unwrap_or_default()
    }

    pub fn wav_frames(&self) -> u64 {
        self.master.as_ref().map_or(0, |m| m.progress.frames())
    }

    pub fn drive(&self) -> studio_audio::Drive {
        self.master
            .as_ref()
            .map(|m| m.progress.drive())
            .unwrap_or_default()
    }

    pub fn last_sent(&self) -> Option<std::time::Instant> {
        self.stream.as_ref()?.last_sent()
    }

    pub fn stream_status(&self) -> Option<StreamStatus> {
        self.stream.as_ref().map(Progress::read)
    }

    pub(crate) fn publisher_progress(&self) -> Option<&studio_stream::Progress> {
        self.stream.as_ref().filter(|_| self.rate.is_some())
    }

    pub fn stop_sending(&self) {
        if let Some(p) = self.publisher_progress() {
            p.stop_sending();
        }
    }

    fn snapshot(&self, mut status: Status) -> Status {
        if status.finished()
            && (self.stream_status().is_some_and(|s| !s.finished())
                || self.secondary_status().is_some_and(|s| !s.finished())
                || self
                    .publisher_progress()
                    .is_some_and(Progress::report_pending)
                || self.take.as_ref().is_some_and(Take::saving_cues)
                || self.mix_status().saving
                || self.progress().is_some_and(|p| !p.finished())
                || self.master_status() == Some(MasterStatus::Writing))
        {
            status.done = 0;
        }
        status
    }

    pub fn status(&self) -> Status {
        // SAFETY: a null destination requests only a by-value snapshot.
        self.snapshot(unsafe { sf_read(self.native.as_ptr(), ptr::null_mut(), 0) })
    }

    pub fn preview(&self, bytes: &mut [u8], after: i64) -> Status {
        assert_eq!(bytes.len(), PREVIEW_BYTES);
        // SAFETY: the native call copies at most the checked number of
        // bytes synchronously and never retains this pointer.
        self.snapshot(unsafe { sf_read(self.native.as_ptr(), bytes.as_mut_ptr(), after) })
    }

    pub fn cue_error(&self) -> bool {
        self.take.as_ref().is_some_and(Take::cue_error)
    }

    pub fn folder(&self) -> Option<&Path> {
        self.take.as_ref().map(|t| t.dir.as_path())
    }
    pub fn stopping(&self) -> bool {
        self.stopping
    }

    pub(crate) fn progress(&self) -> Option<&studio_audio::WavProgress> {
        self.master.as_ref().map(|m| &m.progress)
    }

    pub fn record_take(
        &mut self,
        parent: &Path,
        stream: Option<Stream>,
        backup: Option<&studio_audio::BackupFolder>,
    ) -> Result<(), &'static str> {
        let s = self.status();
        if self.take.is_some()
            || self.stopping
            || s.finished()
            || s.error().is_some()
            || s.preview == 0
        {
            return Err("Wait for a picture before recording.");
        }
        if s.camera_switching() || self.sync_switch_state().outcome == 1 {
            return Err("Wait for the camera switch to finish before recording.");
        }
        if s.has_audio() {
            self.mix.ready()?;
        }
        studio_audio::check_movie_space(parent, s.audio_format())?;
        let take = Take::prepare(parent, self.pattern, s.has_audio(), backup)?;
        let path = CString::new(
            take.dir
                .join("Video.mp4")
                .to_str()
                .ok_or("Choose a folder with a UTF-8 path.")?,
        )
        .map_err(|_| "Invalid folder name.")?;
        let master = if s.has_audio() {
            let (writer, input) = Master::start(
                &take.dir,
                self.pattern,
                take.backup.as_deref(),
                &mut self.mix,
            )?;
            self.master = Some(writer);
            input
        } else {
            ptr::null_mut()
        };
        let adaptive = stream
            .as_ref()
            .is_some_and(|s| !matches!(s, Stream::Rehearsal));
        let owner = if let Some(stream) = stream {
            let dest = stream.destination(&take.dir);
            let (progress, rate, owner) = relay::start(dest, &take.dir, s.has_audio());
            self.rate = adaptive.then_some(rate);
            self.stream = Some(progress);
            owner
        } else {
            ptr::null_mut()
        };
        self.take = Some(take);
        // SAFETY: native code takes its own URL and sole ownership of the
        // optional senders. Native cleanup releases both even on cancellation.
        unsafe { sf_record(self.native.as_ptr(), path.as_ptr(), owner, master, adaptive) };
        Ok(())
    }

    pub fn mark(&mut self, title: &str) -> Result<u64, &'static str> {
        let s = self.status();
        if !s.active()
            || (s.frames == 0 && s.milliseconds == 0)
            || self.stopping
            || title.trim().is_empty()
            || title.len() > 512
        {
            return Err("Wait for recording to start, then name the cue.");
        }
        self.take.as_mut().ok_or("No take selected.")?.mark(
            title,
            s.milliseconds,
            s.frames,
            s.video_pending,
            s.has_audio().then_some((s.master_frame as u64, 48000)),
        )?;
        Ok(s.milliseconds as u64)
    }

    pub fn stop(&mut self) {
        if !self.stopping {
            if let Some(p) = self.publisher_progress() {
                p.end_take();
            }
            self.stopping = true;
            // SAFETY: self still owns the handle through finalisation.
            unsafe { sf_stop(self.native.as_ptr()) };
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: exactly balances sf_open. Pending native callbacks hold
        // their own references, including the independent stream sender.
        self.stop_sending();
        unsafe { sf_release(self.native.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_publisher_is_visible_but_the_take_waits_for_the_final_report() {
        let mut session = Session::open(Input::Pattern { tone: true }).unwrap();
        let progress = Progress::default();
        let pending = progress.begin_report();
        progress.fail("Stream refused.");
        session.stream = Some(progress);
        session.rate = Some(Default::default());
        let done = Status {
            done: 1,
            ..Default::default()
        };
        assert_eq!(
            session.stream_status(),
            Some(StreamStatus::Failed("Stream refused."))
        );
        assert!(!session.snapshot(done).finished());
        drop(pending);
        assert!(session.snapshot(done).finished());
        assert!(session.stream_delivery().report_failed);
        assert_eq!(
            session.stream_status(),
            Some(StreamStatus::Failed("Stream refused."))
        );
    }

    #[test]
    fn stop_invalidates_queued_camera_setup_and_waits_for_cleanup() {
        unsafe extern "C" {
            fn sf_setup_cancel_selftest() -> bool;
        }
        // SAFETY: self-contained native fixture. No arguments, devices or retained pointers.
        assert!(unsafe { sf_setup_cancel_selftest() });
    }

    #[test]
    fn native_switch_keeps_old_camera_live_and_cuts_on_first_suitable_frame() {
        unsafe extern "C" {
            fn sf_switch_first_frame_cut_selftest() -> bool;
        }
        // SAFETY: self-contained native no-device fixture. No arguments, devices or retained pointers.
        assert!(unsafe { sf_switch_first_frame_cut_selftest() });
    }

    #[test]
    fn native_switch_ignores_stale_callbacks_and_stays_live_on_unsuitable_or_timeout() {
        unsafe extern "C" {
            fn sf_switch_stale_callbacks_and_unsuitable_frames_selftest() -> bool;
        }
        // SAFETY: self-contained native no-device fixture. No arguments, devices or retained pointers.
        assert!(unsafe { sf_switch_stale_callbacks_and_unsuitable_frames_selftest() });
    }

    #[test]
    fn native_switch_falls_back_to_single_session_and_handles_rollback() {
        unsafe extern "C" {
            fn sf_switch_legacy_fallback_and_rollback_selftest() -> bool;
        }
        // SAFETY: self-contained native no-device fixture. No arguments, devices or retained pointers.
        assert!(unsafe { sf_switch_legacy_fallback_and_rollback_selftest() });
    }

    #[test]
    fn native_switch_handles_camera_loss_during_warmup_and_target_disconnect() {
        unsafe extern "C" {
            fn sf_switch_camera_loss_during_warmup_selftest() -> bool;
        }
        // SAFETY: self-contained native no-device fixture. No arguments, devices or retained pointers.
        assert!(unsafe { sf_switch_camera_loss_during_warmup_selftest() });
    }

    #[test]
    fn native_switch_closing_cancels_warmup_and_stops_dual_sessions() {
        unsafe extern "C" {
            fn sf_switch_closing_mid_flight_selftest() -> bool;
        }
        // SAFETY: self-contained native no-device fixture. No arguments, devices or retained pointers.
        assert!(unsafe { sf_switch_closing_mid_flight_selftest() });
    }

    #[test]
    fn native_lifecycle_serializes_connect_stop_and_close_off_output_queue() {
        unsafe extern "C" {
            fn sf_connect_stop_close_serialization_selftest() -> bool;
        }
        // SAFETY: self-contained native no-device fixture. No arguments, devices or retained pointers.
        assert!(unsafe { sf_connect_stop_close_serialization_selftest() });
    }

    #[test]
    fn native_switch_recording_verifies_origin_and_rebases_skewed_target() {
        unsafe extern "C" {
            fn sf_switch_recording_timing_and_skew_selftest() -> bool;
        }
        // SAFETY: self-contained native no-device fixture. No arguments, devices or retained pointers.
        assert!(unsafe { sf_switch_recording_timing_and_skew_selftest() });
    }

    #[test]
    fn native_switch_preserves_stalled_live_handles_starvation_refusal_and_adoption() {
        unsafe extern "C" {
            fn sf_switch_stall_starvation_refusal_and_adoption_selftest() -> bool;
        }
        // SAFETY: self-contained native no-device fixture. No arguments, devices or retained pointers.
        assert!(unsafe { sf_switch_stall_starvation_refusal_and_adoption_selftest() });
    }

    #[test]
    fn native_snapshot_layout_and_error_states() {
        assert_eq!(std::mem::size_of::<Status>(), 264);
        assert_eq!(std::mem::size_of::<NativeSwitchSnapshot>(), 24);
        let mut s = Status {
            recording: 1,
            ..Default::default()
        };
        assert!(s.active());
        assert!(!s.camera_absent());
        assert!(!s.camera_switching());
        assert_eq!(s.camera_notice(), None);
        s.camera_absent = 1;
        s.camera_losses = 1;
        s.holding_frames = 30;
        assert!(s.active());
        assert!(s.camera_absent());
        assert!(!s.camera_switching());
        assert!(s.error().is_none());
        assert_eq!(
            s.camera_notice(),
            Some("Camera signal lost. Holding picture active while sound continues.")
        );
        s.camera_absent = 2;
        assert!(!s.camera_absent());
        assert!(s.camera_switching());
        assert_eq!(
            s.camera_notice(),
            Some("Switching camera. Holding picture active while sound continues.")
        );
        s.camera_absent = 0;
        assert_eq!(s.camera_notice(), None);
        s.done = 1;
        assert!(s.error().is_none());
        assert_eq!(
            s.camera_notice(),
            Some(
                "Camera dropped out during the take. Holding picture covered the gap while sound continued."
            )
        );
        s.camera_absent = 1;
        assert_eq!(
            s.camera_notice(),
            Some(
                "Camera dropped out during the take. Holding picture covered the gap while sound continued."
            )
        );
        s.camera_losses = 0;
        s.camera_absent = 2;
        assert_eq!(s.camera_notice(), None);
        s.done = 0;
        for problem in 1..=10 {
            s.problem = problem;
            assert!(s.error().is_some() && !s.active());
            assert_eq!(s.camera_notice(), None);
        }
    }

    #[test]
    fn switch_classification_and_request_codes() {
        assert_eq!(
            classify_switch(NativeSwitchSnapshot::default(), Some("Phone")),
            CameraSwitch::Idle
        );
        let switching = classify_switch(
            NativeSwitchSnapshot {
                outcome: 1,
                problem: 0,
                seq: 1,
            },
            Some("Phone"),
        );
        assert!(switching.is_switching());
        assert_eq!(
            switching,
            CameraSwitch::Switching {
                target: Some("Phone".into()),
            }
        );
        assert_eq!(
            classify_switch(
                NativeSwitchSnapshot {
                    outcome: 2,
                    problem: 0,
                    seq: 2,
                },
                Some("Phone"),
            ),
            CameraSwitch::Switched {
                camera: Some("Phone".into()),
            }
        );
        assert_eq!(
            classify_switch(
                NativeSwitchSnapshot {
                    outcome: 3,
                    problem: 3,
                    seq: 3,
                },
                Some("Phone"),
            ),
            CameraSwitch::RolledBack {
                target: Some("Phone".into()),
                reason: "cannot supply 720p video",
            }
        );
        assert_eq!(
            classify_switch(
                NativeSwitchSnapshot {
                    outcome: 4,
                    problem: 2,
                    seq: 4,
                },
                Some("Phone"),
            ),
            CameraSwitch::Stayed {
                target: Some("Phone".into()),
                reason: "camera unavailable",
            }
        );
        assert_eq!(
            classify_switch(
                NativeSwitchSnapshot {
                    outcome: 5,
                    problem: 10,
                    seq: 5,
                },
                Some("Phone"),
            ),
            CameraSwitch::RollbackFailed {
                target: Some("Phone".into()),
                reason: "unexpected camera timing",
            }
        );
        assert!(map_switch_request_code(0).is_ok());
        for code in [1, 2, 3, -1] {
            assert!(map_switch_request_code(code).is_err());
        }
    }

    #[test]
    fn switch_camera_rejects_audio_pattern_and_stopping_sessions() {
        let mut session = Session::open(Input::Pattern { tone: true }).unwrap();
        let mic = Device {
            name: "USB Mixer".into(),
            id: CString::new("mic-1").unwrap(),
            audio: true,
        };
        let cam = Device {
            name: "Phone Camera".into(),
            id: CString::new("cam-2").unwrap(),
            audio: false,
        };
        assert_eq!(cam.id(), "cam-2");
        assert!(session.switch_camera(&mic).is_err());
        assert!(session.switch_camera(&cam).is_err());
        assert_eq!(session.camera_switch(), CameraSwitch::Idle);
        assert_eq!(session.active_camera_id(), None);
        session.stop();
        assert!(session.switch_camera(&cam).is_err());
    }

    #[test]
    fn recovery_rejects_invalid_headers_and_existing_files() {
        let dir = Take::new(&std::env::temp_dir(), true).unwrap().dir;
        let source = dir.join("Video.mp4");
        let out = dir.join("Copy.mp4");
        fs::write(&source, b"not an mp4").unwrap();
        assert!(recover(&source, &out).is_err());
        assert!(!out.exists());
        fs::write(&source, b"1234ftyp").unwrap();
        assert!(recover(&source, &source).is_err());
        fs::write(&out, b"saved").unwrap();
        assert!(recover(&source, &out).is_err());
        assert_eq!(fs::read(out).unwrap(), b"saved");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelling_preview_opens_no_take() {
        let mut session = Session::open(Input::Pattern { tone: true }).unwrap();
        session.stop();
        assert!(session.record(&std::env::temp_dir()).is_err());
        assert!(session.folder().is_none());
        assert!(session.mark("Late").is_err());
    }
}
