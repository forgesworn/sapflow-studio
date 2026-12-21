//! The stream is the only lossy audio path. Sample counts, including the
//! partial last frame, come from the same clock as the independent WAV.
use fdk_aac_rs::encoder::{Aot, Bitrate, ChannelMode, Encoder as Aac, Transport};
use openh264::{
    OpenH264API, Timestamp,
    encoder::FrameType,
    encoder::{
        BitRate, Complexity, Encoder, EncoderConfig, FrameRate, Level, Profile, RateControlMode,
    },
    formats::{RgbSliceU8, YUVBuffer},
};
use studio_audio::Format;
use studio_stream::{AacRate, Packet, Result};

const AUDIO: &str = "Stream audio encoder stopped. Check the local WAV.";
const VIDEO: &str = "Stream video encoder stopped. Check the camera.";
const FRAME: usize = 1024;

pub(super) struct Music {
    codec: Aac,
    rate: u64,
    channels: usize,
    input: Vec<i16>,
    bytes: Vec<u8>,
    skip: u32,
    samples: u64,
    sent: u64,
}

impl Music {
    pub fn new(Format { rate, channels }: Format) -> Result<Self> {
        let config = AacRate::from_hz(rate)?.config();
        let mut codec = Aac::builder()
            .aot(Aot::AacLc)
            .sample_rate(rate)
            .channel_mode(ChannelMode::Stereo)
            .bitrate(Bitrate::Cbr(320000))
            .afterburner(true)
            .transport(Transport::Raw)
            .build()
            .map_err(|_| AUDIO)?;
        let info = codec.info().map_err(|_| AUDIO)?;
        if info.config() != config || info.frame_length() != FRAME as u32 {
            return Err(AUDIO);
        }
        // Align priming to whole access units before discarding it. This
        // preserves the attack of the first note even for a fractional delay.
        let delay = info.delay();
        let skip = delay.div_ceil(FRAME as u32);
        let padding = skip as usize * FRAME - delay as usize;
        let mut input = Vec::with_capacity(2 * FRAME);
        input.resize(2 * padding, 0);
        Ok(Self {
            codec,
            rate: rate.into(),
            channels: channels.into(),
            input,
            bytes: vec![0; info.max_out_buf_bytes() as usize],
            // The decoder needs the preceding transform window for overlap.
            // Keep one priming packet so the attack is present at full level.
            skip: skip.checked_sub(1).ok_or(AUDIO)?,
            samples: 0,
            sent: 0,
        })
    }

    pub fn lead_ms(&self) -> u64 {
        FRAME as u64 * 1000 / self.rate
    }

    fn frame(&mut self, send: &mut impl FnMut(u64, Packet) -> Result<()>) -> Result<()> {
        let out = self
            .codec
            .encode(&self.input, &mut self.bytes)
            .map_err(|_| AUDIO)?;
        if out.in_samples() != self.input.len() || out.out_bytes() == 0 {
            return Err(AUDIO);
        }
        self.input.clear();
        if self.skip != 0 {
            self.skip -= 1;
        } else {
            send(
                self.sent * 1000 / self.rate,
                Packet::Sound(self.bytes[..out.out_bytes()].to_vec()),
            )?;
            self.sent += FRAME as u64;
        }
        Ok(())
    }

    pub fn push(
        &mut self,
        pcm: &[f32],
        mut send: impl FnMut(u64, Packet) -> Result<()>,
    ) -> Result<()> {
        for pair in pcm.chunks_exact(self.channels) {
            let sample = |v: f32| (v * 32768.).round() as i16;
            self.input.push(sample(pair[0]));
            self.input.push(sample(pair[self.channels - 1]));
            self.samples += 1;
            if self.input.len() == 2 * FRAME {
                self.frame(&mut send)?;
            }
        }
        Ok(())
    }

    pub fn finish(&mut self, mut send: impl FnMut(u64, Packet) -> Result<()>) -> Result<()> {
        while self.samples > 0 && self.sent < self.samples + FRAME as u64 {
            self.input.resize(2 * FRAME, 0);
            self.frame(&mut send)?;
        }
        Ok(())
    }
}

pub(super) struct Picture {
    codec: Encoder,
    rate: u32,
    key: u64,
    last: Option<u64>,
    attempted: u64,
    fresh: Option<u64>,
    slate: bool,
    yuv: YUVBuffer,
    scratch: Vec<u8>,
}

