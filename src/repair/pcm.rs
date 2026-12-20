//! Repair a Studio WAV part from the simultaneous, sample-identical backup.
//! Reviewing two stopped files is distinct from deciding which mix to keep.
//! Never infer permission from silence, a matching file name or a missing tail.
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use studio_audio::Format;

const HEADER: usize = 60;
const BLOCK: usize = 32_768; // frames, at most 192 KiB per input
const MAX_CHANGES: usize = 64;
const MISMATCH: &str = "The files have changed. Compare them again.";
const ALIGNMENT: &str =
    "Cannot confirm matching music around each difference. Check the take, part and channel order.";

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn check_stop(stop: &AtomicBool) -> io::Result<()> {
    if stop.load(Ordering::Relaxed) {
        Err(io::Error::other("Cancelled. The originals are unchanged."))
    } else {
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
struct Part {
    header: [u8; HEADER],
    frames: usize,
    format: Format,
}

impl Part {
    fn open(path: &Path) -> io::Result<(Self, File)> {
        let bad = || {
            invalid("Choose a complete 24-bit Studio WAV part. Recover an interrupted part first.")
        };
        if !path.is_file() {
            return Err(bad());
        }
        let mut file = File::open(path)?;
        let mut header = [0; HEADER];
        file.read_exact(&mut header)?;
        let u16_at = |i| u16::from_le_bytes([header[i], header[i + 1]]);
        let u32_at = |i| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
        let channels = u16_at(22);
        let rate = u32_at(24);
        let bytes = u32_at(56);
        let padded = u64::from(bytes) + u64::from(bytes % 2);
        if &header[..4] != b"RIFF"
            || &header[8..22] != b"WAVEfmt \x10\0\0\0\x01\0"
            || &header[34..56] != b"\x18\0JUNK\x08\0\0\0SFPCM001data"
            || !matches!(channels, 1 | 2)
            || !(8000..=192000).contains(&rate)
            || u16_at(32) != channels * 3
            || u32_at(28) != rate * u32::from(channels) * 3
            || u64::from(u32_at(4)) != 52 + padded
            || bytes == 0
            || !bytes.is_multiple_of(u32::from(channels) * 3)
            || file.metadata()?.len() != HEADER as u64 + padded
        {
            return Err(bad());
        }
        let frames = bytes as usize / (3 * usize::from(channels));
        if frames > rate as usize * 1800 {
            return Err(bad());
        }
        Ok((
            Self {
                header,
                frames,
                format: Format { rate, channels },
            },
            file,
        ))
    }

    fn reopen(&self, path: &Path) -> io::Result<File> {
        let (part, file) = Self::open(path)?;
        if self != &part {
            return Err(invalid(MISMATCH));
        }
        Ok(file)
    }

    fn check_end(&self, file: &mut File) -> io::Result<()> {
        // Studio writes a single zero padding byte for an odd mono part.
        let mut tail = [0; 2];
        let padding = self.frames * usize::from(self.format.channels) % 2;
        file.read_exact(&mut tail[..padding])?;
        if tail[0] != 0 || file.read(&mut tail)? != 0 {
            return Err(invalid(MISMATCH));
        }
        file.rewind()?;
        let mut header = [0; HEADER];
        file.read_exact(&mut header)?;
        if header != self.header {
            return Err(invalid(MISMATCH));
        }
        Ok(())
    }
}

pub(super) struct Change {
    pub start: usize,
    pub end: usize, // exclusive
    pub selected: bool,
}

pub(super) struct Review {
    main: Part,
    backup: Part,
    pub changes: Vec<Change>,
    pub tail_end: usize,
    // At most 10,547 entries for a half-hour part at 192 kHz. Check each
    // block against the review before even staging its bytes at destination.
    seals: Vec<[u8; 32]>,
}

// A matching block of digital silence or a constant DC offset is not an
// alignment check. Require a quarter second and at least 32 changing frames.
#[derive(Default)]
struct Anchor {
    count: usize,
    varied: usize,
    previous: [u8; 6],
}

impl Anchor {
    fn push(&mut self, frame: &[u8]) {
        if self.previous[..frame.len()] != *frame {
            // Reject a matching noise floor below about -60 dBFS.
            if frame
                .chunks_exact(3)
                .any(|s| (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8).abs() > 8_388)
            {
                self.varied += 1;
            }
            self.previous[..frame.len()].copy_from_slice(frame);
        }
        self.count += 1;
    }

    fn ready(&self, rate: u32) -> bool {
        self.count >= rate.div_ceil(4) as usize && self.varied >= 32
    }
}

impl Review {
    pub fn format(&self) -> Format {
        self.main.format
    }

    pub fn frames(&self) -> usize {
        self.main.frames
    }

    pub fn output_frames(&self) -> usize {
        if self
            .changes
            .iter()
            .any(|c| c.selected && c.start == self.frames())
        {
            self.tail_end
        } else {
            self.frames()
        }
    }

    fn visit(
        &self,
        mut main: File,
        mut backup: File,
        stop: &AtomicBool,
        mut block: impl FnMut(usize, &[u8], &mut [u8], [u8; 32]) -> io::Result<()>,
    ) -> io::Result<()> {
        let stride = 3 * usize::from(self.format().channels);
        let mut a = vec![0; BLOCK * stride];
        let mut b = vec![0; BLOCK * stride];
        for offset in (0..self.backup.frames).step_by(BLOCK) {
            check_stop(stop)?;
            let a = &mut a[..self.frames().saturating_sub(offset).min(BLOCK) * stride];
            let b = &mut b[..(self.backup.frames - offset).min(BLOCK) * stride];
            main.read_exact(a)?;
            backup.read_exact(b)?;
            let seal = Sha256::new().chain_update(&*a).chain_update(&*b).finalize();
            block(offset, a, b, seal.into())?;
        }
        self.main.check_end(&mut main)?;
        self.backup.check_end(&mut backup)
    }

    pub fn compare(main: &Path, backup: &Path, stop: &AtomicBool) -> io::Result<Self> {
        let (main, a) = Part::open(main)?;
        let (backup, b) = Part::open(backup)?;
        if main.format != backup.format {
            return Err(invalid(
                "Choose parts with the same sample rate and channel count.",
            ));
        }
        if backup.frames < main.frames {
            return Err(invalid(
                "The backup is shorter. Use the shorter file as the main part.",
            ));
        }
        let rate = main.format.rate;
        let stride = 3 * usize::from(main.format.channels);
        let mut review = Self {
            main,
            tail_end: backup.frames,
            backup,
            changes: vec![],
            seals: vec![],
        };
        let mut changes: Vec<Change> = vec![];
        let mut seals = vec![];
        let mut anchor = Anchor::default();
        review.visit(a, b, stop, |offset, a, b, seal| {
            seals.push(seal);
            for (index, (left, right)) in a
                .chunks_exact(stride)
                .zip(b.chunks_exact(stride))
                .enumerate()
            {
                if left == right {
                    anchor.push(left);
                    continue;
                }
                let frame = offset + index;
                if anchor.ready(rate) {
                    if changes.len() >= MAX_CHANGES {
                        return Err(invalid(
                            "More than 64 differences. Check the take and part numbers.",
                        ));
                    }
                    changes.push(Change {
                        start: frame,
                        end: frame + 1,
                        selected: false,
                    });
                } else if let Some(last) = changes.last_mut()
                    && anchor.count < rate.div_ceil(4) as usize
                {
                    // Coalesce short matches inside a burst of damage.
                    last.end = frame + 1;
                } else {
                    return Err(invalid(ALIGNMENT));
                }
                anchor = Anchor::default();
            }
            Ok(())
        })?;
        if (!changes.is_empty() || review.frames() < review.backup.frames) && !anchor.ready(rate) {
            return Err(invalid(ALIGNMENT));
        }
        if review.frames() < review.backup.frames {
            if changes.len() >= MAX_CHANGES {
                return Err(invalid(
                    "More than 64 differences. Check the take and part numbers.",
                ));
            }
            // Appending a missing suffix has just one matching edge. Never
            // include it as a side effect of accepting an interior repair.
            changes.push(Change {
                start: review.frames(),
                end: review.backup.frames,
                selected: false,
            });
        }
        review.changes = changes;
        review.seals = seals;
        Ok(review)
    }

    pub fn save(
        &self,
        main: &Path,
        backup: &Path,
        parent: &Path,
        stop: &AtomicBool,
    ) -> io::Result<PathBuf> {
        if !self.changes.iter().any(|c| c.selected) {
            return Err(invalid("Select at least one passage."));
        }
        if !(self.frames()..=self.backup.frames).contains(&self.output_frames()) {
            return Err(invalid("Check the last frame of the missing tail."));
        }
        check_stop(stop)?;
        let a = self.main.reopen(main)?;
        let b = self.backup.reopen(backup)?;
        let folder = new_folder(parent)?;
        let audio = folder.join("Repaired.wav");
        let report = folder.join("Repair.json");
        let mut created_audio = false;
        let mut created_report = false;
        let result = (|| {
            let mut output = private_file(&audio)?;
            created_audio = true;
            let sha = self.write(a, b, &mut output, stop)?;
            let mut receipt = private_file(&report)?;
            created_report = true;
            let frames = self.output_frames();
            let choices: Vec<_> = self
                .changes
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "start_frame": c.start, "end_frame_exclusive": c.end,
                        "missing_tail": c.start == self.frames(), "use_backup": c.selected,
                        "applied_end_frame_exclusive": c.selected.then_some(c.end.min(frames))
                    })
                })
                .collect();
            serde_json::to_writer_pretty(
                &mut receipt,
                &serde_json::json!({
                    "format": "studio-wav-repair-v1", "channels": self.format().channels,
                    "sample_rate": self.format().rate, "main_frames": self.frames(),
                    "backup_frames": self.backup.frames, "output_frames": frames,
                    "sha256": sha, "differences": choices
                }),
            )?;
            receipt.sync_all()
        })();
        if let Err(error) = result {
            if created_report {
                let _ = fs::remove_file(report);
            }
            if created_audio {
                let _ = fs::remove_file(audio);
            }
            let _ = fs::remove_dir(folder);
            return Err(error);
        }
        Ok(folder)
    }

    fn write(&self, a: File, b: File, out: &mut File, stop: &AtomicBool) -> io::Result<String> {
        let stride = 3 * usize::from(self.format().channels);
        let frames = self.output_frames();
        let mut header = self.main.header;
        let size = (frames * stride) as u32;
        header[4..8].copy_from_slice(&(52 + size + size % 2).to_le_bytes());
        header[56..60].copy_from_slice(&size.to_le_bytes());
        // An interrupted copy has no playable header until the reviewed PCM
        // and both source lengths have been checked.
        out.write_all(&[0; HEADER])?;
        let mut hash = Sha256::new().chain_update(header);
        self.visit(a, b, stop, |offset, a, b, seal| {
            if self.seals.get(offset / BLOCK) != Some(&seal) {
                return Err(invalid(MISMATCH));
            }
            if offset >= frames {
                return Ok(());
            }
            let n = frames.saturating_sub(offset).min(BLOCK);
            let mut cursor = 0;
            for change in self
                .changes
                .iter()
                .filter(|c| c.selected && c.start < offset + n && c.end > offset)
            {
                let start = change.start.saturating_sub(offset) * stride;
                b[cursor..start].copy_from_slice(&a[cursor..start]);
                cursor = (change.end - offset).min(n) * stride;
            }
            if cursor < n * stride {
                b[cursor..n * stride].copy_from_slice(&a[cursor..n * stride]);
            }
            out.write_all(&b[..n * stride])?;
            hash.update(&b[..n * stride]);
            Ok(())
        })?;
        if !(frames * stride).is_multiple_of(2) {
            out.write_all(&[0])?;
            hash.update([0]);
        }
        out.sync_data()?;
        out.rewind()?;
        out.write_all(&header)?;
        out.sync_all()?;
        out.rewind()?;
        let mut readback = Sha256::new();
        let mut bytes = vec![0; 128 * 1024];
        loop {
            check_stop(stop)?;
            let n = out.read(&mut bytes)?;
            if n == 0 {
                break;
            }
            readback.update(&bytes[..n]);
        }
        let expected = hash.finalize();
        if readback.finalize() != expected {
            return Err(io::Error::other(
                "The saved copy did not pass readback. Check the drive.",
            ));
        }
        Ok(format!("{expected:x}"))
    }
}

fn new_folder(parent: &Path) -> io::Result<PathBuf> {
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut private = builder;
        private.mode(0o700);
        private
    };
    for n in 1..=999 {
        let path = parent.join(format!("Studio repair {n:03}"));
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.create_new(true).write(true).read(true).open(path)
}

#[cfg(test)]
mod tests;
