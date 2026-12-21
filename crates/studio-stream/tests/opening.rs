//! Exercise the real private RTMP receiver and inspect its saved fragments.
//! All samples are generated, with no devices or external service involved.
use mp4_atom::{Decode, Ftyp, Mdat, Moof, Moov};
use sapflow_hls::fmp4::{AUDIO_TRACK, VIDEO_TRACK};
use std::{fs, path::PathBuf, time::SystemTime};
use studio_stream::{AacRate, Broadcast, Destination, Packet, Progress, Status};

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("Stream.mp4"));
        let _ = fs::remove_dir(&self.0);
    }
}

fn picture(i: u64) -> Packet {
    // x264 baseline, 16 x 16 generated black, 30 fps, one IDR per frame.
    let avcc = vec![
        1, 0x42, 0xc0, 0x0a, 0xff, 0xe1, 0, 20, 0x67, 0x42, 0xc0, 0x0a, 0xdd, 0xec, 4, 0x40, 0, 0,
        3, 0, 0x40, 0, 0, 0x0f, 3, 0xc4, 0x89, 0xe0, 1, 0, 4, 0x68, 0xce, 0x0f, 0xc8,
    ];
    let data = if i.is_multiple_of(2) {
        vec![
            0, 0, 0, 10, 0x65, 0x88, 0x84, 0x1e, 0x89, 0x8a, 0, 2, 0x6b, 0xf8,
        ]
    } else {
        vec![
            0, 0, 0, 10, 0x65, 0x88, 0x82, 7, 0xa2, 0x62, 0x80, 0, 0x9a, 0xfe,
        ]
    };
    Packet::Picture {
        avcc: Some(avcc),
        data,
    }
}

// Stereo AAC-LC silence. A byte-aligned data stream element numbers each
// access unit so that a duplicate cannot hide a missing unit in the file.
fn sound(i: u64) -> Vec<u8> {
    let [hi, lo] = u16::try_from(i).unwrap().to_be_bytes();
    vec![0x81, 2, hi, lo, 0x21, 0x10, 4, 0x60, 0x8c, 0x1c]
}

fn inspect(mut file: &[u8]) {
    Ftyp::decode(&mut file).unwrap();
    let movie = Moov::decode(&mut file).unwrap();
    assert_eq!(movie.trak.len(), 2);
    let (mut video, mut audio) = (0, 0);
    while !file.is_empty() {
        let size = file.len();
        let moof = Moof::decode(&mut file).unwrap();
        let header = size - file.len() + 8;
        let data = Mdat::decode(&mut file).unwrap().data;
        for track in moof.traf {
            for run in track.trun {
                let mut at = run.data_offset.unwrap() as usize - header;
                for sample in run.entries {
                    let end = at + sample.size.unwrap() as usize;
                    match track.tfhd.track_id {
                        VIDEO_TRACK => video += 1,
                        AUDIO_TRACK => {
                            assert_eq!(&data[at..end], sound(audio));
                            audio += 1;
                        }
                        _ => panic!("unexpected track"),
                    }
                    at = end;
                }
            }
        }
    }
    assert_eq!((video, audio), (192, 300));
}

#[test]
fn two_seconds_of_opening_audio_survive_either_callback_order() {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for picture_first in [true, false] {
        let dir = std::env::temp_dir().join(format!(
            "studio-opening-{}-{stamp}-{picture_first}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        let scratch = Scratch(dir);
        let path = scratch.0.join("Stream.mp4");
        let progress = Progress::default();
        let mut stream = Broadcast::open(
            Destination::Rehearsal(path.clone()),
            Some(AacRate::Hz48000),
            progress.clone(),
        )
        .unwrap();
        let mut false_stall = None;
        let mut offer = |ms: u64, packet: Packet| {
            if stream.picture_starved(ms, &packet) {
                false_stall.get_or_insert(ms);
            }
            stream
                .push(ms, packet)
                .unwrap_or_else(|e| panic!("{ms} ms: {e}"));
        };
        // SFMovie releases the held PCM immediately after its first IDR.
        // The independent broadcast can also receive sound before any IDR.
        if picture_first {
            offer(0, picture(0));
        }
        let ms = |i: u64| (i * 1024 + 24) / 48;
        for i in 0..96 {
            offer(ms(i), Packet::Sound(sound(i)));
        }
        let mut next = 96;
        for i in u64::from(picture_first)..192 {
            let time = (i * 1000 + 15) / 30;
            offer(time, picture(i));
            while next < 300 && ms(next) < (i + 1) * 1000 / 30 {
                offer(ms(next), Packet::Sound(sound(next)));
                next += 1;
            }
        }
        stream.finish().unwrap();
        assert!(matches!(progress.read(), Status::Saved(_)));
        inspect(&fs::read(path).unwrap());
        assert_eq!(false_stall, None);
    }
}