// Separable box filter. Use constant tap counts and contiguous reads in
// both passes. Leave the narrow border intact and reuse one scratch image.
fn soften<const N: usize>(rgb: &mut [u8], scratch: &mut [u8]) {
    const ROW: usize = 1280 * 3;
    let radius = N / 2;
    for (src, dst) in rgb.chunks_exact(ROW).zip(scratch.chunks_exact_mut(ROW)) {
        let border = 3 * radius;
        dst[..border].copy_from_slice(&src[..border]);
        dst[ROW - border..].copy_from_slice(&src[ROW - border..]);
        for (x, out) in dst[border..ROW - border].iter_mut().enumerate() {
            let mut sum = radius as u16;
            for tap in 0..N {
                sum += u16::from(src[x + tap * 3]);
            }
            *out = (sum / N as u16) as u8;
        }
    }
    let border = radius * ROW;
    let end = rgb.len() - border;
    for (i, out) in rgb[border..end].iter_mut().enumerate() {
        let mut sum = radius as u16;
        for tap in 0..N {
            sum += u16::from(scratch[i + tap * ROW]);
        }
        *out = (sum / N as u16) as u8;
    }
}

fn encoder(rate: u32) -> Result<Encoder> {
    // A new rate starts with an IDR. Keep the decoder configuration stable.
    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(rate))
        .max_frame_rate(FrameRate::from_hz(30.))
        .rate_control_mode(RateControlMode::Bitrate)
        .profile(Profile::Baseline)
        .level(Level::Level_3_1)
        .complexity(Complexity::Low)
        .num_threads(1)
        .skip_frames(true);
    Encoder::with_api_config(OpenH264API::from_source(), config).map_err(|_| VIDEO)
}

impl Picture {
    pub fn new(rate: u32) -> Result<Self> {
        Ok(Self {
            codec: encoder(rate)?,
            rate,
            key: 0,
            last: None,
            attempted: 0,
            fresh: None,
            slate: false,
            yuv: YUVBuffer::new(1280, 720),
            scratch: Vec::new(),
        })
    }
    pub fn request_keyframe(&mut self) {
        self.codec.force_intra_frame();
    }

    pub fn encode(&mut self, jpeg: &[u8], ms: u64, rate: u32) -> Result<Option<Packet>> {
        let mut rgb = super::picture::rgb(jpeg).ok_or(VIDEO)?;
        // Dark, noisy stages can defeat bitrate control alone. Reduce only
        // the stream's spatial detail so the codec can keep sending pictures.
        if rate < 4_000_000 {
            self.scratch.resize(rgb.len(), 0);
            match rate {
                3_000_000.. => soften::<3>(&mut rgb, &mut self.scratch),
                2_000_000.. => soften::<5>(&mut rgb, &mut self.scratch),
                1_250_000.. => soften::<7>(&mut rgb, &mut self.scratch),
                _ => soften::<9>(&mut rgb, &mut self.scratch),
            }
        }
        self.yuv.read_rgb8(RgbSliceU8::new(&rgb, (1280, 720)));
        if self.slate {
            self.request_keyframe();
        }
        self.slate = false;
        self.fresh = Some(ms);
        self.compress(ms, rate)
    }

    // Sapflow seals parts on the video clock. If a camera or the computer
    // briefly stalls, advance that clock with the most recent image. Reuse
    // the converted pixels, never replay a compressed reference frame.
    pub fn hold(&mut self, ms: u64) -> Result<Option<Packet>> {
        if ms <= self.attempted || self.last.is_some_and(|last| ms.saturating_sub(last) < 180) {
            return Ok(None);
        }
        if self.last.is_none() && ms < 500 {
            return Ok(None);
        }
        if !self.slate && ms.saturating_sub(self.fresh.unwrap_or(0)) >= 500 {
            let pixels = vec![22; 1280 * 720 * 3];
            self.yuv.read_rgb8(RgbSliceU8::new(&pixels, (1280, 720)));
            self.request_keyframe();
            self.slate = true;
        }
        // Even the first slate is presented at this AAC timestamp. Only
        // the publisher moves its decode time to the start of the stream.
        self.compress(ms, self.rate)
    }

