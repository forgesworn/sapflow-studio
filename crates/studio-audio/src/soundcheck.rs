//! Measure the input before encoding or gain changes. No samples are retained.
//! Camera snapshots include this value by copy on both sides of the Mac ABI.
use crate::Format;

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
    history: [u64; 4],
    active_channels: u64,
}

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
        let window = u64::from(format.rate) / 10;
        let mut peaks = [0.0f32; 2];
        while let Some(left) = samples.next() {
            let right = if stereo { samples.next()? } else { 0. };
            if !left.is_finite() || !right.is_finite() {
                return None;
            }
            peaks[0] = peaks[0].max(left.abs());
            peaks[1] = peaks[1].max(right.abs());
            let (l, r) = (f64::from(left), f64::from(right));
            self.energy[0] += l * l;
            self.energy[1] += r * r;
            self.energy[2] += l * r;
            self.frames += 1;
            self.in_window += 1;
            if self.in_window == window {
                self.window();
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
        let threshold = 0.004f64.powi(2) * self.in_window as f64;
        let [l, r, cross] = self.energy;
        let both = l >= threshold && r >= threshold;
        // L-R or L+R at least 30 dB below the combined channel power.
        let flags = [
            l >= threshold,
            r >= threshold,
            both && l + r - 2. * cross <= (l + r) * 0.001,
            both && l + r + 2. * cross <= (l + r) * 0.001,
        ];
        for (history, flag) in self.history.iter_mut().zip(flags) {
            *history = ((*history << 1) | u64::from(flag)) & ((1 << 20) - 1);
        }
        // Retain evidence of music through a quiet ending. A lone
        // transient on either side does not qualify that channel.
        for (i, flags) in self.history[..2].iter().enumerate() {
            if flags.count_ones() >= 3 {
                self.active_channels |= 1 << i;
            }
        }
        self.in_window = 0;
        self.energy = [0.; 3];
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
        let active = |bits: u64| bits.count_ones() >= 3;
        let persistent = |bits: u64| bits & 1023 == 1023;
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
        let mut feed = |l, r, n| {
            for _ in 0..n {
                check
                    .observe(STEREO, [l, r].into_iter().cycle().take(2 * 751))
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
            .observe(STEREO, [0.1, 0.].into_iter().cycle().take(96000))
            .unwrap();
        assert!(!check.heard_all(STEREO));
        check
            .observe(STEREO, [0., 0.1].into_iter().cycle().take(96000))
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
            .observe(format, std::iter::repeat_n(0.125, 44100))
            .unwrap();
        assert_eq!(check.signal(format), Mono);
        assert!(check.heard_all(format));
        assert_eq!(check.peaks, [4096, 0]);
    }
}
