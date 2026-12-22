//! Capture and output video format profiles, pixel formats, and colour space tags.

/// Pixel buffer representation used across native capture and portable pipelines.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    Bgra = 0,
    Nv12 = 1,
    P010 = 2,
    Yuyv = 3,
    Uyvy = 4,
    Mjpeg = 5,
}

impl PixelFormat {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Bgra => "BGRA",
            Self::Nv12 => "NV12",
            Self::P010 => "P010 (10-bit)",
            Self::Yuyv => "YUYV",
            Self::Uyvy => "UYVY",
            Self::Mjpeg => "MJPEG",
        }
    }

    pub const fn is_10bit(self) -> bool {
        matches!(self, Self::P010)
    }

    pub const fn is_yuv(self) -> bool {
        !matches!(self, Self::Bgra)
    }

    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Bgra),
            1 => Some(Self::Nv12),
            2 => Some(Self::P010),
            3 => Some(Self::Yuyv),
            4 => Some(Self::Uyvy),
            5 => Some(Self::Mjpeg),
            _ => None,
        }
    }

    /// Raw frame size in bytes when uncompressed, or upper-bound decoded/coded size for MJPEG.
    pub const fn buffer_bytes(self, width: u32, height: u32) -> usize {
        let pixels = (width as usize) * (height as usize);
        match self {
            Self::Bgra | Self::P010 => {
                pixels * 3
                    + if matches!(self, Self::Bgra) {
                        pixels
                    } else {
                        0
                    }
            }
            Self::Nv12 => pixels * 3 / 2,
            Self::Yuyv | Self::Uyvy => pixels * 2,
            // MJPEG is variable size; reserve generous 4:2:2 upper bound (clamped by callers).
            Self::Mjpeg => pixels * 2,
        }
    }
}

/// Explicit colour primaries, transfer function, and YCbCr matrix tag.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum ColourSpace {
    #[default]
    Rec709 = 0,
    Rec2020Hlg = 1,
    Rec2020Pq = 2,
}

impl ColourSpace {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rec709 => "Rec.709 (SDR)",
            Self::Rec2020Hlg => "Rec.2020 HLG (HDR)",
            Self::Rec2020Pq => "Rec.2020 PQ (HDR)",
        }
    }

    pub const fn is_hdr(self) -> bool {
        !matches!(self, Self::Rec709)
    }
}

/// Dynamic video profile passed across Rust and native C/Objective-C capture pipelines.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VideoProfile {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub pixel_format: PixelFormat,
    pub colour: ColourSpace,
}

impl VideoProfile {
    pub const HD720P30: Self = Self {
        width: 1280,
        height: 720,
        fps_num: 30,
        fps_den: 1,
        pixel_format: PixelFormat::Nv12,
        colour: ColourSpace::Rec709,
    };

    pub const HD720P30_BGRA: Self = Self {
        width: 1280,
        height: 720,
        fps_num: 30,
        fps_den: 1,
        pixel_format: PixelFormat::Bgra,
        colour: ColourSpace::Rec709,
    };

    pub const HD720P60: Self = Self {
        width: 1280,
        height: 720,
        fps_num: 60,
        fps_den: 1,
        pixel_format: PixelFormat::Nv12,
        colour: ColourSpace::Rec709,
    };

    pub const FHD1080P30: Self = Self {
        width: 1920,
        height: 1080,
        fps_num: 30,
        fps_den: 1,
        pixel_format: PixelFormat::Nv12,
        colour: ColourSpace::Rec709,
    };

    pub const FHD1080P60: Self = Self {
        width: 1920,
        height: 1080,
        fps_num: 60,
        fps_den: 1,
        pixel_format: PixelFormat::Nv12,
        colour: ColourSpace::Rec709,
    };

    pub const UHD4K30: Self = Self {
        width: 3840,
        height: 2160,
        fps_num: 30,
        fps_den: 1,
        pixel_format: PixelFormat::Nv12,
        colour: ColourSpace::Rec709,
    };

    pub const UHD4K60: Self = Self {
        width: 3840,
        height: 2160,
        fps_num: 60,
        fps_den: 1,
        pixel_format: PixelFormat::Nv12,
        colour: ColourSpace::Rec709,
    };