    fn compress(&mut self, ms: u64, rate: u32) -> Result<Option<Packet>> {
        self.attempted = ms;
        if rate != self.rate {
            self.codec = encoder(rate)?;
            self.rate = rate;
        } else if ms >= self.key + 1000 || self.last.is_some_and(|last| ms >= last + 200) {
            self.codec.force_intra_frame();
        }
        let frame = self
            .codec
            .encode_at(&self.yuv, Timestamp::from_millis(ms))
            .map_err(|_| VIDEO)?;
        if frame.frame_type() == FrameType::Skip {
            return Ok(None);
        }
        let (mut sps, mut pps) = (None, None);
        let mut idr = false;
        let mut data = Vec::new();
        for i in 0..frame.num_layers() {
            let layer = frame.layer(i).ok_or(VIDEO)?;
            for j in 0..layer.nal_count() {
                let bytes = layer.nal_unit(j).ok_or(VIDEO)?;
                let nal = bytes
                    .strip_prefix(&[0, 0, 0, 1])
                    .or_else(|| bytes.strip_prefix(&[0, 0, 1]))
                    .ok_or(VIDEO)?;
                match nal.first().ok_or(VIDEO)? & 31 {
                    7 => sps = Some(nal.to_vec()),
                    8 => pps = Some(nal.to_vec()),
                    kind @ (1 | 5) => {
                        idr |= kind == 5;
                        data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                        data.extend_from_slice(nal);
                    }
                    _ => (),
                }
            }
        }
        if data.is_empty() {
            return Err(VIDEO);
        }
        let avcc = if idr {
            self.key = ms;
            let sps = sps.filter(|s| s.len() >= 4).ok_or(VIDEO)?;
            let pps = pps.ok_or(VIDEO)?;
            let mut config = vec![1, sps[1], sps[2], sps[3], 255, 225];
            config.extend_from_slice(&u16::try_from(sps.len()).map_err(|_| VIDEO)?.to_be_bytes());
            config.extend_from_slice(&sps);
            config.push(1);
            config.extend_from_slice(&u16::try_from(pps.len()).map_err(|_| VIDEO)?.to_be_bytes());
            config.extend_from_slice(&pps);
            Some(config)
        } else {
            None
        };
        self.last = Some(ms);
        Ok(Some(Packet::Picture { data, avcc }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_then_uses_neutral_picture_and_returns_at_a_keyframe() {
        let mut encoder = Picture::new(4_000_000).unwrap();
        let frame = crate::portable::picture::Pattern::new().frame(0).unwrap();
        assert!(encoder.hold(490).unwrap().is_none());
        assert!(matches!(
            encoder.hold(512).unwrap(),
            Some(Packet::Picture { avcc: Some(_), .. })
        ));
        assert!(encoder.slate);
        // The first slate was sent at 512 ms. The next AAC packet must
        // respect the same 180 ms hold interval as later packets.
        assert!(encoder.hold(533).unwrap().is_none());
        assert!(encoder.hold(691).unwrap().is_none());
        assert!(matches!(
            encoder.encode(&frame.jpeg, 720, 4_000_000).unwrap(),
            Some(Packet::Picture { avcc: Some(_), .. })
        ));
        assert!(!encoder.slate);
        encoder.hold(910).unwrap();
        assert!(!encoder.slate);
        encoder.hold(1320).unwrap();
        assert!(encoder.slate);
    }

    #[test]
    fn raw_aac_timing_covers_every_input_sample_including_a_partial_tail() {
        for (channels, rate) in [(1, 44100), (1, 48000), (2, 44100), (2, 48000)] {
            let mut music = Music::new(Format { channels, rate }).unwrap();
            let mut time = vec![];
            let mut send = |ms, data| {
                let Packet::Sound(bytes) = data else { panic!() };
                assert!(!bytes.is_empty());
                time.push(ms);
                Ok(())
            };
            for size in [17, 512, 1600, 1968] {
                music
                    .push(&vec![0.1; size * channels as usize], &mut send)
                    .unwrap();
            }
            music.finish(send).unwrap();
            assert_eq!(
                time,
                if rate == 44100 {
                    [0, 23, 46, 69, 92, 116]
                } else {
                    [0, 21, 42, 64, 85, 106]
                }
            );
        }
    }

    #[test]
    fn rehearsal_accepts_native_44100_mono_in_stereo_aac() {
        use studio_stream::{Broadcast, Destination, Progress, Status};
        let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
        let path = take.dir.join("Stream.mp4");
        let frame = crate::portable::picture::Pattern::new().frame(0).unwrap();
        let mut picture = Picture::new(4_000_000).unwrap();
        let mut sound = Music::new(Format {
            rate: 44100,
            channels: 1,
        })
        .unwrap();
        let state = Progress::default();
        let mut stream = Broadcast::open(
            Destination::Rehearsal(path.clone()),
            Some(AacRate::Hz44100),
            state.clone(),
        )
        .unwrap();
        let samples: Vec<_> = (0..8820)
            .map(|i| (i as f32 * std::f32::consts::TAU * 440. / 44100.).sin() * 0.3)
            .collect();
        for ms in (0..2000).step_by(200) {
            let ms = ms + sound.lead_ms();
            stream
                .push(
                    ms,
                    picture.encode(&frame.jpeg, ms, 4_000_000).unwrap().unwrap(),
                )
                .unwrap();
            sound.push(&samples, |t, p| stream.push(t, p)).unwrap();
        }
        sound.finish(|t, p| stream.push(t, p)).unwrap();
        stream.finish().unwrap();
        assert!(matches!(state.read(),Status::Saved(n) if n>0));
        let data = std::fs::read(&path).unwrap();
        // AudioSampleEntry contains its 16.16 sample rate 28 bytes after the type.
        let mp4a = data.windows(4).position(|v| v == b"mp4a").unwrap();
        assert_eq!(&data[mp4a + 28..mp4a + 32], &(44100u32 << 16).to_be_bytes());
        if let Some(output) = std::env::var_os("STUDIO_RATE_CHECK") {
            let mut file = crate::create_file(std::path::Path::new(&output)).unwrap();
            std::io::Write::write_all(&mut file, &data).unwrap();
        }
        let dir = take.dir.clone();
        drop(take);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reduced_detail_keeps_channels_and_neighbouring_rows_separate() {
        let mut rgb = [150, 9, 13].repeat(1280 * 720);
        let mut scratch = vec![0; rgb.len()];
        let at = 3 * 1280 * 300;
        rgb[at + 30] = 240;
        soften::<3>(&mut rgb, &mut scratch);
        assert_eq!(&rgb[at + 30..at + 33], &[160, 9, 13]);
        assert_eq!(&rgb[at + 33..at + 36], &[160, 9, 13]);
        assert_eq!(&rgb[at - 3..at + 3], &[150, 9, 13, 150, 9, 13]);
    }

    #[test]
    fn reconnect_can_request_a_decodable_picture_between_regular_keyframes() {
        let frame = crate::portable::picture::Pattern::new().frame(0).unwrap();
        let mut encoder = Picture::new(4_000_000).unwrap();
        let mut initial = None;
        for ms in [0, 34, 67, 100] {
            if ms == 67 {
                encoder.request_keyframe();
            }
            let Packet::Picture { data, avcc } =
                encoder.encode(&frame.jpeg, ms, 4_000_000).unwrap().unwrap()
            else {
                panic!()
            };
            if matches!(ms, 0 | 67) {
                assert_eq!(data[4] & 31, 5);
                let config = avcc.unwrap();
                assert_eq!(initial.get_or_insert_with(|| config.clone()), &config);
            } else {
                assert!(avcc.is_none());
            }
        }
    }

    #[test]
    fn changing_video_budget_restarts_on_a_compatible_keyframe() {
        let frame = crate::portable::picture::Pattern::new().frame(0).unwrap();
        let mut encoder = Picture::new(4_000_000).unwrap();
        let mut first = None;
        for (n, rate) in [
            4_000_000, 3_000_000, 2_000_000, 1_250_000, 800_000, 4_000_000,
        ]
        .into_iter()
        .enumerate()
        {
            let Packet::Picture {
                data,
                avcc: Some(config),
            } = encoder
                .encode(&frame.jpeg, n as u64 * 300, rate)
                .unwrap()
                .unwrap()
            else {
                panic!()
            };
            assert_eq!(data[4] & 31, 5);
            assert_eq!(first.get_or_insert_with(|| config.clone()), &config);
        }
    }
}
