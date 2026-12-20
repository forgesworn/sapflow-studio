//! Write PCM directly to ordinary WAV files. Only the two size fields change
//! at checkpoints. The signature keeps recovery specific to our own layout.
use chrono::Local;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const HEADER: usize = 60;
pub(crate) const PART_SECONDS: u64 = 1800;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Format {
    pub rate: u32,
    pub channels: u16,
}

impl Format {
    pub(crate) fn valid(self) -> bool {
        (8000..=192000).contains(&self.rate) && matches!(self.channels, 1 | 2)
    }
    fn stride(self) -> u16 {
        self.channels * 3
    }
    fn header(self, size: u32) -> [u8; HEADER] {
        let mut h =
            *b"RIFF____WAVEfmt \x10\0\0\0\x01\0____________\x18\0JUNK\x08\0\0\0SFPCM001data____";
        h[4..8].copy_from_slice(&(52 + size + size % 2).to_le_bytes());
        h[22..24].copy_from_slice(&self.channels.to_le_bytes());
        h[24..28].copy_from_slice(&self.rate.to_le_bytes());
        h[28..32].copy_from_slice(&(self.rate * u32::from(self.stride())).to_le_bytes());
        h[32..34].copy_from_slice(&self.stride().to_le_bytes());
        h[56..60].copy_from_slice(&size.to_le_bytes());
        h
    }
}

pub(crate) fn new_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn take_directory(parent: &Path, tone: bool) -> io::Result<PathBuf> {
    let label = if tone { "Test tone" } else { "Take" };
    let name = format!("{label} {}", Local::now().format("%Y-%m-%d %H-%M-%S"));
    unique_dir(parent, name)
}

pub(crate) fn private_directory() -> fs::DirBuilder {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut private = builder;
        private.mode(0o700);
        private
    };
    builder
}