    pub const UHD4K60_HDR_HLG: Self = Self {
        width: 3840,
        height: 2160,
        fps_num: 60,
        fps_den: 1,
        pixel_format: PixelFormat::P010,
        colour: ColourSpace::Rec2020Hlg,
    };

    pub const UHD4K60_HDR_PQ: Self = Self {
        width: 3840,
        height: 2160,
        fps_num: 60,
        fps_den: 1,
        pixel_format: PixelFormat::P010,
        colour: ColourSpace::Rec2020Pq,
    };

    pub const DCI4K60: Self = Self {
        width: 4096,
        height: 2160,
        fps_num: 60,
        fps_den: 1,
        pixel_format: PixelFormat::Nv12,
        colour: ColourSpace::Rec709,
    };

    pub const PRESETS: &'static [(&'static str, Self)] = &[
        ("720p · 30 fps (NV12 SDR)", Self::HD720P30),
        ("720p · 60 fps (NV12 SDR)", Self::HD720P60),
        ("1080p · 30 fps (NV12 SDR)", Self::FHD1080P30),
        ("1080p · 60 fps (NV12 SDR)", Self::FHD1080P60),
        ("4K UHD · 30 fps (NV12 SDR)", Self::UHD4K30),
        ("4K UHD · 60 fps (NV12 SDR)", Self::UHD4K60),
        ("4K UHD · 60 fps (10-bit HLG)", Self::UHD4K60_HDR_HLG),
        ("4K UHD · 60 fps (10-bit PQ)", Self::UHD4K60_HDR_PQ),
        ("DCI 4K · 60 fps (NV12 SDR)", Self::DCI4K60),
    ];

    pub fn validate(&self) -> Result<(), &'static str> {
        if !(640..=7680).contains(&self.width)
            || !(360..=4320).contains(&self.height)
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
        {
            return Err("Video dimensions must be even and between 640x360 and 7680x4320.");
        }
        if self.fps_num == 0 || self.fps_den == 0 {
            return Err("Frame rate must be positive.");
        }
        let fps = self.fps();
        if !fps.is_finite() || !(1.0..=120.0).contains(&fps) {
            return Err("Frame rate must be between 1 and 120 fps.");
        }
        if self.colour != ColourSpace::Rec709 && self.pixel_format != PixelFormat::P010 {
            return Err("Rec.2020 HDR profiles require 10-bit P010 pixel format.");
        }
        Ok(())
    }

    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn fps(&self) -> f64 {
        f64::from(self.fps_num) / f64::from(self.fps_den.max(1))
    }

    pub fn frame_duration_ns(&self) -> u64 {
        (u64::from(self.fps_den.max(1)) * 1_000_000_000) / u64::from(self.fps_num.max(1))
    }

    pub const fn is_hdr(&self) -> bool {
        self.colour.is_hdr() || self.pixel_format.is_10bit()
    }

    pub fn default_bitrate_bps(&self) -> u32 {
        let pixels = u64::from(self.width) * u64::from(self.height);
        let fps = self.fps();
        if pixels <= 1280 * 720 {
            if fps > 35.0 { 6_000_000 } else { 4_000_000 }
        } else if pixels <= 1920 * 1080 {
            if fps > 35.0 { 12_000_000 } else { 8_000_000 }
        } else if fps > 35.0 {
            35_000_000
        } else {
            20_000_000
        }
    }

    pub fn label(&self) -> String {
        for (name, preset) in Self::PRESETS {
            if preset == self {
                return (*name).to_owned();
            }
        }
        let fps = if self.fps_den == 1 {
            format!("{}", self.fps_num)
        } else {
            format!("{:.2}", self.fps())
        };
        format!(
            "{}x{} · {fps} fps ({}, {})",
            self.width,
            self.height,
            self.pixel_format.name(),
            self.colour.name()
        )
    }
}

impl Default for VideoProfile {
    fn default() -> Self {
        Self::HD720P30
    }
}

