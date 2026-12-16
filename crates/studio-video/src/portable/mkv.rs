//! Two fixed Matroska tracks. Every camera frame is a keyframe. Small,
//! complete clusters remain readable if recording ends before the index.
use crate::create_file;
use std::{
    fs::File,
    io::{self, BufWriter, Seek, SeekFrom, Write},
    path::Path,
};
use studio_audio::Format;

const CUES: u32 = 0x1c53bb6b;
const SECOND: u64 = 1_000_000;

fn header(out: &mut Vec<u8>, id: u32, size: usize) {
    let id_bytes = id.to_be_bytes();
    out.extend_from_slice(&id_bytes[(id.leading_zeros() / 8) as usize..]);
    // Fixed four-byte EBML size, reserving the all-ones unknown length.
    assert!(size < 0x0fff_ffff);
    out.extend_from_slice(&(0x1000_0000 | size as u32).to_be_bytes());
}

fn field(out: &mut Vec<u8>, id: u32, bytes: &[u8]) {
    header(out, id, bytes.len());
    out.extend_from_slice(bytes);
}

fn number(out: &mut Vec<u8>, id: u32, n: u64) {
    field(
        out,
        id,
        &n.to_be_bytes()[((n.leading_zeros() / 8) as usize).min(7)..],
    );
}

fn group(out: &mut Vec<u8>, id: u32, append: impl FnOnce(&mut Vec<u8>)) {
    header(out, id, 0);
    let start = out.len();
    append(out);
    let size = out.len() - start;
    assert!(size < 0x0fff_ffff);
    out[start - 4..start].copy_from_slice(&(0x1000_0000 | size as u32).to_be_bytes());
}

fn tracks(out: &mut Vec<u8>, audio: Option<Format>) -> u64 {
    let mut interval = 0;
    group(out, 0x1654ae6b, |out| {
        group(out, 0xae, |out| {
            number(out, 0xd7, 1);
            number(out, 0x73c5, 1);
            number(out, 0x83, 1);
            field(out, 0x86, b"V_MJPEG");
            // DefaultDuration is a playback hint in nanoseconds. Retain
            // variable packet timestamps and patch the mean on clean close.
            field(out, 0x23e383, &33_333_333u64.to_be_bytes());
            interval = (out.len() - 8) as u64;
            group(out, 0xe0, |out| {
                number(out, 0xb0, 1280);
                number(out, 0xba, 720);
            });
        });
        if let Some(format) = audio {
            group(out, 0xae, |out| {
                number(out, 0xd7, 2);
                number(out, 0x73c5, 2);
                number(out, 0x83, 2);
                field(out, 0x86, b"A_PCM/INT/LIT");
                group(out, 0xe1, |out| {
                    field(out, 0xb5, &f64::from(format.rate).to_be_bytes());
                    number(out, 0x9f, u64::from(format.channels));
                    number(out, 0x6264, 24);
                });
            });
        }
    });
    interval
}

fn seek_head(position: u64) -> Vec<u8> {
    let mut data = Vec::new();
    group(&mut data, 0x114d9b74, |out| {
        group(out, 0x4dbb, |out| {
            field(out, 0x53ab, &CUES.to_be_bytes());
            field(out, 0x53ac, &position.to_be_bytes());
        });
    });
    data
}

fn reserve(out: &mut Vec<u8>, len: usize) {
    // A Void uses a one-byte ID and the same four-byte size as all fields.
    field(out, 0xec, &vec![0; len - 5]);
}

pub(super) struct Movie {
    out: BufWriter<File>,
    segment: u64,
    position: u64,
    duration: u64,
    interval: u64,
    pictures: u64,
    first_picture: u64,
    last_picture: u64,
    index: Vec<u8>,
    next_cue: u64,
    scratch: Vec<u8>,
}