pub(crate) fn unique_dir(parent: &Path, name: String) -> io::Result<PathBuf> {
    let builder = private_directory();
    for n in 1..=99 {
        let dir = parent.join(if n == 1 {
            name.clone()
        } else {
            format!("{name} ({n})")
        });
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

// Test fixtures own an individual writer. No environment switches or global
// state can affect real captures or concurrent test writers.
#[cfg(test)]
pub(crate) enum DiskFault {
    FullAfter(usize),
    Stall(std::sync::mpsc::Receiver<()>),
}

struct Part {
    #[cfg(test)]
    fault: Option<DiskFault>,
    file: File,
    frames: u64,
    saved: u64,
}

impl Part {
    fn create(dir: &Path, index: u64, format: Format) -> io::Result<Self> {
        let mut file = new_file(&dir.join(format!("Audio-{index:03}.wav")))?;
        file.write_all(&format.header(0))?;
        file.sync_all()?;
        Ok(Self {
            #[cfg(test)]
            fault: None,
            file,
            frames: 0,
            saved: 0,
        })
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        #[cfg(test)]
        match self.fault.take() {
            Some(DiskFault::FullAfter(left)) if left < bytes.len() => {
                self.file.write_all(&bytes[..left])?;
                #[cfg(unix)]
                return Err(io::Error::from_raw_os_error(libc::ENOSPC));
                #[cfg(not(unix))]
                return Err(io::ErrorKind::StorageFull.into());
            }
            Some(DiskFault::FullAfter(left)) => {
                self.fault = Some(DiskFault::FullAfter(left - bytes.len()));
            }
            Some(DiskFault::Stall(gate)) => gate
                .recv_timeout(std::time::Duration::from_secs(10))
                .map_err(|_| io::ErrorKind::TimedOut)?,
            None => (),
        }
        self.file.write_all(bytes)
    }

    fn checkpoint(&mut self, format: Format) -> io::Result<()> {
        if self.frames == self.saved {
            return Ok(());
        }
        let size = (self.frames * u64::from(format.stride())) as u32;
        if size % 2 == 1 {
            self.write_bytes(&[0])?;
        }
        // Do not advertise a longer prefix before its samples are on disk.
        self.file.sync_data()?;
        let header = format.header(size);
        for offset in [56, 4] {
            self.file.seek(SeekFrom::Start(offset as u64))?;
            self.write_bytes(&header[offset..offset + 4])?;
        }
        // The next sample overwrites any previous mono padding byte.
        self.file
            .seek(SeekFrom::Start(HEADER as u64 + u64::from(size)))?;
        self.file.sync_all()?;
        self.saved = self.frames;
        Ok(())
    }
}

/// Rolling, checkpointed 24-bit PCM in an existing directory. The caller
/// supplies complete interleaved frames at the declared input rate.
pub struct WavWriter {
    pub(crate) dir: PathBuf,
    pub(crate) total: u64,
    pub(crate) index: u64,
    format: Format,
    part_frames: u64,
    part: Part,
    pcm: Vec<u8>,
    watch: crate::alerts::Watch,
    // A short write can leave the cursor inside a frame or either size
    // field. Never append or checkpoint this part again after an I/O error.
    failed: Option<io::ErrorKind>,
}

/// Pack interleaved samples identically for the master and movie tracks.
pub fn pcm24(samples: &[f32], bytes: &mut Vec<u8>) {
    bytes.clear();
    bytes.reserve(samples.len() * 3);
    for &v in samples {
        let q = (v * 8388608.).round().clamp(-8388608., 8388607.) as i32;
        bytes.extend_from_slice(&q.to_le_bytes()[..3]);
    }
}

impl WavWriter {
    pub fn new(dir: &Path, format: Format) -> io::Result<Self> {
        if !format.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            dir: dir.to_owned(),
            part: Part::create(dir, 1, format)?,
            format,
            index: 1,
            total: 0,
            pcm: Vec::new(),
            watch: Default::default(),
            failed: None,
            part_frames: u64::from(format.rate) * PART_SECONDS,
        })
    }

    #[cfg(test)]
    pub(crate) fn inject(&mut self, fault: DiskFault) {
        self.part.fault = Some(fault);
    }

    pub fn checkpoint(&mut self) -> io::Result<()> {
        if let Some(kind) = self.failed {
            return Err(kind.into());
        }
        self.part
            .checkpoint(self.format)
            .inspect_err(|e| self.failed = Some(e.kind()))
    }

    pub fn alerts(&self) -> crate::Alerts {
        self.watch.alerts
    }

    /// Finish the WAV first. An optional review file must never turn a
    /// successful audio recording into a failed one.
    pub fn finish(&mut self) -> io::Result<()> {
        self.checkpoint()?;
        if self.watch.alerts.count > 0 && self.watch.alerts.report == crate::Report::None {
            let part_ms = self.part_frames * 1000 / u64::from(self.format.rate);
            self.watch.alerts.report = new_file(&self.dir.join("Audio checks.txt"))
                .and_then(|file| self.watch.save(file, part_ms.max(1)))
                .unwrap_or(crate::Report::Failed);
        }
        Ok(())
    }

    pub fn write(&mut self, samples: &[f32]) -> io::Result<()> {
        self.append(samples, true)
    }

    /// Only a bounded, already captured preview may defer the periodic
    /// checkpoints. Live masters, backups and dry channels always keep them.
    pub(crate) fn write_preview(&mut self, samples: &[f32]) -> io::Result<()> {
        self.append(samples, false)
    }

    fn append(&mut self, samples: &[f32], live: bool) -> io::Result<()> {
        if let Some(kind) = self.failed {
            return Err(kind.into());
        }
        if !samples
            .len()
            .is_multiple_of(usize::from(self.format.channels))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.write_frames(samples, live)
            .inspect_err(|e| self.failed = Some(e.kind()))
    }

    fn write_frames(&mut self, mut samples: &[f32], live: bool) -> io::Result<()> {
        let channels = usize::from(self.format.channels);
        while !samples.is_empty() {
            if self.part.frames == self.part_frames {
                self.part.checkpoint(self.format)?;
                self.part = Part::create(&self.dir, self.index + 1, self.format)?;
                self.index += 1;
            }
            let count = samples
                .len()
                .min((self.part_frames - self.part.frames) as usize * channels);
            pcm24(&samples[..count], &mut self.pcm);
            self.part.write_bytes(&self.pcm)?;
            self.watch.observe(self.format, &samples[..count]);
            let frames = (count / channels) as u64;
            self.part.frames += frames;
            self.total += frames;
            if live && self.part.frames - self.part.saved >= u64::from(self.format.rate) {
                self.part.checkpoint(self.format)?;
            }
            samples = &samples[count..];
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TakeMeta {
    pub input_channels: u16,
    pub route: Option<crate::ChannelRoute>,
    pub preroll: crate::PreRoll,
    pub preroll_frames: u64,
}

pub(crate) struct Take {
    pub wav: WavWriter,
    log: Option<File>,
    pub(crate) log_error: bool,
}

impl Take {
    #[cfg(test)]
    pub fn create(parent: &Path, format: Format, tone: bool) -> io::Result<Self> {
        Self::create_with_meta(parent, format, tone, TakeMeta::default())
    }

    pub(crate) fn create_with_meta(
        parent: &Path,
        format: Format,
        tone: bool,
        meta: TakeMeta,
    ) -> io::Result<Self> {
        if !format.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let dir = take_directory(parent, tone)?;
        Self::with_log_meta(&dir, format, tone, meta)
    }

    pub(crate) fn with_log_meta(
        dir: &Path,
        format: Format,
        tone: bool,
        meta: TakeMeta,
    ) -> io::Result<Self> {
        let log = new_file(&dir.join("Cues.jsonl"))?;

        let mut take = Self {
            wav: WavWriter::new(dir, format)?,
            log: Some(log),
            log_error: false,
        };
        let mut start = json!({
            "event": "start",
            "rate": format.rate,
            "channels": format.channels,
            "bits": 24,
            "test_tone": tone,
            "part_frames": take.wav.part_frames,
        });
        if let Some(route) = meta.route
            && meta.input_channels > 0
        {
            start["input_channels"] = meta.input_channels.into();
            start["route"] = route.channels_vec().into();
        }
        if meta.preroll.enabled() {
            start["preroll_seconds"] = meta.preroll.seconds().into();
            start["preroll_frames"] = meta.preroll_frames.into();
            start["preroll_ms"] = (meta.preroll_frames * 1000 / u64::from(format.rate)).into();
        }
        take.event(start)?;
        Ok(take)
    }

    pub fn camera(dir: &Path, format: Format) -> io::Result<Self> {
        Ok(Self {
            wav: WavWriter::new(dir, format)?,
            log: None,
            log_error: false,
        })
    }

    fn event(&mut self, mut value: Value) -> io::Result<()> {
        let Some(log) = &mut self.log else {
            return Ok(());
        };
        value["frame"] = self.wav.total.into();
        value["audio_ms"] = (self.wav.total * 1000 / u64::from(self.wav.format.rate)).into();
        value["part"] = self.wav.index.into();
        value["part_frame"] = self.wav.part.frames.into();
        let mut line = serde_json::to_vec(&value)?;
        line.push(b'\n');
        log.write_all(&line)?;
        log.sync_all()
    }

    pub fn cue(&mut self, title: &str, scene: &str, obs_ms: Option<u64>) -> io::Result<()> {
        self.wav.checkpoint()?;
        if self
            .event(json!({"event":"cue", "title":title, "scene":scene, "obs_ms":obs_ms}))
            .is_err()
        {
            self.log_error = true;
            self.log = None;
        }
        Ok(())
    }

    pub fn finish(&mut self, interrupted: bool) -> io::Result<()> {
        self.wav.checkpoint()?;
        let log = self.event(json!({"event":if interrupted {"interrupted"} else {"stop"}}));
        self.log_error |= log.is_err();
        self.wav.finish()
    }
}

/// Copy whole samples in an interrupted Studio file into a new playable WAV.
/// Never edit an original. A recovered prefix does not prove a complete take.
pub fn recover(source: &Path, destination: &Path) -> io::Result<u64> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    if !source.is_file() {
        return Err(invalid());
    }
    let mut input = File::open(source)?;
    let mut h = [0u8; HEADER];
    input.read_exact(&mut h)?;
    let format = Format {
        channels: u16::from_le_bytes([h[22], h[23]]),
        rate: u32::from_le_bytes(h[24..28].try_into().unwrap()),
    };
    h[4..8].fill(0);
    h[56..60].fill(0);
    let mut template = if format.valid() {
        format.header(0)
    } else {
        return Err(invalid());
    };
    template[4..8].fill(0);
    if h != template {
        return Err(invalid());
    }
    let stride = u64::from(format.stride());
    let bytes = input
        .metadata()?
        .len()
        .checked_sub(HEADER as u64)
        .ok_or_else(invalid)?;
    let frames = bytes / stride;
    if frames == 0 || frames > u64::from(format.rate) * PART_SECONDS {
        return Err(invalid());
    }
    let size = frames * stride;
    let mut output = new_file(destination)?;
    let copy = || -> io::Result<()> {
        output.write_all(&format.header(size as u32))?;
        if io::copy(&mut input.take(size), &mut output)? != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if size % 2 == 1 {
            output.write_all(&[0])?;
        }
        output.sync_all()
    };
    if let Err(e) = copy() {
        drop(output);
        let _ = fs::remove_file(destination);
        return Err(e);
    }
    Ok(frames * 1000 / u64::from(format.rate))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod meta_tests {
    use super::*;
    use crate::{ChannelRoute, PreRoll};

    #[test]
    fn private_preview_defers_checkpoint_until_finish_but_live_wav_does_not() {
        let format = Format {
            rate: 8000,
            channels: 2,
        };
        let audio = vec![0.25; 16000];
        for preview in [true, false] {
            let dir = unique_dir(
                &std::env::temp_dir(),
                format!("studio-preview-sync-{}-{preview}", std::process::id()),
            )
            .unwrap();
            let mut writer = WavWriter::new(&dir, format).unwrap();
            for second in 1..=3 {
                if preview {
                    writer.write_preview(&audio).unwrap();
                } else {
                    writer.write(&audio).unwrap();
                }
                assert_eq!(writer.part.saved, if preview { 0 } else { second * 8000 });
            }
            writer.finish().unwrap();
            assert_eq!(writer.part.saved, 24000);
            drop(writer);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn start_event_records_routing_and_preroll_metadata_without_changing_event_shape() {
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let meta = TakeMeta {
            input_channels: 16,
            route: Some(ChannelRoute::pair(9, 10).unwrap()),
            preroll: PreRoll::Seconds30,
            preroll_frames: 720_000,
        };
        let mut take = Take::create_with_meta(&std::env::temp_dir(), format, true, meta).unwrap();
        let dir = take.wav.dir.clone();
        take.wav.write(&[0.25, -0.25, 0.5, -0.5]).unwrap();
        take.cue("Intro", "Stage", Some(150)).unwrap();
        take.finish(false).unwrap();

        let entries: Vec<Value> = fs::read_to_string(dir.join("Cues.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        fs::remove_dir_all(dir).unwrap();

        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["event"], "start");
        assert_eq!(entries[0]["input_channels"], 16);
        assert_eq!(entries[0]["route"], json!([9, 10]));
        assert_eq!(entries[0]["preroll_seconds"], 30);
        assert_eq!(entries[0]["preroll_frames"], 720_000);
        assert_eq!(entries[0]["preroll_ms"], 15_000);
        assert_eq!(entries[1]["event"], "cue");
        assert_eq!(entries[2]["event"], "stop");
    }

    #[test]
    fn start_event_omits_preroll_fields_when_preroll_is_off() {
        let format = Format {
            rate: 48000,
            channels: 1,
        };
        let meta = TakeMeta {
            input_channels: 8,
            route: Some(ChannelRoute::mono(4).unwrap()),
            preroll: PreRoll::Off,
            preroll_frames: 0,
        };
        let mut take = Take::create_with_meta(&std::env::temp_dir(), format, true, meta).unwrap();
        let dir = take.wav.dir.clone();
        take.wav.write(&[0.25]).unwrap();
        take.finish(false).unwrap();

        let first: Value = serde_json::from_str(
            fs::read_to_string(dir.join("Cues.jsonl"))
                .unwrap()
                .lines()
                .next()
                .unwrap(),
        )
        .unwrap();
        fs::remove_dir_all(dir).unwrap();

        assert_eq!(first["input_channels"], 8);
        assert_eq!(first["route"], json!([4]));
        assert!(first.get("preroll_seconds").is_none());
        assert!(first.get("preroll_frames").is_none());
        assert!(first.get("preroll_ms").is_none());
    }
}
