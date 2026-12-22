//! The stream is the only lossy audio path. Sample counts, including the
//! partial last frame, come from the same clock as the independent WAV.
use super::hw_backend::HwEncoder;
use crate::{
    ColourSpace, PixelFormat, RecordConfig, VideoProfile, convert,
    hw::{EncodeConfig, HwBackend},
};
use fdk_aac_rs::encoder::{Aot, Bitrate, ChannelMode, Encoder as Aac, Transport};
use openh264::{
    OpenH264API, Timestamp,
    encoder::FrameType,
    encoder::{
        BitRate, Complexity, Encoder, EncoderConfig, FrameRate, Level, Profile, RateControlMode,
    },
    formats::{RgbSliceU8, YUVBuffer, YUVSource},
};
use studio_audio::Format;
use studio_stream::{AacRate, Packet, QualityRung, Result, StreamCodec};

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
    #[cfg(test)]
    pub fn new(format: Format) -> Result<Self> {
        Self::new_with_bitrate(format, 320_000)
    }

    pub fn new_with_bitrate(Format { rate, channels }: Format, bitrate_bps: u32) -> Result<Self> {
        let config = AacRate::from_hz(rate)?.config();
        let bps = if bitrate_bps == 192_000 {
            192_000
        } else {
            320_000
        };
        let mut codec = Aac::builder()
            .aot(Aot::AacLc)
            .sample_rate(rate)
            .channel_mode(ChannelMode::Stereo)
            .bitrate(Bitrate::Cbr(bps))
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

struct I420Plane {
    data: Vec<u8>,
    width: usize,
    height: usize,
}

impl I420Plane {
    fn new(width: u32, height: u32) -> Self {
        let w = width as usize;
        let h = height as usize;
        Self {
            data: vec![0; (w * h * 3) / 2],
            width: w,
            height: h,
        }
    }

    fn write_frame(&mut self, frame: &super::Frame, profile: VideoProfile) -> bool {
        let y_len = self.width * self.height;
        let c_len = y_len / 4;
        let (y_dst, uv_dst) = self.data.split_at_mut(y_len);
        let (u_dst, v_dst) = uv_dst.split_at_mut(c_len);
        convert::frame_to_i420(
            &frame.data,
            frame.width,
            frame.height,
            frame.pixel_format,
            profile.colour,
            y_dst,
            u_dst,
            v_dst,
        )
    }
}

impl YUVSource for I420Plane {
    fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.width, self.width / 2, self.width / 2)
    }
    fn y(&self) -> &[u8] {
        &self.data[..self.width * self.height]
    }
    fn u(&self) -> &[u8] {
        let y = self.width * self.height;
        &self.data[y..y + y / 4]
    }
    fn v(&self) -> &[u8] {
        let y = self.width * self.height;
        &self.data[y + y / 4..]
    }
}

enum PictureImpl {
    Hw(HwEncoder),
    Sw(Box<Encoder>),
}

pub(super) struct Picture {
    inner: PictureImpl,
    backend: HwBackend,
    codec: StreamCodec,
    profile: VideoProfile,
    sw_profile: VideoProfile,
    rate: u32,
    key: u64,
    last: Option<u64>,
    attempted: u64,
    fresh: Option<u64>,
    slate: bool,
    force_keyframe: bool,
    yuv: YUVBuffer,
    i420: I420Plane,
    last_hw_planes: Vec<u8>,
    scratch: Vec<u8>,
}

pub(super) fn frame_to_hw_planes(
    frame: &super::Frame,
    dst_w: u32,
    dst_h: u32,
    is_10bit: bool,
    colour: ColourSpace,
) -> Option<Vec<u8>> {
    if frame.pixel_format == PixelFormat::Mjpeg {
        let raw = super::picture::rgb_sized(&frame.data, (frame.width, frame.height))?;
        let scaled = ((frame.width, frame.height) != (dst_w, dst_h))
            .then(|| convert::scale_rgb24(&raw, frame.width, frame.height, dst_w, dst_h));
        let rgb = scaled.as_deref().unwrap_or(&raw);
        return Some(if is_10bit {
            convert::rgb24_to_p010(rgb, dst_w, dst_h, colour)
        } else {
            convert::rgb24_to_nv12(rgb, dst_w, dst_h, colour)
        });
    }
    if is_10bit {
        convert::frame_to_p010(
            &frame.data,
            frame.width,
            frame.height,
            frame.pixel_format,
            colour,
            dst_w,
            dst_h,
            colour,
        )
    } else {
        convert::frame_to_nv12(
            &frame.data,
            frame.width,
            frame.height,
            frame.pixel_format,
            colour,
            dst_w,
            dst_h,
            colour,
        )
    }
}