impl Movie {
    pub fn bytes(&self) -> u64 {
        self.segment + self.position
    }
    pub fn new(dir: &Path, format: Option<Format>) -> io::Result<Self> {
        let mut out = BufWriter::new(create_file(&dir.join("Video.mkv"))?);
        let mut data = Vec::new();
        group(&mut data, 0x1a45dfa3, |out| {
            number(out, 0x4286, 1);
            number(out, 0x42f7, 1);
            number(out, 0x42f2, 4);
            number(out, 0x42f3, 8);
            field(out, 0x4282, b"matroska");
            number(out, 0x4287, 4);
            number(out, 0x4285, 2);
        });
        data.extend_from_slice(&[
            0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        ]);
        let segment = data.len() as u64;
        // Reserve space for a SeekHead pointing at the final cue table.
        reserve(&mut data, seek_head(0).len());
        let mut duration_field = Vec::new();
        field(&mut duration_field, 0x4489, &0f64.to_be_bytes());
        group(&mut data, 0x1549a966, |out| {
            number(out, 0x2ad7b1, 1000); // one tick per microsecond
            field(out, 0x4d80, b"Sapflow Studio");
            field(out, 0x5741, b"Sapflow Studio");
            reserve(out, duration_field.len()); // replaced with Duration on clean close
        });
        let duration = (data.len() - duration_field.len()) as u64;
        let interval = tracks(&mut data, format);
        out.write_all(&data)?;
        Ok(Self {
            out,
            segment,
            position: data.len() as u64 - segment,
            duration,
            interval,
            pictures: 0,
            first_picture: 0,
            last_picture: 0,
            index: vec![],
            next_cue: 0,
            scratch: vec![],
        })
    }

    pub fn write(&mut self, us: u64, jpeg: &[u8], pcm: &[u8]) -> io::Result<()> {
        if !jpeg.is_empty() {
            if self.pictures == 0 {
                self.first_picture = us;
            }
            self.last_picture = us;
            self.pictures += 1;
        }
        if !jpeg.is_empty() && us >= self.next_cue {
            group(&mut self.index, 0xbb, |out| {
                number(out, 0xb3, us);
                group(out, 0xb7, |out| {
                    number(out, 0xf7, 1);
                    number(out, 0xf1, self.position);
                });
            });
            self.next_cue = us + SECOND;
        }
        let data = &mut self.scratch;
        data.clear();
        header(data, 0x1f43b675, 0);
        number(data, 0xe7, us);
        for (track, bytes) in [(0x81, jpeg), (0x82, pcm)] {
            if !bytes.is_empty() {
                header(data, 0xa3, bytes.len() + 4);
                data.extend_from_slice(&[track, 0, 0, 0x80]);
                data.extend_from_slice(bytes);
            }
        }
        let size = data.len() - 8;
        data[4..8].copy_from_slice(&(0x1000_0000 | size as u32).to_be_bytes());
        self.out.write_all(data)?;
        self.position += data.len() as u64;
        Ok(())
    }

    pub fn finish(mut self, us: u64) -> io::Result<()> {
        if self.index.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut data = Vec::new();
        header(&mut data, CUES, self.index.len());
        self.out.write_all(&data)?;
        self.out.write_all(&self.index)?;
        self.out.flush()?;
        self.out.get_ref().sync_data()?;
        let mut data = seek_head(self.position);
        self.out.seek(SeekFrom::Start(self.segment))?;
        self.out.write_all(&data)?;
        data.clear();
        field(&mut data, 0x4489, &(us as f64).to_be_bytes());
        self.out.seek(SeekFrom::Start(self.duration))?;
        self.out.write_all(&data)?;
        if self.pictures > 1 && self.last_picture > self.first_picture {
            let ns = (self.last_picture - self.first_picture) * 1000 / (self.pictures - 1);
            self.out.seek(SeekFrom::Start(self.interval))?;
            self.out.write_all(&ns.to_be_bytes())?;
        }
        self.out.flush()?;
        self.out.get_ref().sync_all()
    }
}
