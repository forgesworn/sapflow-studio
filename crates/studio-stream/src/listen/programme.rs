//! The public mix is a complete MPEG-TS segment, unlike a Sapflow viewer part.
//! Only follow the stereo sibling for the event the operator named.
use super::{ListenState, config, decode};
use sapflow_hls::{MuxerConfig, PartLookup, TsIngest};
use std::{
    hash::{DefaultHasher, Hasher},
    time::{Duration, SystemTime},
};

pub(super) const PLAYLIST: &str = "stereo.m3u8";

struct Segment<'a> {
    name: &'a str,
    worker: &'a str,
    number: u64,
    sequence: u64,
}

fn decimal(text: &str) -> Option<u64> {
    text.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| text.parse().ok())?
}

fn latest(text: &str) -> Option<Segment<'_>> {
    let mut lines = text.lines();
    if lines.next()? != "#EXTM3U" {
        return None;
    }
    let mut sequence = None;
    let mut latest = None;
    while let Some(line) = lines.next() {
        if let Some(value) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            if sequence.is_some() {
                return None;
            }
            sequence = Some(decimal(value)?);
        } else if let Some(value) = line.strip_prefix("#EXTINF:") {
            let duration = value.strip_suffix(',')?.parse::<f64>().ok()?;
            if !(duration > 0. && duration < 2.5) {
                return None;
            }
            let name = lines.next()?;
            let (worker, number) = name
                .strip_prefix("stereo-")?
                .strip_suffix(".ts")?
                .split_once('-')?;
            if worker.len() != 16
                || !worker
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return None;
            }
            latest = Some(Segment {
                name,
                worker,
                number: decimal(number)?,
                sequence: sequence?,
            });
            sequence = Some(sequence?.checked_add(1)?);
        } else if !matches!(
            line,
            "#EXT-X-VERSION:3"
                | "#EXT-X-INDEPENDENT-SEGMENTS"
                | "#EXT-X-TARGETDURATION:2"
                | "#EXT-X-DISCONTINUITY"
        ) && !line.starts_with("#EXT-X-DISCONTINUITY-SEQUENCE:")
        {
            // Includes ENDLIST, encrypted or byte-range media, and other URLs.
            return None;
        }
    }
    latest
}

#[derive(Default)]
pub(super) struct Probe {
    last: Option<(String, u64, u64)>,
    last_sample: Option<u64>,
}

impl Probe {
    pub(super) fn check(
        &mut self,
        list: &str,
        get: impl FnOnce(&str) -> Option<Vec<u8>>,
    ) -> Option<ListenState> {
        let segment = latest(list)?;
        let advancing = match &self.last {
            Some((worker, number, sequence)) if worker == segment.worker => {
                if segment.number <= *number || segment.sequence <= *sequence {
                    return None;
                }
                true
            }
            _ => false,
        };
        let bytes = get(segment.name)?;
        // An origin can rename stale segments. Even silence has progressing
        // MPEG-TS timestamps, so an identical body proves no new sample.
        let mut hash = DefaultHasher::new();
        hash.write(&bytes);
        let fingerprint = hash.finish();
        if advancing && self.last_sample == Some(fingerprint) {
            return None;
        }
        let sample = transport(&bytes)?;
        self.last_sample = Some(fingerprint);
        self.last = Some((segment.worker.to_owned(), segment.number, segment.sequence));
        Some(if advancing {
            sample
        } else {
            ListenState::Checking
        })
    }
}