/// Supported local archive codecs on macOS (VideoToolbox hardware/Media Engine)
/// and portable targets.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum ArchiveCodec {
    #[default]
    H264 = 0,
    Hevc = 1,
    Hevc10 = 2,
    ProRes422Proxy = 3,
    ProRes422Lt = 4,
    ProRes422 = 5,
}

impl ArchiveCodec {
    pub const ALL: &'static [Self] = &[
        Self::H264,
        Self::Hevc,
        Self::Hevc10,
        Self::ProRes422Proxy,
        Self::ProRes422Lt,
        Self::ProRes422,
    ];

    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::H264),
            1 => Some(Self::Hevc),
            2 => Some(Self::Hevc10),
            3 => Some(Self::ProRes422Proxy),
            4 => Some(Self::ProRes422Lt),
            5 => Some(Self::ProRes422),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC (8-bit)",
            Self::Hevc10 => "HEVC (10-bit)",
            Self::ProRes422Proxy => "ProRes 422 Proxy",
            Self::ProRes422Lt => "ProRes 422 LT",
            Self::ProRes422 => "ProRes 422",
        }
    }

    pub const fn extension(self) -> &'static str {
        if self.is_prores() { "mov" } else { "mp4" }
    }

    pub const fn is_prores(self) -> bool {
        matches!(
            self,
            Self::ProRes422Proxy | Self::ProRes422Lt | Self::ProRes422
        )
    }

    pub const fn is_10bit(self) -> bool {
        matches!(
            self,
            Self::Hevc10 | Self::ProRes422Proxy | Self::ProRes422Lt | Self::ProRes422
        )
    }

    pub fn default_bitrate_bps(self, profile: VideoProfile) -> u32 {
        let pixels = f64::from(profile.width) * f64::from(profile.height);
        let scale = (pixels * profile.fps()) / (1920.0 * 1080.0 * 30.0);
        match self {
            Self::H264 | Self::Hevc | Self::Hevc10 => profile.default_bitrate_bps(),
            Self::ProRes422Proxy => (45_000_000.0 * scale)
                .round()
                .clamp(15_000_000.0, 400_000_000.0) as u32,
            Self::ProRes422Lt => (102_000_000.0 * scale)
                .round()
                .clamp(35_000_000.0, 900_000_000.0) as u32,
            Self::ProRes422 => (147_000_000.0 * scale)
                .round()
                .clamp(50_000_000.0, 1_200_000_000.0) as u32,
        }
    }
}

/// 3.5 GiB per video part stays safe on FAT32 SD cards and limits crash exposure.
pub const DEFAULT_VIDEO_PART_MAX_BYTES: u64 = 3_500 * 1024 * 1024;

/// Decoupled local archive & stream output configuration passed across the ABI.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RecordConfig {
    pub codec: ArchiveCodec,
    pub bitrate_bps: u32,
    pub part_max_bytes: u64,
    pub stream_profile: VideoProfile,
    pub stream_preset: u32,
    pub stream_codec: u32,
    pub stream_audio_bitrate_bps: u32,
    pub av_sync_offset_ms: i32,
}

impl RecordConfig {
    pub const fn for_profile(profile: VideoProfile) -> Self {
        let codec = if profile.colour.is_hdr() || profile.pixel_format.is_10bit() {
            ArchiveCodec::Hevc10
        } else {
            ArchiveCodec::H264
        };
        let stream_profile = if profile.width <= 1920
            && !profile.colour.is_hdr()
            && !profile.pixel_format.is_10bit()
        {
            profile
        } else {
            VideoProfile::FHD1080P30
        };
        Self {
            codec,
            bitrate_bps: 0,
            part_max_bytes: DEFAULT_VIDEO_PART_MAX_BYTES,
            stream_profile,
            stream_preset: studio_stream::StreamPreset::VenueFibre as u32,
            stream_codec: studio_stream::StreamCodec::H264 as u32,
            stream_audio_bitrate_bps: studio_stream::AacBitrate::Kbps320.bps(),
            av_sync_offset_ms: 0,
        }
    }

    pub fn preset(self) -> studio_stream::StreamPreset {
        studio_stream::StreamPreset::from_u32(self.stream_preset).unwrap_or_default()
    }