pub(super) fn open_archive_encoder(
    profile: VideoProfile,
    config: RecordConfig,
) -> Option<HwEncoder> {
    if config.codec.is_prores() {
        return None;
    }
    let codec = match config.codec {
        crate::ArchiveCodec::H264 => StreamCodec::H264,
        crate::ArchiveCodec::Hevc | crate::ArchiveCodec::Hevc10 => StreamCodec::Hevc,
        _ => return None,
    };
    HwEncoder::open(EncodeConfig {
        width: profile.width,
        height: profile.height,
        fps_num: profile.fps_num,
        fps_den: profile.fps_den,
        bitrate_bps: config.effective_bitrate_bps(profile),
        codec,
        is_10bit: config.codec.is_10bit(),
        colour: profile.colour,
    })
}

fn software_stream_profile(profile: VideoProfile, rate: u32) -> VideoProfile {
    if profile.width <= 1920 && profile.height <= 1080 {
        return VideoProfile {
            fps_num: profile.fps_num.min(30 * profile.fps_den.max(1)),
            ..profile
        };
    }
    let (w, h) = QualityRung {
        width: 1920,
        height: 1080,
        fps: 30,
        bitrate_bps: rate,
    }
    .fit_canvas(profile.width, profile.height);
    VideoProfile {
        width: w,
        height: h,
        fps_num: 30,
        fps_den: 1,
        pixel_format: PixelFormat::Nv12,
        colour: ColourSpace::Rec709,
    }
}

// Separable box filter. Use constant tap counts and contiguous reads in
// both passes. Leave the narrow border intact and reuse one scratch image.
fn soften<const N: usize>(rgb: &mut [u8], scratch: &mut [u8], width: usize) {
    let row = width * 3;
    let radius = N / 2;
    for (src, dst) in rgb.chunks_exact(row).zip(scratch.chunks_exact_mut(row)) {
        let border = 3 * radius;
        if row <= 2 * border {
            continue;
        }
        dst[..border].copy_from_slice(&src[..border]);
        dst[row - border..].copy_from_slice(&src[row - border..]);
        for (x, out) in dst[border..row - border].iter_mut().enumerate() {
            let mut sum = radius as u16;
            for tap in 0..N {
                sum += u16::from(src[x + tap * 3]);
            }
            *out = (sum / N as u16) as u8;
        }
    }
    let border = radius * row;
    if rgb.len() <= 2 * border {
        return;
    }
    let end = rgb.len() - border;
    for (i, out) in rgb[border..end].iter_mut().enumerate() {
        let mut sum = radius as u16;
        for tap in 0..N {
            sum += u16::from(scratch[i + tap * row]);
        }
        *out = (sum / N as u16) as u8;
    }
}

fn level_for_profile(profile: VideoProfile) -> Level {
    let pixels = u64::from(profile.width) * u64::from(profile.height);
    let fps = profile.fps();
    if pixels <= 1280 * 720 && fps <= 35.0 {
        Level::Level_3_1
    } else if pixels <= 1920 * 1080 && fps <= 35.0 {
        Level::Level_4_1
    } else if pixels <= 1920 * 1080 {
        Level::Level_4_2
    } else if fps <= 35.0 {
        Level::Level_5_1
    } else {
        Level::Level_5_2
    }
}

fn encoder(rate: u32, profile: VideoProfile) -> Result<Encoder> {
    // A new rate starts with an IDR. Keep the decoder configuration stable.
    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(rate))
        .max_frame_rate(FrameRate::from_hz(profile.fps() as f32))
        .rate_control_mode(RateControlMode::Bitrate)
        .profile(Profile::Baseline)
        .level(level_for_profile(profile))
        .complexity(Complexity::Low)
        .num_threads(1)
        .skip_frames(true);
    Encoder::with_api_config(OpenH264API::from_source(), config).map_err(|_| VIDEO)
}

