//! Reduce the stream picture first. The movie and music encoders do not
//! consume these targets. Use media time so a burst of callbacks cannot
//! count as seconds of good network conditions.

/// One adaptive bitrate ladder step for stream downscaling from 4K60 down to
/// severe 4G links.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QualityRung {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
}

impl QualityRung {
    /// Scale a source canvas to fit within this rung while preserving even
    /// dimensions and avoiding any upscaling.
    pub fn fit_canvas(self, src_w: u32, src_h: u32) -> (u32, u32) {
        if src_w == 0 || src_h == 0 {
            return (self.width, self.height);
        }
        if src_w <= self.width && src_h <= self.height {
            return (src_w & !1, src_h & !1);
        }
        let target_w = ((u64::from(src_w) * u64::from(self.height)) / u64::from(src_h))
            .min(u64::from(self.width));
        let target_h = (target_w * u64::from(src_h)) / u64::from(src_w);
        let w = ((target_w as u32) & !1).max(240).min(src_w & !1);
        let h = ((target_h as u32) & !1).max(136).min(src_h & !1);
        (w, h)
    }
}

/// Ordered ladder from 4K60 stadium fibre down to 360p15 at ~400 kb/s before
/// triggering the 12-second audio-only rescue. Frame rates use power-of-two
/// factors (60 -> 30 -> 15) so frame decimation stays jitter-free.
pub const LADDER: [QualityRung; 10] = [
    QualityRung {
        width: 3840,
        height: 2160,
        fps: 60,
        bitrate_bps: 25_000_000,
    },
    QualityRung {
        width: 3840,
        height: 2160,
        fps: 30,
        bitrate_bps: 16_000_000,
    },
    QualityRung {
        width: 1920,
        height: 1080,
        fps: 60,
        bitrate_bps: 10_000_000,
    },
    QualityRung {
        width: 1920,
        height: 1080,
        fps: 30,
        bitrate_bps: 6_000_000,
    },
    QualityRung {
        width: 1280,
        height: 720,
        fps: 30,
        bitrate_bps: 4_000_000,
    },
    QualityRung {
        width: 1280,
        height: 720,
        fps: 30,
        bitrate_bps: 3_000_000,
    },
    QualityRung {
        width: 1280,
        height: 720,
        fps: 30,
        bitrate_bps: 2_000_000,
    },
    QualityRung {
        width: 854,
        height: 480,
        fps: 30,
        bitrate_bps: 1_250_000,
    },
    QualityRung {
        width: 854,
        height: 480,
        fps: 30,
        bitrate_bps: 800_000,
    },
    QualityRung {
        width: 640,
        height: 360,
        fps: 15,
        bitrate_bps: 400_000,
    },
];

const DEFAULT_CEILING: usize = 4;

/// Operator uplink presets balancing quality ceiling against 4G resilience.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum StreamPreset {
    Pub4G = 0,
    #[default]
    VenueFibre = 1,
    StadiumMaster = 2,
}

impl StreamPreset {
    pub const ALL: &'static [Self] = &[Self::Pub4G, Self::VenueFibre, Self::StadiumMaster];

    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Pub4G),
            1 => Some(Self::VenueFibre),
            2 => Some(Self::StadiumMaster),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Pub4G => "Pub / 4G",
            Self::VenueFibre => "Venue / Fibre",
            Self::StadiumMaster => "Stadium / Master",
        }
    }

    pub const fn summary(self) -> &'static str {
        match self {
            Self::Pub4G => "Up to 720p30 (2 Mb/s) · adapts down to 360p15 at 400 kb/s",
            Self::VenueFibre => "Up to 1080p60 (10 Mb/s) · adapts cleanly on congestion",
            Self::StadiumMaster => "Up to 4K60 (25 Mb/s) · full fibre ceiling",
        }
    }

    pub const fn ceiling_index(self) -> usize {
        match self {
            Self::Pub4G => 6,
            Self::VenueFibre => 2,
            Self::StadiumMaster => 0,
        }
    }

    pub const fn max_rung(self) -> QualityRung {
        LADDER[self.ceiling_index()]
    }
}

/// Live broadcast stream codec preference. When `Hevc` is chosen and the
/// receiver lacks Enhanced RTMP `hvc1` support, the publisher falls back to
/// `H264` on a verified connection without downgrading TLS.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum StreamCodec {
    #[default]
    H264 = 0,
    Hevc = 1,
}

impl StreamCodec {
    pub const ALL: &'static [Self] = &[Self::H264, Self::Hevc];

    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::H264),
            1 => Some(Self::Hevc),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC (auto H.264 fallback)",
        }
    }

    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
        }
    }
}

/// AAC stream bitrate. 320 kb/s stays default for concert fidelity; 192 kb/s
/// is strictly opt-in for severe 4G links.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum AacBitrate {
    #[default]
    Kbps320 = 320_000,
    Kbps192 = 192_000,
}

impl AacBitrate {
    pub const ALL: &'static [Self] = &[Self::Kbps320, Self::Kbps192];

    pub const fn from_bps(bps: u32) -> Option<Self> {
        match bps {
            320_000 => Some(Self::Kbps320),
            192_000 => Some(Self::Kbps192),
            _ => None,
        }
    }

    pub const fn bps(self) -> u32 {
        self as u32
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Kbps320 => "320 kb/s AAC",
            Self::Kbps192 => "192 kb/s AAC (4G)",
        }
    }
}

pub struct VideoBudget {
    ceiling: usize,
    step: usize,
    lowest_step: usize,
    changed: u64,
    healthy_since: Option<u64>,
}

