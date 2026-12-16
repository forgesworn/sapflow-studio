//! Full production part length, accelerated. Every stereo frame carries its
//! own sequence number so a missing or repeated sample fails even at the join.
use std::fs::{self, File};
use std::io::Read;
use std::path::PathBuf;
use studio_audio::{Format, WavWriter};

const PART: usize = 48_000 * 30 * 60;
const EXTRA: usize = 48_000;
const BLOCK: usize = 4093;

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "accelerated 30-minute WAV split, needs 520 MB of scratch space"]
fn full_length_wav_join_preserves_every_stereo_frame() {
    let path = std::env::temp_dir().join(format!("studio-wav-split-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    let format = Format {
        rate: 48_000,
        channels: 2,
    };
    let mut wav = WavWriter::new(&scratch.0, format).unwrap();
    let mut block = Vec::with_capacity(2 * BLOCK);
    for start in (0..PART + EXTRA).step_by(BLOCK) {
        block.clear();
        for n in start..(start + BLOCK).min(PART + EXTRA) {
            // Store low 23 bits on the left and the remaining bits on the
            // right. Use negative right samples to exercise sign extension.
            block.push((n & 0x7fffff) as f32 / 8388608.);
            block.push(-(((n >> 23) + 1) as f32) / 8388608.);
        }
        wav.write(&block).unwrap();
    }
    wav.checkpoint().unwrap();
    drop(wav);
    let mut next = 0;
    let mut data = vec![0; 6 * BLOCK];
    for (index, count) in [(1, PART), (2, EXTRA)] {
        let mut file = File::open(scratch.0.join(format!("Audio-{index:03}.wav"))).unwrap();
        let mut header = [0u8; 60];
        file.read_exact(&mut header).unwrap();
        assert_eq!(&header[0..4], b"RIFF");
        assert_eq!(&header[4..8], &((52 + 6 * count) as u32).to_le_bytes());
        assert_eq!(&header[22..24], &2u16.to_le_bytes());
        assert_eq!(&header[24..28], &48_000u32.to_le_bytes());
        assert_eq!(&header[34..36], &24u16.to_le_bytes());
        assert_eq!(&header[52..56], b"data");
        assert_eq!(&header[56..60], &((6 * count) as u32).to_le_bytes());
        for offset in (0..count).step_by(BLOCK) {
            let chunk = &mut data[..6 * (count - offset).min(BLOCK)];
            file.read_exact(chunk).unwrap();
            for frame in chunk.chunks_exact(6) {
                let low = i32::from_le_bytes([frame[0], frame[1], frame[2], 0]);
                let high = i32::from_le_bytes([frame[3], frame[4], frame[5], 0xff]);
                assert_eq!(low, next & 0x7fffff);
                assert_eq!(high, -(next >> 23) - 1);
                next += 1;
            }
        }
        assert_eq!(file.read(&mut data).unwrap(), 0);
    }
    assert_eq!(next as usize, PART + EXTRA);
    assert_eq!(fs::read_dir(&scratch.0).unwrap().count(), 2);
}