impl Picture {
    #[cfg(test)]
    pub fn new(rate: u32, profile: VideoProfile) -> Result<Self> {
        Self::new_with_codec(rate, profile, StreamCodec::H264)
    }

    pub fn new_with_codec(
        rate: u32,
        profile: VideoProfile,
        stream_codec: StreamCodec,
    ) -> Result<Self> {
        let sw_profile = software_stream_profile(profile, rate);
        let hw_cfg = EncodeConfig {
            width: profile.width,
            height: profile.height,
            fps_num: profile.fps_num,
            fps_den: profile.fps_den,
            bitrate_bps: rate,
            codec: stream_codec,
            is_10bit: profile.pixel_format.is_10bit() && stream_codec == StreamCodec::Hevc,
            colour: profile.colour,
        };
        let (inner, backend, codec) = match HwEncoder::open(hw_cfg) {
            Some(hw) => {
                let backend = hw.backend();
                (PictureImpl::Hw(hw), backend, stream_codec)
            }
            None => (
                PictureImpl::Sw(Box::new(encoder(rate, sw_profile)?)),
                HwBackend::SoftwareOpenH264,
                StreamCodec::H264,
            ),
        };
        Ok(Self {
            inner,
            backend,
            codec,
            profile,
            sw_profile,
            rate,
            key: 0,
            last: None,
            attempted: 0,
            fresh: None,
            slate: false,
            force_keyframe: true,
            yuv: YUVBuffer::new(sw_profile.width as usize, sw_profile.height as usize),
            i420: I420Plane::new(sw_profile.width, sw_profile.height),
            last_hw_planes: Vec::new(),
            scratch: Vec::new(),
        })
    }

    pub fn is_hardware(&self) -> bool {
        self.backend.is_hardware()
    }

    pub const fn codec(&self) -> StreamCodec {
        self.codec
    }

    pub fn switch_to_h264(&mut self, rate: u32) -> Result<()> {
        if self.codec == StreamCodec::H264 {
            return Ok(());
        }
        let hw_cfg = EncodeConfig {
            width: self.profile.width,
            height: self.profile.height,
            fps_num: self.profile.fps_num,
            fps_den: self.profile.fps_den,
            bitrate_bps: rate,
            codec: StreamCodec::H264,
            is_10bit: false,
            colour: ColourSpace::Rec709,
        };
        match HwEncoder::open(hw_cfg) {
            Some(hw) => {
                self.backend = hw.backend();
                self.inner = PictureImpl::Hw(hw);
            }
            None => {
                self.backend = HwBackend::SoftwareOpenH264;
                self.inner = PictureImpl::Sw(Box::new(encoder(rate, self.sw_profile)?));
            }
        }
        self.codec = StreamCodec::H264;
        self.rate = rate;
        self.slate = false;
        self.force_keyframe = true;
        Ok(())
    }

    pub fn request_keyframe(&mut self) {
        self.force_keyframe = true;
        if let PictureImpl::Sw(enc) = &mut self.inner {
            enc.force_intra_frame();
        }
    }

    fn apply_soften(&mut self, rgb: &mut [u8], rate: u32) {
        let base = self.sw_profile.default_bitrate_bps();
        if rate >= base {
            return;
        }
        self.scratch.resize(rgb.len(), 0);
        let w = self.sw_profile.width as usize;
        let scaled = u64::from(rate) * 4_000_000 / u64::from(base.max(1));
        match scaled {
            3_000_000.. => soften::<3>(rgb, &mut self.scratch, w),
            2_000_000.. => soften::<5>(rgb, &mut self.scratch, w),
            1_250_000.. => soften::<7>(rgb, &mut self.scratch, w),
            _ => soften::<9>(rgb, &mut self.scratch, w),
        }
    }

