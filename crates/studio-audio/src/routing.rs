//! Explicit 1-based channel routing for multichannel audio inputs.
//! The audio callback reads the active route atomically without locks.
use crate::{STEMS, Tracks};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};

const NO_CHANNELS: &str = "This input reports no audio channels.";
const INVALID_CHANNEL: &str = "Channel numbers start at 1.";
const UNAVAILABLE_CHANNEL: &str = "Selected channels are not available on this input.";
const MONO_ONLY: &str = "This input only provides a single mono channel.";

/// Explicit 1-based selection of input channels to monitor and record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelRoute {
    /// Capture one 1-based input channel as a mono 1-channel WAV.
    Mono(u16),
    /// Capture any two 1-based input channels as a stereo 2-channel WAV.
    Pair { left: u16, right: u16 },
}

impl ChannelRoute {
    pub const fn mono(channel: u16) -> Result<Self, &'static str> {
        if channel == 0 {
            return Err(INVALID_CHANNEL);
        }
        Ok(Self::Mono(channel))
    }

    pub const fn pair(left: u16, right: u16) -> Result<Self, &'static str> {
        if left == 0 || right == 0 {
            return Err(INVALID_CHANNEL);
        }
        Ok(Self::Pair { left, right })
    }

    /// Preserve the historic default: channel 1 for mono inputs, channels 1 & 2 otherwise.
    pub const fn default_for(input_channels: u16) -> Result<Self, &'static str> {
        match input_channels {
            0 => Err(NO_CHANNELS),
            1 => Ok(Self::Mono(1)),
            _ => Ok(Self::Pair { left: 1, right: 2 }),
        }
    }

    /// Reject out-of-range selections rather than silently clamping or switching inputs.
    pub const fn validate(self, input_channels: u16) -> Result<Self, &'static str> {
        if input_channels == 0 {
            return Err(NO_CHANNELS);
        }
        match self {
            Self::Mono(ch) => {
                if ch == 0 {
                    return Err(INVALID_CHANNEL);
                }
                if ch > input_channels {
                    return Err(UNAVAILABLE_CHANNEL);
                }
                Ok(self)
            }
            Self::Pair { left, right } => {
                if left == 0 || right == 0 {
                    return Err(INVALID_CHANNEL);
                }
                if input_channels < 2 {
                    return Err(MONO_ONLY);
                }
                if left > input_channels || right > input_channels {
                    return Err(UNAVAILABLE_CHANNEL);
                }
                Ok(self)
            }
        }
    }

    pub const fn output_channels(self) -> u16 {
        match self {
            Self::Mono(_) => 1,
            Self::Pair { .. } => 2,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Mono(ch) => format!("Ch {ch}"),
            Self::Pair { left, right } => format!("Ch {left} & {right}"),
        }
    }

    pub(crate) fn channels_vec(self) -> Vec<u16> {
        match self {
            Self::Mono(ch) => vec![ch],
            Self::Pair { left, right } => vec![left, right],
        }
    }

    pub(crate) const fn zero_based(self) -> (u16, u16) {
        match self {
            Self::Mono(ch) => (ch.saturating_sub(1), ch.saturating_sub(1)),
            Self::Pair { left, right } => (left.saturating_sub(1), right.saturating_sub(1)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ActiveRoute {
    pub left_idx: u16,
    pub right_idx: u16,
    pub out_channels: u8,
    pub generation: u32,
}

/// Lock-free channel routing state shared between the control thread and audio callback.
/// Packing indices, output width and a 24-bit generation tag into one atomic word
/// prevents torn channel pairs and lets the consumer discard stale buffered frames.
pub(crate) struct AtomicRoute {
    main: AtomicU64,
    dry: AtomicU64,
    audience: AtomicU16,
}

impl AtomicRoute {
    const GEN_MASK: u32 = 0x00FF_FFFF;

    pub fn new(route: ChannelRoute) -> Self {
        Self {
            main: AtomicU64::new(Self::pack(route, 1)),
            dry: AtomicU64::new(0),
            audience: AtomicU16::new(0),
        }
    }

    pub fn load(&self) -> ActiveRoute {
        Self::unpack(self.main.load(Ordering::Acquire))
    }

    /// Read only after loading the main generation. The sole consumer
    /// publishes extras before releasing a new generation. Any callback
    /// overlapping an update still carrying the old tag is discarded.
    pub fn extras(&self) -> [u16; STEMS + 1] {
        let packed = self.dry.load(Ordering::Relaxed);
        let mut extra = [0; STEMS + 1];
        for (index, slot) in extra[..STEMS].iter_mut().enumerate() {
            *slot = (packed >> (16 * index)) as u16;
        }
        extra[STEMS] = self.audience.load(Ordering::Relaxed);
        extra
    }

    pub fn update(&self, route: ChannelRoute) -> u32 {
        self.select(route, Tracks::default())
    }

    pub fn select(&self, route: ChannelRoute, tracks: Tracks) -> u32 {
        let current = self.load().generation;
        let next = if current >= Self::GEN_MASK {
            1
        } else {
            current + 1
        };
        let mut packed = 0;
        for (slot, channel) in tracks.dry.iter().enumerate() {
            packed |= u64::from(*channel) << (slot * 16);
        }
        self.dry.store(packed, Ordering::Relaxed);
        self.audience.store(
            tracks.audience.map_or(0, |mic| mic.channel),
            Ordering::Relaxed,
        );
        self.main.store(Self::pack(route, next), Ordering::Release);
        next
    }

    fn pack(route: ChannelRoute, generation: u32) -> u64 {
        let (left, right) = route.zero_based();
        let out = u64::from(route.output_channels());
        let tag = u64::from(generation & Self::GEN_MASK);
        u64::from(left) | (u64::from(right) << 16) | (out << 32) | (tag << 40)
    }

    fn unpack(raw: u64) -> ActiveRoute {
        ActiveRoute {
            left_idx: (raw & 0xFFFF) as u16,
            right_idx: ((raw >> 16) & 0xFFFF) as u16,
            out_channels: ((raw >> 32) & 0xFF) as u8,
            generation: ((raw >> 40) & u64::from(Self::GEN_MASK)) as u32,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_routes_preserve_mono_and_first_pair() {
        assert!(ChannelRoute::default_for(0).is_err());
        assert_eq!(ChannelRoute::default_for(1), Ok(ChannelRoute::Mono(1)));
        assert_eq!(
            ChannelRoute::default_for(2),
            Ok(ChannelRoute::Pair { left: 1, right: 2 })
        );
        assert_eq!(
            ChannelRoute::default_for(16),
            Ok(ChannelRoute::Pair { left: 1, right: 2 })
        );
    }

    #[test]
    fn validates_arbitrary_pairs_and_rejects_unavailable_channels() {
        assert!(ChannelRoute::mono(0).is_err());
        assert!(ChannelRoute::pair(0, 2).is_err());
        assert!(ChannelRoute::pair(1, 0).is_err());

        let mono = ChannelRoute::mono(1).unwrap();
        assert_eq!(mono.validate(1), Ok(mono));
        assert!(ChannelRoute::pair(1, 1).unwrap().validate(1).is_err());
        assert!(ChannelRoute::mono(2).unwrap().validate(1).is_err());

        for route in [
            ChannelRoute::pair(1, 2).unwrap(),
            ChannelRoute::pair(15, 16).unwrap(),
            ChannelRoute::pair(7, 3).unwrap(),
            ChannelRoute::pair(12, 12).unwrap(),
            ChannelRoute::mono(9).unwrap(),
        ] {
            assert_eq!(route.validate(16), Ok(route));
        }
        assert!(ChannelRoute::pair(1, 17).unwrap().validate(16).is_err());
        assert!(ChannelRoute::pair(17, 1).unwrap().validate(16).is_err());
        assert!(ChannelRoute::mono(17).unwrap().validate(16).is_err());
    }

    #[test]
    fn atomic_route_roundtrips_high_channel_numbers_and_wraps_generation() {
        let initial = ChannelRoute::pair(17, 18).unwrap();
        let atomic = AtomicRoute::new(initial);
        assert_eq!(
            atomic.load(),
            ActiveRoute {
                left_idx: 16,
                right_idx: 17,
                out_channels: 2,
                generation: 1,
            }
        );
        let next = ChannelRoute::pair(64, 3).unwrap();
        let generation = atomic.update(next);
        assert_eq!(generation, 2);
        assert_eq!(
            atomic.load(),
            ActiveRoute {
                left_idx: 63,
                right_idx: 2,
                out_channels: 2,
                generation: 2,
            }
        );

        let high = ChannelRoute::mono(u16::MAX).unwrap();
        atomic.main.store(
            AtomicRoute::pack(high, AtomicRoute::GEN_MASK),
            Ordering::Release,
        );
        assert_eq!(atomic.load().generation, AtomicRoute::GEN_MASK);
        assert_eq!(atomic.update(high), 1);
        assert_eq!(
            atomic.load(),
            ActiveRoute {
                left_idx: u16::MAX - 1,
                right_idx: u16::MAX - 1,
                out_channels: 1,
                generation: 1,
            }
        );
    }
}
