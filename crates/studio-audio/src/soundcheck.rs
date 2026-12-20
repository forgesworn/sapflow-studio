//! Measure the input before encoding or gain changes. No samples are retained.
//! Camera snapshots include this value by copy on both sides of the Mac ABI.
use crate::Format;
use crate::phase::{ACTIVE_RMS, AcPower, window_frames};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Listening,
    Quiet,
    LeftOnly,
    RightOnly,
    Mono,
    Both,
    Matched,
    Cancelling,
}

#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
pub struct Soundcheck {
    pub frames: u64,
    /// Sample peaks since preview, manual reset or the start of this take.
    pub peaks: [i64; 2],
    energy: [f64; 3],
    in_window: u64,
    history: [u32; 4],
    sums: [f64; 2],
    active_channels: u32,
    dc_history: u32,
}

const _: () = assert!(std::mem::size_of::<Soundcheck>() == 96);
const SECOND: u32 = (1 << 10) - 1;

impl Soundcheck {
    /// Analyse one interleaved block and return its two instantaneous peaks.
    /// The format stays fixed until the input closes. A malformed block ends capture.
    pub fn observe(
        &mut self,
        format: Format,
        mut samples: impl Iterator<Item = f32>,
    ) -> Option<[i64; 2]> {
        if !format.valid() {
            return None;
        }
        let stereo = format.channels == 2;
        let rate = u64::from(format.rate);
        let start = (self.frames - self.in_window) % rate;
        let mut index = (10 * start).div_ceil(rate) as usize;
        let mut window = window_frames(format.rate, index);
        let mut peaks = [0.0f32; 2];
        while let Some(left) = samples.next() {
            let right = if stereo { samples.next()? } else { 0. };
            if !left.is_finite() || !right.is_finite() {
                return None;
            }
            peaks[0] = peaks[0].max(left.abs());
            peaks[1] = peaks[1].max(right.abs());
            let (l, r) = (f64::from(left), f64::from(right));
            self.sums[0] += l;
            self.sums[1] += r;
            self.energy[0] += l * l;
            self.energy[1] += r * r;
            self.energy[2] += l * r;
            self.frames += 1;
            self.in_window += 1;
            if self.in_window == window {
                self.window();
                index = (index + 1) % 10;
                window = window_frames(format.rate, index);
            }
        }
        let block = peaks.map(|v| (v.min(1.) * 32768.) as i64);
        for (held, peak) in self.peaks.iter_mut().zip(block) {
            *held = (*held).max(peak);
        }
        Some(block)
    }

    fn window(&mut self) {
        // About -48 dBFS RMS. Judge sustained sound in 100 ms windows so
        // a single click cannot pass the check. Keep two seconds of flags.
        let n = self.in_window as f64;
        let threshold = ACTIVE_RMS.powi(2) * n;
        let ac = AcPower::new(self.in_window, self.sums, self.energy);
        let both = ac.left >= threshold && ac.right >= threshold;
        let flags = [
            ac.left >= threshold,
            ac.right >= threshold,
            both && ac.matched(),
            both && ac.cancelling(),
        ];
        for (history, flag) in self.history.iter_mut().zip(flags) {
            *history = ((*history << 1) | u32::from(flag)) & ((1 << 20) - 1);
        }
        // A stuck input can be hot on the raw peak meter while sounding
        // silent. Require a large offset and little movement on the same
        // channel for a full second. Keep ten flags per channel.
        let mut dc = 0;
        for (channel, energy) in [ac.left, ac.right].into_iter().enumerate() {
            let mean = self.sums[channel] / n;
            if mean.abs() >= 0.1 && energy <= mean * mean * n * 0.01 {
                dc |= 1 << (10 * channel);
            }
        }
        const KEEP_NINE: u32 = SECOND >> 1;
        self.dc_history = ((self.dc_history & (KEEP_NINE | (KEEP_NINE << 10))) << 1) | dc;
        // Retain evidence of music through a quiet ending. A lone
        // transient on either side does not qualify that channel.
        for (i, flags) in self.history[..2].iter().enumerate() {
            if flags.count_ones() >= 3 {
                self.active_channels |= 1 << i;
            }
        }
        self.in_window = 0;
        self.energy = [0.; 3];
        self.sums = [0.; 2];
    }

    /// The same selected input appears stuck well away from silence.
    pub fn dc_offset(&self) -> bool {
        self.dc_history & SECOND == SECOND || self.dc_history >> 10 == SECOND
    }

    /// Each selected channel carried sustained sound at some point.
    pub fn heard_all(&self, format: Format) -> bool {
        match format.channels {
            1 => self.active_channels & 1 != 0,
            2 => self.active_channels == 3,
            _ => false,
        }
    }