    pub fn encode(&mut self, frame: &super::Frame, ms: u64, rate: u32) -> Result<Option<Packet>> {
        if rate <= 500_000 && self.last.is_some_and(|t| ms.saturating_sub(t) < 62) {
            return Ok(None);
        }
        if matches!(self.inner, PictureImpl::Hw(_)) {
            let planes = frame_to_hw_planes(
                frame,
                self.profile.width,
                self.profile.height,
                self.profile.pixel_format.is_10bit() && self.codec == StreamCodec::Hevc,
                self.profile.colour,
            )
            .ok_or(VIDEO)?;
            self.last_hw_planes = planes;
            if self.slate {
                self.request_keyframe();
            }
            self.slate = false;
            self.fresh = Some(ms);
            return self.compress(ms, rate, false);
        }

        let w = self.sw_profile.width;
        let h = self.sw_profile.height;
        let base = self.sw_profile.default_bitrate_bps();
        let use_i420 = frame.pixel_format != PixelFormat::Mjpeg
            && frame.width == w
            && frame.height == h
            && rate >= base;

        if use_i420 {
            if !self.i420.write_frame(frame, self.sw_profile) {
                return Err(VIDEO);
            }
        } else if rate <= 500_000 && (w > 640 || h > 360) {
            let small_w = w.min(640) & !1;
            let small_h = h.min(360) & !1;
            let small = if frame.pixel_format == PixelFormat::Mjpeg {
                let raw = super::picture::rgb_sized(&frame.data, (frame.width, frame.height))
                    .ok_or(VIDEO)?;
                convert::scale_rgb24(&raw, frame.width, frame.height, small_w, small_h)
            } else {
                let rgba = convert::frame_to_rgba_preview(
                    &frame.data,
                    frame.width,
                    frame.height,
                    frame.pixel_format,
                    self.sw_profile.colour,
                    small_w,
                    small_h,
                )
                .ok_or(VIDEO)?;
                rgba.chunks_exact(4)
                    .flat_map(|p| [p[0], p[1], p[2]])
                    .collect()
            };
            let rgb = convert::scale_rgb24(&small, small_w, small_h, w, h);
            self.yuv
                .read_rgb8(RgbSliceU8::new(&rgb, (w as usize, h as usize)));
        } else {
            let mut rgb = if frame.pixel_format == PixelFormat::Mjpeg {
                let raw = super::picture::rgb_sized(&frame.data, (frame.width, frame.height))
                    .ok_or(VIDEO)?;
                if (frame.width, frame.height) == (w, h) {
                    raw
                } else {
                    convert::scale_rgb24(&raw, frame.width, frame.height, w, h)
                }
            } else {
                let rgba = convert::frame_to_rgba_preview(
                    &frame.data,
                    frame.width,
                    frame.height,
                    frame.pixel_format,
                    self.sw_profile.colour,
                    w,
                    h,
                )
                .ok_or(VIDEO)?;
                rgba.chunks_exact(4)
                    .flat_map(|p| [p[0], p[1], p[2]])
                    .collect()
            };
            self.apply_soften(&mut rgb, rate);
            self.yuv
                .read_rgb8(RgbSliceU8::new(&rgb, (w as usize, h as usize)));
        }

        if self.slate {
            self.request_keyframe();
        }
        self.slate = false;
        self.fresh = Some(ms);
        self.compress(ms, rate, use_i420)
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
            if matches!(self.inner, PictureImpl::Hw(_)) {
                let rgb =
                    vec![22u8; (self.profile.width as usize) * (self.profile.height as usize) * 3];
                self.last_hw_planes =
                    if self.profile.pixel_format.is_10bit() && self.codec == StreamCodec::Hevc {
                        convert::rgb24_to_p010(
                            &rgb,
                            self.profile.width,
                            self.profile.height,
                            self.profile.colour,
                        )
                    } else {
                        convert::rgb24_to_nv12(
                            &rgb,
                            self.profile.width,
                            self.profile.height,
                            self.profile.colour,
                        )
                    };
            } else {
                let w = self.sw_profile.width as usize;
                let h = self.sw_profile.height as usize;
                let pixels = vec![22; w * h * 3];
                self.yuv.read_rgb8(RgbSliceU8::new(&pixels, (w, h)));
            }
            self.request_keyframe();
            self.slate = true;
        }
        if matches!(self.inner, PictureImpl::Hw(_)) && self.last_hw_planes.is_empty() {
            return Ok(None);
        }
        // Even the first slate is presented at this AAC timestamp. Only
        // the publisher moves its decode time to the start of the stream.
        self.compress(ms, self.rate, false)
    }

    fn compress(&mut self, ms: u64, rate: u32, use_i420: bool) -> Result<Option<Packet>> {
        self.attempted = ms;
        let periodic_key = ms >= self.key + 1000 || self.last.is_some_and(|last| ms >= last + 200);
        let force_key =
            std::mem::take(&mut self.force_keyframe) || periodic_key || self.last.is_none();
        match &mut self.inner {
            PictureImpl::Hw(hw) => {
                self.rate = rate;
                let packet = hw.encode(&self.last_hw_planes, ms, force_key, rate)?;
                if let Some(pkt) = packet {
                    if pkt.is_keyframe() {
                        self.key = ms;
                    }
                    self.last = Some(ms);
                    return Ok(Some(pkt));
                }
                Ok(None)
            }
            PictureImpl::Sw(enc) => {
                if rate != self.rate {
                    **enc = encoder(rate, self.sw_profile)?;
                    self.rate = rate;
                } else if force_key {
                    enc.force_intra_frame();
                }
                let encoded = if use_i420 {
                    enc.encode_at(&self.i420, Timestamp::from_millis(ms))
                } else {
                    enc.encode_at(&self.yuv, Timestamp::from_millis(ms))
                };
                let frame = encoded.map_err(|_| VIDEO)?;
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
                    config.extend_from_slice(
                        &u16::try_from(sps.len()).map_err(|_| VIDEO)?.to_be_bytes(),
                    );
                    config.extend_from_slice(&sps);
                    config.push(1);
                    config.extend_from_slice(
                        &u16::try_from(pps.len()).map_err(|_| VIDEO)?.to_be_bytes(),
                    );
                    config.extend_from_slice(&pps);
                    Some(config)
                } else {
                    None
                };
                self.last = Some(ms);
                Ok(Some(Packet::Picture { data, avcc }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_then_uses_neutral_picture_and_returns_at_a_keyframe() {
        let mut encoder = Picture::new(
            4_000_000,
            VideoProfile {
                pixel_format: PixelFormat::Mjpeg,
                ..VideoProfile::HD720P30
            },
        )
        .unwrap();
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
            encoder.encode(&frame, 720, 4_000_000).unwrap(),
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
        let mut picture = Picture::new(
            4_000_000,
            VideoProfile {
                pixel_format: PixelFormat::Mjpeg,
                ..VideoProfile::HD720P30
            },
        )
        .unwrap();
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
                .push(ms, picture.encode(&frame, ms, 4_000_000).unwrap().unwrap())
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
        soften::<3>(&mut rgb, &mut scratch, 1280);
        assert_eq!(&rgb[at + 30..at + 33], &[160, 9, 13]);
        assert_eq!(&rgb[at + 33..at + 36], &[160, 9, 13]);
        assert_eq!(&rgb[at - 3..at + 3], &[150, 9, 13, 150, 9, 13]);
    }

    #[test]
    fn reconnect_can_request_a_decodable_picture_between_regular_keyframes() {
        let frame = crate::portable::picture::Pattern::new().frame(0).unwrap();
        let mut encoder = Picture::new(
            4_000_000,
            VideoProfile {
                pixel_format: PixelFormat::Mjpeg,
                ..VideoProfile::HD720P30
            },
        )
        .unwrap();
        let mut initial = None;
        for ms in [0, 34, 67, 100] {
            if ms == 67 {
                encoder.request_keyframe();
            }
            let Packet::Picture { data, avcc } =
                encoder.encode(&frame, ms, 4_000_000).unwrap().unwrap()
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
        let mut encoder = Picture::new(
            4_000_000,
            VideoProfile {
                pixel_format: PixelFormat::Mjpeg,
                ..VideoProfile::HD720P30
            },
        )
        .unwrap();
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
                .encode(&frame, n as u64 * 300, rate)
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
