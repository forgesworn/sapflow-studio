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
    pub fn movie_error(self) -> Option<&'static str> {
        match self.movie_issue {
            0 => None,
            2 => Some(crate::SLOW_MOVIE),
            3 => Some(crate::LOW_MOVIE),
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

unsafe extern "C" {
    fn sf_readback(path: *const c_char, audio: bool, bgra: *mut u8) -> i64;
    fn sf_recover(source: *const c_char, destination: *const c_char) -> i64;
    fn sf_devices() -> *mut c_char;
    fn sf_free(text: *mut c_char);
    fn sf_open(camera: *const c_char, mic: *const c_char, tone: bool) -> *mut c_void;
    fn sf_record(
        session: *mut c_void,
        path: *const c_char,
        owner: *mut c_void,
        master: *mut c_void,
        adaptive: bool,
    );
    fn sf_read(session: *mut c_void, bytes: *mut u8, after: i64) -> Status;
    fn sf_reset_soundcheck(session: *mut c_void);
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

pub struct Session {
    native: NonNull<c_void>,
    take: Option<Take>,
    stream: Option<Progress>,
    master: Option<Master>,
    rate: Option<std::sync::Arc<std::sync::atomic::AtomicU32>>,
    stopping: bool,
    pattern: bool,
}

impl Session {
    pub fn open(input: Input) -> Result<Self, &'static str> {
        let (camera, audio, tone) = match input {
            Input::Pattern { tone } => (ptr::null(), ptr::null(), tone),
            Input::Camera { camera, microphone } => {
                if camera.audio || microphone.is_some_and(|m| !m.audio) {
                    return Err("Choose the matching input type.");
                }
                (
                    camera.id.as_ptr(),
                    microphone.map_or(ptr::null(), |m| m.id.as_ptr()),
                    false,
                )
            }
        };
        // SAFETY: sf_open copies both strings during this call and returns
        // one retained, non-shared handle owned by this Rust session.
        let native =
            NonNull::new(unsafe { sf_open(camera, audio, tone) }).ok_or("Cannot start preview.")?;
        Ok(Self {
            native,
            take: None,
            stream: None,
            master: None,
            rate: None,
            stopping: false,
            pattern: camera.is_null(),
        })
    }

    pub fn reset_soundcheck(&mut self) {
        if self.take.is_none() && !self.stopping {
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
        self.master.as_ref().map(Master::status)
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
                || self.take.as_ref().is_some_and(Take::saving_cues)
                || self.progress().is_some_and(|p| !p.finished()))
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
            let (writer, input) = Master::start(&take.dir, self.pattern, take.backup.as_deref())?;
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
            let (progress, rate, owner) = relay::start(dest, s.has_audio());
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
        self.take
            .as_mut()
            .ok_or("No take selected.")?
            .mark(title, s.milliseconds, s.frames)?;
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
    fn native_snapshot_layout_and_error_states() {
        assert_eq!(std::mem::size_of::<Status>(), 224);
        let mut s = Status {
            recording: 1,
            ..Default::default()
        };
        assert!(s.active());
        for problem in 1..=10 {
            s.problem = problem;
            assert!(s.error().is_some() && !s.active());
        }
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
