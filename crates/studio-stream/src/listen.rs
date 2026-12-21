//! An independent, muted sample of the audience path. Only the operator's
//! explicit viewer URL reaches this worker. It never sees the publish key.
mod programme;

use crate::{AacRate, Endpoint, Result};
use fmp4_kit::read::{TrackCodec, parse_fragment, parse_init};
use sapflow_hls::{
    fmp4::AUDIO_TRACK,
    playlist::{Chunk, MEDIA_PLAYLIST, parse_chunk},
};
use std::{
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use symphonia_codec_aac::AacDecoder;
use symphonia_core::{
    audio::{AudioBufferRef, Signal},
    codecs::{CODEC_TYPE_AAC, CodecParameters, Decoder},
    formats::Packet,
};

const ADDRESS: &str = "Use a Sapflow or public stereo HTTPS playlist without a key or query.";
const STALE: Duration = Duration::from_secs(5);

pub struct Viewer(String);

impl Viewer {
    pub fn parse(value: &str) -> Result<Self> {
        if value.len() > 1024 {
            return Err(ADDRESS);
        }
        let (base, name) = value.rsplit_once('/').ok_or(ADDRESS)?;
        if !matches!(name, "index.m3u8" | MEDIA_PLAYLIST | programme::PLAYLIST) {
            return Err(ADDRESS);
        }
        let (scheme, rest) = base.split_once("://").ok_or(ADDRESS)?;
        let mut parts = rest.split('/');
        let authority = parts.next().ok_or(ADDRESS)?;
        if scheme != "https"
            && !(scheme == "http" && authority.split(':').next() == Some("127.0.0.1"))
        {
            return Err(ADDRESS);
        }
        Endpoint::parse(&format!("rtmps://{authority}/live")).map_err(|_| ADDRESS)?;
        if name == programme::PLAYLIST {
            let (Some("live-programme"), Some(event), None) =
                (parts.next(), parts.next(), parts.next())
            else {
                return Err(ADDRESS);
            };
            if !(1..=120).contains(&event.len())
                || !event
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
            {
                return Err(ADDRESS);
            }
        }
        for dir in parts {
            if matches!(dir, "" | "." | "..")
                || !dir
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
            {
                return Err(ADDRESS);
            }
        }
        Ok(Self(value.to_owned()))
    }

    pub fn is_public_programme(&self) -> bool {
        self.0.rsplit('/').next() == Some(programme::PLAYLIST)
    }

    pub fn start(self) -> Result<Listener> {
        let public_programme = self.is_public_programme();
        let (cancel, stop) = mpsc::channel();
        let health = Arc::new(Mutex::new(Health::default()));
        let indicator = health.clone();
        thread::Builder::new()
            .name("Studio listener".into())
            .spawn(move || {
                let mut reader = Reader::new(self);
                while stop.try_recv() == Err(mpsc::TryRecvError::Empty) {
                    let started = Instant::now();
                    let sample = reader.check(&stop);
                    indicator
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .update(sample, started);
                    // Confirm that a new playlist is advancing promptly.
                    // A full poll interval here can hide a missing channel
                    // at the start of a performance or after reconnecting.
                    let delay = if sample == Some(ListenState::Checking) {
                        350
                    } else {
                        1250
                    };
                    if stop.recv_timeout(Duration::from_millis(delay))
                        != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
            })
            .map_err(|_| "Cannot start the audience check.")?;
        Ok(Listener {
            public_programme,
            _cancel: cancel,
            health,
        })
    }
}

pub struct Listener {
    public_programme: bool,
    _cancel: mpsc::Sender<()>,
    health: Arc<Mutex<Health>>,
}

impl Listener {
    pub fn is_public_programme(&self) -> bool {
        self.public_programme
    }

    pub fn state(&self) -> ListenState {
        self.health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state(Instant::now())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListenState {
    #[default]
    Checking,
    Unavailable,
    Stalled,
    Quiet,
    LeftQuiet,
    RightQuiet,
    Stereo,
}

#[derive(Default)]
struct Health {
    last: Option<Instant>,
    state: ListenState,
}

impl Health {
    fn update(&mut self, result: Option<ListenState>, now: Instant) {
        if let Some(state) = result {
            self.state = state;
            self.last = Some(now);
        } else if self.last.is_none() {
            self.state = ListenState::Unavailable;
        }
    }

    fn state(&self, now: Instant) -> ListenState {
        if self
            .last
            .is_some_and(|last| now.duration_since(last) >= STALE)
        {
            ListenState::Stalled
        } else {
            self.state
        }
    }
}

struct Part<'a> {
    prefix: &'a str,
    id: u64,
    init: &'a str,
    name: &'a str,
}

// Only request the exact sibling filenames generated by Sapflow. Ignore
// preload hints and never fetch an arbitrary URI supplied by a playlist.
fn latest(text: &str) -> Option<Part<'_>> {
    if text.lines().next()? != "#EXTM3U" {
        return None;
    }
    let mut init = None;
    let mut latest = None;
    for line in text.lines() {
        if line == "#EXT-X-ENDLIST" {
            return None;
        }
        if let Some(uri) = line.strip_prefix("#EXT-X-MAP:URI=\"") {
            init = Some(uri.strip_suffix('"')?);
            latest = None;
        }
        if let Some(line) = line.strip_prefix("#EXT-X-PART:") {
            let name = line.split_once(",URI=\"")?.1.split_once('"')?.0;
            let prefix = name.split_once('_')?.0;
            if prefix.is_empty()
                || prefix.len() > 64
                || !prefix.bytes().all(|c| c.is_ascii_hexdigit())
            {
                return None;
            }
            let Chunk::Part(id) = parse_chunk(prefix, name)? else {
                return None;
            };
            let init = init?;
            if !matches!(
                parse_chunk(prefix, init)?,
                Chunk::Init | Chunk::InitEpoch(_)
            ) {
                return None;
            }
            latest = Some(Part {
                prefix,
                id,
                init,
                name,
            });
        }
    }
    latest
}

struct Reader {
    agent: ureq::Agent,
    url: String,
    last: Option<(String, u64)>,
    programme: programme::Probe,
    init: Option<(String, [u8; 2])>,
}

impl Reader {
    fn new(viewer: Viewer) -> Self {
        #[expect(
            deprecated,
            reason = "Use the same explicit Ring provider as the publisher"
        )]
        let crypto = Arc::new(rustls::crypto::ring::default_provider());
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(crypto)
            .build();
        let agent = ureq::Agent::config_builder()
            .max_redirects(0)
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(3)))
            .tls_config(tls)
            .build()
            .into();
        Self {
            agent,
            url: viewer.0,
            last: None,
            programme: programme::Probe::default(),
            init: None,
        }
    }

    fn check(&mut self, stop: &mpsc::Receiver<()>) -> Option<ListenState> {
        let get = |url: &str, limit| {
            if stop.try_recv() != Err(mpsc::TryRecvError::Empty) {
                return None;
            }
            let mut result = self.agent.get(url).call().ok()?;
            if result.status() != 200 {
                return None;
            }
            result
                .body_mut()
                .with_config()
                .limit(limit)
                .read_to_vec()
                .ok()
        };
        let (base, name) = self.url.rsplit_once('/')?;
        let first = get(&self.url, 128 << 10)?;
        if name == programme::PLAYLIST {
            return self
                .programme
                .check(std::str::from_utf8(&first).ok()?, |segment| {
                    get(&format!("{base}/{segment}"), 96 << 10)
                });
        }
        let playlist = if name == "index.m3u8" {
            if !std::str::from_utf8(&first)
                .ok()?
                .lines()
                .any(|line| line == MEDIA_PLAYLIST)
            {
                return None;
            }
            get(&format!("{base}/{MEDIA_PLAYLIST}"), 128 << 10)?
        } else {
            first
        };
        let part = latest(std::str::from_utf8(&playlist).ok()?)?;
        let advancing = match &self.last {
            Some((prefix, id)) if prefix == part.prefix => {
                if *id >= part.id {
                    return None;
                }
                true
            }
            _ => false,
        };
        if self.init.as_ref().is_none_or(|(name, _)| name != part.init) {
            let bytes = get(&format!("{base}/{}", part.init), 64 << 10)?;
            self.init = Some((part.init.to_owned(), config(&bytes)?));
        }
        let bytes = get(&format!("{base}/{}", part.name), 2 << 20)?;
        let result = decode(self.init.as_ref()?.1, &bytes)?;
        self.last = Some((part.prefix.to_owned(), part.id));
        Some(if advancing {
            result
        } else {
            ListenState::Checking
        })
    }
}