    pub fn signal(&self, format: Format) -> Signal {
        use Signal::*;
        let [left, right, matched, cancelling] = self.history;
        let active = |bits: u32| bits.count_ones() >= 3;
        let persistent = |bits: u32| bits & SECOND == SECOND;
        match (active(left), active(right)) {
            (true, true) if persistent(cancelling) => Cancelling,
            (true, true) if persistent(matched) => Matched,
            (true, true) => Both,
            (true, _) if format.channels == 1 => Mono,
            _ if self.frames < u64::from(format.rate) => Listening,
            (true, false) => LeftOnly,
            (false, true) => RightOnly,
            _ => Quiet,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Signal::*;
    const STEREO: Format = Format {
        rate: 48000,
        channels: 2,
    };

    #[test]
    fn checks_routing_in_sample_time_across_uneven_blocks() {
        let mut check = Soundcheck::default();
        let mut feed = |l: f32, r: f32, n| {
            for _ in 0..n {
                check
                    .observe(STEREO, [l, r, -l, -r].into_iter().cycle().take(2 * 751))
                    .unwrap();
            }
            check.signal(STEREO)
        };
        assert_eq!(feed(0.5, 0., 1), Listening);
        assert_eq!(feed(0., 0., 64), Quiet);
        assert_eq!(feed(0.3, 0., 65), LeftOnly);
        assert_eq!(feed(0., 0.2, 28), Both);
        assert_eq!(feed(0., 0.2, 126), RightOnly);
        assert_eq!(feed(0.3, 0.3, 74), Matched);
        assert_eq!(feed(0.3, -0.3, 74), Cancelling);
        assert_eq!(feed(0.3, 0.1, 14), Both);
        assert_eq!(feed(0.001, 0.001, 138), Quiet);
        assert_eq!(check.peaks, [16384, 9830]);
    }

    #[test]
    fn peaks_survive_silence_and_input_is_never_changed() {
        let mut check = Soundcheck::default();
        let samples = [-1.2, 0.5, 0.2, 0.0];
        assert_eq!(
            check.observe(STEREO, samples.iter().copied()),
            Some([32768, 16384])
        );
        assert_eq!(
            check.observe(STEREO, std::iter::repeat_n(0., 96000)),
            Some([0, 0])
        );
        assert_eq!(check.signal(STEREO), Quiet);
        assert_eq!(check.peaks, [32768, 16384]);
        assert_eq!(samples[0], -1.2);
        assert_eq!(check.observe(STEREO, [0.3].into_iter()), None);
        assert_eq!(check.observe(STEREO, [f32::NAN, 0.].into_iter()), None);
    }

    #[test]
    fn rehearsal_needs_more_than_a_click_and_can_end_in_silence() {
        let mut check = Soundcheck::default();
        check.observe(STEREO, [0., 0.5].into_iter()).unwrap();
        check
            .observe(STEREO, [0.1, 0., -0.1, 0.].into_iter().cycle().take(96000))
            .unwrap();
        assert!(!check.heard_all(STEREO));
        check
            .observe(STEREO, [0., 0.1, 0., -0.1].into_iter().cycle().take(96000))
            .unwrap();
        check
            .observe(STEREO, std::iter::repeat_n(0., 192000))
            .unwrap();
        assert_eq!(check.signal(STEREO), Quiet);
        assert!(check.heard_all(STEREO));
    }

    #[test]
    fn mono_has_no_missing_right_channel() {
        let format = Format {
            rate: 44100,
            channels: 1,
        };
        let mut check = Soundcheck::default();
        check
            .observe(format, [0.125, -0.125].into_iter().cycle().take(44100))
            .unwrap();
        assert_eq!(check.signal(format), Mono);
        assert!(check.heard_all(format));
        assert_eq!(check.peaks, [4096, 0]);
    }

    #[test]
    fn hot_dc_does_not_pass_a_rehearsal_or_erase_a_peak() {
        let format = Format {
            rate: 44107,
            channels: 2,
        };
        for pair in [[0.9, 0.0], [0.0, -0.9], [0.9, -0.9]] {
            let mut check = Soundcheck::default();
            check
                .observe(format, pair.into_iter().cycle().take(44106 * 2))
                .unwrap();
            assert!(!check.dc_offset());
            check.observe(format, pair.into_iter()).unwrap();
            assert!(check.dc_offset());
            assert_eq!(check.in_window, 0);
            assert_eq!(check.signal(format), Quiet);
            assert!(!check.heard_all(format));
            assert_eq!(check.peaks.into_iter().max(), Some(29491));
            check
                .observe(
                    format,
                    [0.2, -0.2, -0.2, 0.2].into_iter().cycle().take(44107 * 2),
                )
                .unwrap();
            assert!(!check.dc_offset());
            assert!(check.heard_all(format));
            assert_eq!(check.signal(format), Cancelling);
        }
    }

    #[test]
    fn phase_is_measured_on_the_changing_signal_and_checks_actual_mono_loss() {
        for (left, right, expected) in [
            (0.2, -0.2, Cancelling),
            (0.2, 0.2, Matched),
            (0.2, -0.01, Both),
        ] {
            let mut check = Soundcheck::default();
            check
                .observe(
                    STEREO,
                    [0.45 + left, 0.35 + right, 0.45 - left, 0.35 - right]
                        .into_iter()
                        .cycle()
                        .take(96000),
                )
                .unwrap();
            assert_eq!(check.signal(STEREO), expected);
            assert!(check.heard_all(STEREO));
        }
    }
}