    pub fn stream_codec_pref(self) -> studio_stream::StreamCodec {
        studio_stream::StreamCodec::from_u32(self.stream_codec).unwrap_or_default()
    }

    pub fn audio_bitrate_pref(self) -> studio_stream::AacBitrate {
        studio_stream::AacBitrate::from_bps(self.stream_audio_bitrate_bps).unwrap_or_default()
    }

    pub fn set_preset(&mut self, preset: studio_stream::StreamPreset, capture: VideoProfile) {
        self.stream_preset = preset as u32;
        let max_rung = preset.max_rung();
        let cap_fps = capture.fps().round().max(1.0) as u32;
        let fps = cap_fps.min(max_rung.fps);
        let (w, h) = max_rung.fit_canvas(capture.width, capture.height);
        self.stream_profile = VideoProfile {
            width: w,
            height: h,
            fps_num: fps,
            fps_den: 1,
            pixel_format: PixelFormat::Nv12,
            colour: ColourSpace::Rec709,
        };
    }

    pub fn initial_stream_bitrate_bps(self) -> u32 {
        studio_stream::VideoBudget::for_preset(
            self.preset(),
            self.stream_profile.width,
            self.stream_profile.height,
            self.stream_profile.fps().round().max(1.0) as u32,
        )
        .ceiling_rung()
        .bitrate_bps
    }

    pub fn effective_bitrate_bps(self, profile: VideoProfile) -> u32 {
        if self.bitrate_bps > 0 {
            self.bitrate_bps
        } else {
            self.codec.default_bitrate_bps(profile)
        }
    }

    pub const fn effective_part_max_bytes(self) -> u64 {
        if self.part_max_bytes > 0 {
            self.part_max_bytes
        } else {
            DEFAULT_VIDEO_PART_MAX_BYTES
        }
    }

    pub fn validate(self, capture_profile: VideoProfile) -> Result<(), &'static str> {
        capture_profile.validate()?;
        self.stream_profile.validate()?;
        if studio_stream::StreamPreset::from_u32(self.stream_preset).is_none() {
            return Err("Invalid stream preset.");
        }
        if studio_stream::StreamCodec::from_u32(self.stream_codec).is_none() {
            return Err("Invalid stream codec.");
        }
        if studio_stream::AacBitrate::from_bps(self.stream_audio_bitrate_bps).is_none() {
            return Err("Unsupported stream AAC bitrate.");
        }
        if capture_profile.is_hdr() && matches!(self.codec, ArchiveCodec::H264 | ArchiveCodec::Hevc)
        {
            return Err("HDR 10-bit capture requires HEVC (10-bit) or ProRes.");
        }
        if self.part_max_bytes != 0 && self.part_max_bytes < 512 * 1024 {
            return Err("Video part size limit must be at least 512 KiB.");
        }
        if !(-500..=500).contains(&self.av_sync_offset_ms) {
            return Err("A/V sync offset must be between -500 and +500 ms.");
        }
        Ok(())
    }
}

impl Default for RecordConfig {
    fn default() -> Self {
        Self::for_profile(VideoProfile::default())
    }
}