fn config(init: &[u8]) -> Option<[u8; 2]> {
    let parsed = parse_init(init).ok()?;
    let track = parsed.track(AUDIO_TRACK)?;
    let TrackCodec::Aac(audio) = track.codec else {
        return None;
    };
    let expected = AacRate::from_hz(track.timescale).ok()?.config();
    (audio.audio_specific_config == expected).then_some(expected)
}

fn decode(asc: [u8; 2], part: &[u8]) -> Option<ListenState> {
    let parsed = parse_fragment(part).ok()?;
    let audio = parsed.track(AUDIO_TRACK)?;
    if audio.trun_count() != 1 {
        return None;
    }
    let run = audio.truns().next()?;
    if !(2..=128).contains(&(run.sample_count as usize)) {
        return None;
    }
    let slices = parsed.sample_slices(audio, run, None).ok()?;
    let mut params = CodecParameters::new();
    params
        .for_codec(CODEC_TYPE_AAC)
        .with_extra_data(Box::new(asc));
    let mut decoder = AacDecoder::try_new(&params, &Default::default()).ok()?;
    let mut signal = [false; 2];
    for (i, (_, sample_bytes)) in slices.enumerate() {
        let packet = Packet::new_from_slice(AUDIO_TRACK, i as u64 * 1024, 1024, sample_bytes);
        let AudioBufferRef::F32(pcm) = decoder.decode(&packet).ok()? else {
            return None;
        };
        if pcm.spec().channels.count() != 2 || pcm.frames() != 1024 {
            return None;
        }
        // Discard the first overlap window of each independent sample.
        if i > 0 {
            for (side, active) in signal.iter_mut().enumerate() {
                *active |= pcm
                    .chan(side)
                    .iter()
                    .any(|v| v.is_finite() && v.abs() > 0.001);
            }
        }
    }
    Some(match signal {
        [true, true] => ListenState::Stereo,
        [false, false] => ListenState::Quiet,
        [true, false] => ListenState::RightQuiet,
        [false, true] => ListenState::LeftQuiet,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_playlists_and_local_http_are_allowed() {
        for good in [
            "https://viewer.example.invalid/live/event/index.m3u8",
            "https://viewer.example.invalid:8443/live/a-1/stream.m3u8",
            "http://127.0.0.1:9090/live/a/stream.m3u8",
        ] {
            assert!(Viewer::parse(good).is_ok(), "{good}");
        }
        for bad in [
            "https://user:pass@viewer.example.invalid/index.m3u8",
            "https://viewer.example.invalid/live/../index.m3u8",
            "https://viewer.example.invalid/live/index.m3u8?key=fixture",
            "http://viewer.example.invalid/index.m3u8",
            "http://127.0.0.1.example.invalid/index.m3u8",
            "http://127.0.0.1:12@viewer.example.invalid/index.m3u8",
            "rtmps://viewer.example.invalid/live",
        ] {
            assert!(Viewer::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn follow_maps_without_fetching_hints_or_other_hosts() {
        let list = "#EXTM3U\n#EXT-X-MAP:URI=\"a1_init.mp4\"\n#EXT-X-PART:DURATION=0.2,URI=\"a1_part2.mp4\"\n#EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"a1_init3.mp4\"\n#EXT-X-PART:DURATION=0.2,URI=\"a1_part3.mp4\",INDEPENDENT=YES\n#EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"a1_part4.mp4\"";
        let part = latest(list).unwrap();
        assert_eq!(
            (part.id, part.init, part.name),
            (3, "a1_init3.mp4", "a1_part3.mp4")
        );
        for bad in [
            "https://example.invalid/a1_part3.mp4",
            "../a1_part3.mp4",
            "b1_part3.mp4",
            "a1_init4.mp4",
        ] {
            assert!(latest(&list.replace("a1_part3.mp4", bad)).is_none());
        }
        assert!(latest(&format!("{list}\n#EXT-X-ENDLIST")).is_none());
        assert!(latest(&list.replace("a1_init3.mp4", "//host/a1_init3.mp4")).is_none());
    }

    #[test]
    fn a_missing_or_stale_sample_never_keeps_a_green_light() {
        let now = Instant::now();
        let mut health = Health::default();
        assert_eq!(health.state(now), ListenState::Checking);
        health.update(None, now);
        assert_eq!(health.state(now), ListenState::Unavailable);
        health.update(Some(ListenState::Stereo), now);
        health.update(None, now + Duration::from_secs(2));
        assert_eq!(health.state(now + STALE), ListenState::Stalled);
        health.update(Some(ListenState::LeftQuiet), now + STALE);
        assert_eq!(health.state(now + STALE), ListenState::LeftQuiet);
    }

    #[test]
    fn decoded_silence_is_distinct_from_missing_media() {
        use sapflow_hls::{codec::AacConfig, fmp4};
        for (index, rate) in [(3, 48000), (4, 44100)] {
            let aac = AacConfig {
                object_type: 2,
                sample_rate_index: index,
                sample_rate: rate,
                channels: 2,
            };
            let init = fmp4::init_segment_for_tracks(None, Some(&aac), Duration::ZERO).unwrap();
            let asc = config(&init).unwrap();
            // One raw stereo AAC-LC frame from the generated silence fixture.
            let unit = fmp4::Sample {
                duration: 1024,
                cts: 0,
                sync: true,
                data: vec![0x21, 0x10, 4, 0x60, 0x8c, 0x1c].into(),
            };
            let part = fmp4::encode_part(
                1,
                &[fmp4::TrackRun {
                    track_id: AUDIO_TRACK,
                    base_time: 0,
                    samples: &[unit.clone(), unit],
                }],
            );
            assert_eq!(decode(asc, &part), Some(ListenState::Quiet));
            assert_eq!(decode(asc, &part[..part.len() - 1]), None);
            let mut trailing = part.to_vec();
            trailing.push(0);
            assert_eq!(decode(asc, &trailing), None);
        }

        // Single-sample and oversized runs, truncated init and trailing init bytes are rejected.
        let aac = AacConfig {
            object_type: 2,
            sample_rate_index: 3,
            sample_rate: 48000,
            channels: 2,
        };
        let init = fmp4::init_segment_for_tracks(None, Some(&aac), Duration::ZERO).unwrap();
        assert!(config(&init[..init.len() - 1]).is_none());
        let mut init_trailing = init.to_vec();
        init_trailing.push(0);
        assert!(config(&init_trailing).is_none());

        let mut opus_buf = [0u8; 1024];
        let opus_init = fmp4_kit::Init::with_opus(None, 2, fmp4_kit::Presentation::Live)
            .unwrap()
            .write_into(&mut opus_buf)
            .unwrap();
        assert!(config(opus_init).is_none());

        let unit = fmp4::Sample {
            duration: 1024,
            cts: 0,
            sync: true,
            data: vec![0x21, 0x10, 4, 0x60, 0x8c, 0x1c].into(),
        };
        let one_sample = fmp4::encode_part(
            1,
            &[fmp4::TrackRun {
                track_id: AUDIO_TRACK,
                base_time: 0,
                samples: std::slice::from_ref(&unit),
            }],
        );
        assert_eq!(decode([0x11, 0x90], &one_sample), None);
        let too_many = vec![unit; 129];
        let oversized = fmp4::encode_part(
            2,
            &[fmp4::TrackRun {
                track_id: AUDIO_TRACK,
                base_time: 0,
                samples: &too_many,
            }],
        );
        assert_eq!(decode([0x11, 0x90], &oversized), None);
    }
}