impl Default for VideoBudget {
    fn default() -> Self {
        Self {
            ceiling: DEFAULT_CEILING,
            step: DEFAULT_CEILING,
            lowest_step: DEFAULT_CEILING,
            changed: 0,
            healthy_since: None,
        }
    }
}

impl VideoBudget {
    pub fn for_ceiling(width: u32, height: u32, fps: u32, max_bitrate_bps: u32) -> Self {
        let ceiling = LADDER
            .iter()
            .position(|r| {
                r.width <= width
                    && r.height <= height
                    && r.fps <= fps
                    && r.bitrate_bps <= max_bitrate_bps
            })
            .unwrap_or(LADDER.len() - 1);
        Self {
            ceiling,
            step: ceiling,
            lowest_step: ceiling,
            changed: 0,
            healthy_since: None,
        }
    }

    pub fn for_preset(preset: StreamPreset, stream_w: u32, stream_h: u32, stream_fps: u32) -> Self {
        let cap = preset.max_rung();
        Self::for_ceiling(
            stream_w.min(cap.width),
            stream_h.min(cap.height),
            stream_fps.min(cap.fps),
            cap.bitrate_bps,
        )
    }

    pub fn ceiling_rung(&self) -> QualityRung {
        LADDER[self.ceiling]
    }

    pub fn rung(&self) -> QualityRung {
        LADDER[self.step]
    }

    pub fn lowest_rung(&self) -> QualityRung {
        LADDER[self.lowest_step]
    }

    pub fn rung_for_bitrate(bps: u32) -> QualityRung {
        LADDER
            .iter()
            .copied()
            .find(|r| bps >= r.bitrate_bps)
            .unwrap_or(LADDER[LADDER.len() - 1])
    }

    pub fn target(&self) -> u32 {
        LADDER[self.step].bitrate_bps
    }

    /// Compare the newest video timestamp with media the socket has accepted.
    /// This measures local queue pressure, not audience playback.
    pub fn update(&mut self, newest_ms: u64, sent_ms: u64) -> u32 {
        let lag = newest_ms.saturating_sub(sent_ms);
        if lag <= 110 {
            let since = self.healthy_since.get_or_insert(newest_ms);
            if self.step > self.ceiling && newest_ms.saturating_sub(*since) >= 8000 {
                self.step -= 1;
                self.changed = newest_ms;
                *since = newest_ms;
            }
        } else {
            self.healthy_since = None;
            if lag >= 220 && newest_ms.saturating_sub(self.changed) >= 300 {
                self.step = (self.step + if lag >= 480 { 2 } else { 1 }).min(LADDER.len() - 1);
                self.lowest_step = self.lowest_step.max(self.step);
                self.changed = newest_ms;
            }
        }
        self.target()
    }
}

#[test]
fn backs_off_first_and_requires_sustained_recovery() {
    let mut budget = VideoBudget::default();
    assert_eq!(budget.target(), 4_000_000);
    assert_eq!(budget.update(200, 0), 4_000_000);
    assert_eq!(budget.update(300, 60), 3_000_000);
    assert_eq!(budget.update(600, 80), 1_250_000);
    assert_eq!(budget.update(900, 80), 400_000);
    assert_eq!(
        budget.rung(),
        QualityRung {
            width: 640,
            height: 360,
            fps: 15,
            bitrate_bps: 400_000
        }
    );
    assert_eq!(budget.update(1500, 90), 400_000);
    assert_eq!(budget.update(1600, 1595), 400_000);
    assert_eq!(budget.update(9200, 9040), 400_000);
    assert_eq!(budget.update(9600, 9500), 400_000);
    assert_eq!(budget.update(17599, 17590), 400_000);
    assert_eq!(budget.update(17600, 17590), 800_000);
    assert_eq!(budget.update(25600, 25590), 1_250_000);
    assert_eq!(budget.lowest_rung().bitrate_bps, 400_000);
}

#[test]
fn stadium_4k60_steps_down_through_1080p_720p_480p_to_360p15_and_recovers() {
    let mut budget = VideoBudget::for_preset(StreamPreset::StadiumMaster, 3840, 2160, 60);
    assert_eq!(
        budget.rung(),
        QualityRung {
            width: 3840,
            height: 2160,
            fps: 60,
            bitrate_bps: 25_000_000
        }
    );
    let mut seen = vec![budget.rung()];
    let mut t = 0u64;
    while budget.target() > 400_000 {
        t += 400;
        budget.update(t, t - 260);
        seen.push(budget.rung());
    }
    assert!(seen.iter().any(|r| r.height == 1080 && r.fps == 60));
    assert!(seen.iter().any(|r| r.height == 720 && r.fps == 30));
    assert!(seen.iter().any(|r| r.height == 480 && r.fps == 30));
    assert_eq!(
        *seen.last().unwrap(),
        QualityRung {
            width: 640,
            height: 360,
            fps: 15,
            bitrate_bps: 400_000
        }
    );
    // Recover step-by-step all the way back to 4K60.
    while budget.target() < 25_000_000 {
        t += 8_100;
        budget.update(t, t - 40);
    }
    assert_eq!(budget.target(), 25_000_000);
}

#[test]
fn presets_cap_ceiling_without_upscaling() {
    let pub_4k = VideoBudget::for_preset(StreamPreset::Pub4G, 3840, 2160, 60);
    assert_eq!(pub_4k.ceiling_rung(), StreamPreset::Pub4G.max_rung());

    let stadium_720 = VideoBudget::for_preset(StreamPreset::StadiumMaster, 1280, 720, 30);
    assert_eq!(
        stadium_720.ceiling_rung(),
        QualityRung {
            width: 1280,
            height: 720,
            fps: 30,
            bitrate_bps: 4_000_000
        }
    );
}