const _: () = assert!(std::mem::size_of::<VideoProfile>() == 24);
const _: () = assert!(std::mem::size_of::<RecordConfig>() == 56);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_abi_and_validation_enforced() {
        assert_eq!(std::mem::size_of::<VideoProfile>(), 24);
        for (_, preset) in VideoProfile::PRESETS {
            assert!(preset.validate().is_ok(), "Invalid preset {:?}", preset);
        }
        assert!(VideoProfile::HD720P30_BGRA.validate().is_ok());

        // DCI 4K and 8K bounds
        let uhd8k = VideoProfile {
            width: 7680,
            height: 4320,
            fps_num: 30,
            fps_den: 1,
            pixel_format: PixelFormat::Nv12,
            colour: ColourSpace::Rec709,
        };
        assert!(uhd8k.validate().is_ok());

        // Reject odd dimensions
        assert!(
            VideoProfile {
                width: 1281,
                ..VideoProfile::HD720P30
            }
            .validate()
            .is_err()
        );
        assert!(
            VideoProfile {
                height: 721,
                ..VideoProfile::HD720P30
            }
            .validate()
            .is_err()
        );

        // Reject zero denominator or out-of-range dimensions/fps
        assert!(
            VideoProfile {
                fps_den: 0,
                ..VideoProfile::HD720P30
            }
            .validate()
            .is_err()
        );
        assert!(
            VideoProfile {
                fps_num: 121,
                ..VideoProfile::HD720P30
            }
            .validate()
            .is_err()
        );
        assert!(
            VideoProfile {
                width: 320,
                height: 180,
                ..VideoProfile::HD720P30
            }
            .validate()
            .is_err()
        );

        // Reject HDR with 8-bit format
        assert!(
            VideoProfile {
                colour: ColourSpace::Rec2020Hlg,
                pixel_format: PixelFormat::Nv12,
                ..VideoProfile::UHD4K60
            }
            .validate()
            .is_err()
        );
        assert!(
            VideoProfile {
                colour: ColourSpace::Rec2020Pq,
                pixel_format: PixelFormat::Yuyv,
                ..VideoProfile::UHD4K60
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn default_bitrates_scale_cleanly_from_720p_to_4k60() {
        assert_eq!(VideoProfile::HD720P30.default_bitrate_bps(), 4_000_000);
        assert_eq!(VideoProfile::HD720P60.default_bitrate_bps(), 6_000_000);
        assert_eq!(VideoProfile::FHD1080P30.default_bitrate_bps(), 8_000_000);
        assert_eq!(VideoProfile::FHD1080P60.default_bitrate_bps(), 12_000_000);
        assert_eq!(VideoProfile::UHD4K30.default_bitrate_bps(), 20_000_000);
        assert_eq!(VideoProfile::UHD4K60.default_bitrate_bps(), 35_000_000);
        assert_eq!(
            VideoProfile::UHD4K60_HDR_HLG.default_bitrate_bps(),
            35_000_000
        );
        assert_eq!(VideoProfile::DCI4K60.default_bitrate_bps(), 35_000_000);
    }

    #[test]
    fn record_config_abi_validation_and_codec_extensions() {
        assert_eq!(std::mem::size_of::<RecordConfig>(), 56);
        for codec in ArchiveCodec::ALL {
            assert_eq!(
                codec.extension(),
                if codec.is_prores() { "mov" } else { "mp4" }
            );
            assert!(codec.default_bitrate_bps(VideoProfile::UHD4K60) >= 35_000_000);
        }
        let hdr_cfg = RecordConfig::for_profile(VideoProfile::UHD4K60_HDR_HLG);
        assert_eq!(hdr_cfg.codec, ArchiveCodec::Hevc10);
        assert_eq!(hdr_cfg.stream_profile, VideoProfile::FHD1080P30);
        assert!(hdr_cfg.validate(VideoProfile::UHD4K60_HDR_HLG).is_ok());

        let mut stadium_cfg = RecordConfig::for_profile(VideoProfile::UHD4K60);
        stadium_cfg.set_preset(
            studio_stream::StreamPreset::StadiumMaster,
            VideoProfile::UHD4K60,
        );
        assert_eq!(stadium_cfg.stream_profile.dimensions(), (3840, 2160));
        assert_eq!(stadium_cfg.initial_stream_bitrate_bps(), 25_000_000);
        stadium_cfg.set_preset(studio_stream::StreamPreset::Pub4G, VideoProfile::UHD4K60);
        assert_eq!(stadium_cfg.stream_profile.dimensions(), (1280, 720));
        assert_eq!(stadium_cfg.initial_stream_bitrate_bps(), 2_000_000);

        assert!(
            RecordConfig {
                stream_audio_bitrate_bps: 128_000,
                ..hdr_cfg
            }
            .validate(VideoProfile::UHD4K60_HDR_HLG)
            .is_err()
        );
        assert!(
            RecordConfig {
                codec: ArchiveCodec::H264,
                ..hdr_cfg
            }
            .validate(VideoProfile::UHD4K60_HDR_HLG)
            .is_err()
        );
        assert!(
            RecordConfig {
                part_max_bytes: 1024,
                ..RecordConfig::default()
            }
            .validate(VideoProfile::HD720P30)
            .is_err()
        );
    }
}