fn transport(bytes: &[u8]) -> Option<ListenState> {
    // Reuse Sapflow's bounded TS/PES/ADTS validation and the existing AAC
    // decoder. A whole public segment (<2.5 s) fits one independent part.
    let mut input = TsIngest::new(MuxerConfig {
        segment_min: Duration::from_secs(3),
        part_min: Duration::from_secs(3),
        ..Default::default()
    });
    let now = SystemTime::now();
    let mut update = input.push(bytes, now).ok()?;
    update.merge(input.finish(now).ok()?);
    if update.media_loss || input.dropped_packets() != 0 {
        return None;
    }
    let muxer = input.muxer()?;
    if muxer.video().is_some() || muxer.next_part_id() != 1 {
        return None;
    }
    let PartLookup::Found(part) = muxer.part(0) else {
        return None;
    };
    decode(config(muxer.init())?, &part.data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Viewer;

    const WORKER: &str = "0a1b2c3d4e5f6789";

    fn playlist(sequence: u64, worker: &str, number: u64) -> String {
        format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-INDEPENDENT-SEGMENTS\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:{sequence}\n#EXT-X-DISCONTINUITY-SEQUENCE:1\n#EXTINF:1.002667,\nstereo-{worker}-{number}.ts\n"
        )
    }

    // PAT and PMT for a single AAC elementary stream (PID 0x100) and
    // independently generated AAC-LC silence. No captured media.
    fn silence(counter: u8) -> Vec<u8> {
        let mut bytes = vec![0xff; 3 * 188];
        bytes[..21].copy_from_slice(&[
            0x47, 0x40, 0x00, 0x10, 0x00, 0x00, 0xb0, 0x0d, 0x00, 0x01, 0xc1, 0x00, 0x00, 0x00,
            0x01, 0xf0, 0x00, 0x2a, 0xb1, 0x04, 0xb2,
        ]);
        bytes[188..188 + 26].copy_from_slice(&[
            0x47, 0x50, 0x00, 0x10, 0x00, 0x02, 0xb0, 0x12, 0x00, 0x01, 0xc1, 0x00, 0x00, 0xe1,
            0x00, 0xf0, 0x00, 0x0f, 0xe1, 0x00, 0xf0, 0x00, 0xb6, 0x9b, 0xc0, 0xd9,
        ]);
        let packet = &mut bytes[376..];
        packet[..6].copy_from_slice(&[0x47, 0x41, 0x00, 0x30 | counter, 65, 0]);
        packet[70..84]
            .copy_from_slice(&[0, 0, 1, 0xc0, 0, 112, 0x80, 0x80, 5, 0x21, 0, 7, 0xd8, 0x61]);
        for frame in packet[84..].chunks_exact_mut(13) {
            frame.copy_from_slice(&[
                0xff, 0xf1, 0x4c, 0x80, 1, 0xbf, 0xfc, 0x21, 0x10, 4, 0x60, 0x8c, 0x1c,
            ]);
        }
        bytes
    }

    #[test]
    fn public_stereo_is_an_explicit_event_playlist_only() {
        let link = "https://viewer.example.invalid/live-programme/show_1/stereo.m3u8";
        assert!(Viewer::parse(link).unwrap().is_public_programme());
        assert!(
            !Viewer::parse("https://viewer.example.invalid/live/a/stream.m3u8")
                .unwrap()
                .is_public_programme()
        );
        for bad in [
            "live",
            "live-programme/..",
            "live-programme/a/b",
            "live-programme/",
            "live-programme/event.key",
            "live-programme/a%2fb",
        ] {
            assert!(Viewer::parse(&link.replace("live-programme/show_1", bad)).is_err());
        }
        assert!(Viewer::parse(&format!("{link}?key=fixture")).is_err());
        assert!(Viewer::parse(&link.replace("https://", "http://")).is_err());
    }

    #[test]
    fn public_probe_accepts_only_the_current_stereo_sibling() {
        let list = playlist(7, WORKER, 2);
        let name = format!("stereo-{WORKER}-2.ts");
        let cut = format!(
            "{list}#EXT-X-DISCONTINUITY\n#EXTINF:0.998000,\nstereo-aaaaaaaaaaaaaaaa-0.ts\n"
        );
        assert_eq!(latest(&cut).unwrap().sequence, 8);
        assert_eq!(latest(&cut).unwrap().worker, "aaaaaaaaaaaaaaaa");
        for bad in [
            format!("https://other.example.invalid/{name}"),
            format!("../{name}"),
            format!("{name}?key=fixture"),
            name.replace("stereo", "audio"),
            name.replace(WORKER, "short"),
            name.replace(WORKER, "gggggggggggggggg"),
            name.replace("-2.ts", "-+2.ts"),
        ] {
            assert!(latest(&list.replace(&name, &bad)).is_none());
        }
        for extra in ["#EXT-X-ENDLIST", "#EXT-X-GAP", "#EXT-X-KEY:METHOD=AES-128"] {
            assert!(latest(&format!("{list}{extra}\n")).is_none());
        }
    }

    #[test]
    fn confirms_new_decoded_samples_and_rechecks_after_a_cut() {
        let mut probe = Probe::default();
        let first = playlist(7, WORKER, 2);
        assert_eq!(
            probe.check(&first, |name| {
                assert_eq!(name, "stereo-0a1b2c3d4e5f6789-2.ts");
                Some(silence(0))
            }),
            Some(ListenState::Checking)
        );
        for stale in [first, playlist(8, WORKER, 2), playlist(7, WORKER, 3)] {
            assert_eq!(
                probe.check(&stale, |_| panic!("stale sample fetched")),
                None
            );
        }
        let second = playlist(8, WORKER, 3);
        assert_eq!(probe.check(&second, |_| Some(silence(0))), None);
        assert_eq!(
            probe.check(&second, |_| Some(silence(1)[..550].into())),
            None
        );
        assert_eq!(
            probe.check(&second, |_| Some(silence(1))),
            Some(ListenState::Quiet)
        );
        assert_eq!(
            probe.check(&playlist(9, "aaaaaaaaaaaaaaaa", 0), |_| Some(silence(2))),
            Some(ListenState::Checking)
        );
    }

    #[test]
    #[ignore = "requires FFmpeg to generate synthetic AAC transport streams"]
    fn generated_public_programme_channel_checks() {
        for (source, expected) in [
            ("sin(440*2*PI*t)|sin(660*2*PI*t)", ListenState::Stereo),
            ("0|sin(660*2*PI*t)", ListenState::LeftQuiet),
            ("sin(440*2*PI*t)|0", ListenState::RightQuiet),
            ("0|0", ListenState::Quiet),
        ] {
            let audio = format!("aevalsrc={source}:s=48000:d=1");
            let output = std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin", "-v", "error", "-f", "lavfi", "-i", &audio, "-c:a", "aac", "-b:a",
                    "256k", "-f", "mpegts", "pipe:1",
                ])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(transport(&output.stdout), Some(expected));
        }
    }
}
