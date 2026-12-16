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

pub(crate) fn unique_dir(parent: &Path, name: String) -> io::Result<PathBuf> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut private = builder;
        private.mode(0o700);
        private
    };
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

struct Part {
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
            file,
            frames: 0,
            saved: 0,
        })
    }

    fn checkpoint(&mut self, format: Format) -> io::Result<()> {
        if self.frames == self.saved {
            return Ok(());
        }
        let size = (self.frames * u64::from(format.stride())) as u32;
        if size % 2 == 1 {
            self.file.write_all(&[0])?;
        }
        // Do not advertise a longer prefix before its samples are on disk.
        self.file.sync_data()?;
        let header = format.header(size);
        for offset in [56, 4] {
            self.file.seek(SeekFrom::Start(offset as u64))?;
            self.file.write_all(&header[offset..offset + 4])?;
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
            part_frames: u64::from(format.rate) * PART_SECONDS,
        })
    }

    pub fn checkpoint(&mut self) -> io::Result<()> {
        self.part.checkpoint(self.format)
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

    pub fn write(&mut self, mut samples: &[f32]) -> io::Result<()> {
        let channels = usize::from(self.format.channels);
        if !samples.len().is_multiple_of(channels) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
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
            self.part.file.write_all(&self.pcm)?;
            self.watch.observe(self.format, &samples[..count]);
            let frames = (count / channels) as u64;
            self.part.frames += frames;
            self.total += frames;
            if self.part.frames - self.part.saved >= u64::from(self.format.rate) {
                self.part.checkpoint(self.format)?;
            }
            samples = &samples[count..];
        }
        Ok(())
    }
}

pub(crate) struct Take {
    pub wav: WavWriter,
    log: Option<File>,
    pub(crate) log_error: bool,
}

impl Take {
    pub fn create(parent: &Path, format: Format, tone: bool) -> io::Result<Self> {
        if !format.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let dir = take_directory(parent, tone)?;
        Self::with_log(&dir, format, tone)
    }

    pub(crate) fn with_log(dir: &Path, format: Format, tone: bool) -> io::Result<Self> {
        let log = new_file(&dir.join("Cues.jsonl"))?;

        let mut take = Self {
            wav: WavWriter::new(dir, format)?,
            log: Some(log),
            log_error: false,
        };
        take.event(
            json!({"event":"start", "rate":format.rate, "channels":format.channels,
            "bits":24, "test_tone":tone, "part_frames":take.wav.part_frames}),
        )?;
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
