//! Phase correlation and mono fold-down confidence over a rolling 1-second window.
//! Runs on the capture worker thread, never in the real-time audio callback.
use crate::Format;

const WINDOWS: usize = 10;
const MIN_WINDOWS: usize = 3;
const ACTIVE_RMS: f64 = 0.004;

/// Summary of how cleanly the selected audio folds down to mono.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonoConfidence {
    #[default]
    Listening,
    Quiet,
    MonoDirect,
    LeftOnly,
    RightOnly,
    High,
    Moderate,
    Low,
    Cancelling,
}

/// Snapshot of recent phase correlation and mono fold-down confidence.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct PhaseConfidence {
    /// Stereo correlation r in [-1.0, +1.0], only defined when both stereo channels are active.
    pub correlation: Option<f32>,
    /// Fraction of stereo energy retained in L+R mono sum, in [0.0, 1.0].
    pub mono_ratio: Option<f32>,
    /// True when L and R are nearly identical (dual-mono) rather than distinct stereo.
    pub matched: bool,
    pub confidence: MonoConfidence,
}

impl PhaseConfidence {
    pub fn mono_percent(self) -> Option<u8> {
        self.mono_ratio
            .map(|ratio| (ratio.clamp(0.0, 1.0) * 100.0).round() as u8)
    }
}

#[derive(Default, Clone, Copy)]
struct Window {
    frames: u64,
    left: f64,
    right: f64,
    cross: f64,
}

#[derive(Default)]
pub(crate) struct PhaseMeter {
    format: Option<Format>,
    current: Window,
    history: [Window; WINDOWS],
    count: usize,
    cursor: usize,
    snapshot: PhaseConfidence,
}

impl PhaseMeter {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn observe(&mut self, format: Format, samples: &[f32]) -> PhaseConfidence {
        if !format.valid() {
            return self.snapshot;
        }
        if self.format != Some(format) {
            self.reset();
            self.format = Some(format);
        }
        let channels = usize::from(format.channels);
        if !samples.len().is_multiple_of(channels) {
            return self.snapshot;
        }
        let window_frames = (u64::from(format.rate) / 10).max(1);
        for frame in samples.chunks_exact(channels) {
            let left = f64::from(frame[0]);
            let right = if channels == 2 {
                f64::from(frame[1])
            } else {
                0.0
            };
            if !left.is_finite() || !right.is_finite() {
                continue;
            }
            self.current.left += left * left;
            self.current.right += right * right;
            self.current.cross += left * right;
            self.current.frames += 1;
            if self.current.frames == window_frames {
                self.history[self.cursor] = self.current;
                self.cursor = (self.cursor + 1) % WINDOWS;
                self.count = (self.count + 1).min(WINDOWS);
                self.current = Window::default();
                self.snapshot = self.classify(channels);
            }
        }
        self.snapshot
    }

    fn classify(&self, channels: usize) -> PhaseConfidence {
        if self.count < MIN_WINDOWS {
            return PhaseConfidence::default();
        }
        let mut frames = 0u64;
        let mut left = 0.0;
        let mut right = 0.0;
        let mut cross = 0.0;
        for window in &self.history[..self.count] {
            frames += window.frames;
            left += window.left;
            right += window.right;
            cross += window.cross;
        }
        let threshold = ACTIVE_RMS * ACTIVE_RMS * frames as f64;
        if channels == 1 {
            return if left >= threshold {
                PhaseConfidence {
                    correlation: None,
                    mono_ratio: Some(1.0),
                    matched: false,
                    confidence: MonoConfidence::MonoDirect,
                }
            } else {
                PhaseConfidence {
                    correlation: None,
                    mono_ratio: None,
                    matched: false,
                    confidence: MonoConfidence::Quiet,
                }
            };
        }
        let left_active = left >= threshold;
        let right_active = right >= threshold;
        match (left_active, right_active) {
            (false, false) => PhaseConfidence {
                correlation: None,
                mono_ratio: None,
                matched: false,
                confidence: MonoConfidence::Quiet,
            },
            (true, false) => PhaseConfidence {
                correlation: None,
                mono_ratio: None,
                matched: false,
                confidence: MonoConfidence::LeftOnly,
            },
            (false, true) => PhaseConfidence {
                correlation: None,
                mono_ratio: None,
                matched: false,
                confidence: MonoConfidence::RightOnly,
            },
            (true, true) => {
                let denom = (left * right).sqrt();
                let corr = if denom > 0.0 {
                    (cross / denom).clamp(-1.0, 1.0)
                } else {
                    0.0
                };
                let power = left + right;
                let mono_sum = (power + 2.0 * cross).max(0.0);
                let diff = (power - 2.0 * cross).max(0.0);
                let mono_ratio = if power > 0.0 {
                    (mono_sum / (2.0 * power)).clamp(0.0, 1.0)
                } else {
                    0.5
                };
                let matched = power > 0.0 && diff <= power * 0.001;
                let cancelling = corr < -0.5 || (power > 0.0 && mono_sum <= power * 0.001);
                let confidence = if cancelling {
                    MonoConfidence::Cancelling
                } else if corr < -0.15 {
                    MonoConfidence::Low
                } else if corr < 0.15 {
                    MonoConfidence::Moderate
                } else {
                    MonoConfidence::High
                };
                PhaseConfidence {
                    correlation: Some(corr as f32),
                    mono_ratio: Some(mono_ratio as f32),
                    matched,
                    confidence,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const STEREO: Format = Format {
        rate: 48000,
        channels: 2,
    };

    fn feed_stereo(
        meter: &mut PhaseMeter,
        frames: usize,
        mut sample: impl FnMut(usize) -> [f32; 2],
    ) -> PhaseConfidence {
        let mut block = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let [l, r] = sample(i);
            block.push(l);
            block.push(r);
        }
        // Push in uneven chunks to verify window boundaries are exact.
        let mut last = PhaseConfidence::default();
        for chunk in block.chunks(751 * 2) {
            last = meter.observe(STEREO, chunk);
        }
        last
    }

    #[test]
    fn distinguishes_in_phase_stereo_wide_low_and_cancelling_signals() {
        let mut meter = PhaseMeter::default();
        assert_eq!(
            feed_stereo(&mut meter, 4800, |_| [0.25, 0.25]).confidence,
            MonoConfidence::Listening
        );

        let dual_mono = feed_stereo(&mut meter, 48000, |i| {
            let s = (i as f32 * TAU * 440.0 / 48000.0).sin() * 0.25;
            [s, s]
        });
        assert_eq!(dual_mono.confidence, MonoConfidence::High);
        assert!(dual_mono.matched);
        assert!((dual_mono.correlation.unwrap() - 1.0).abs() < 0.01);
        assert_eq!(dual_mono.mono_percent(), Some(100));

        let healthy = feed_stereo(&mut meter, 48000, |i| {
            let mid = (i as f32 * TAU * 440.0 / 48000.0).sin() * 0.3;
            let side = (i as f32 * TAU * 880.0 / 48000.0).sin() * 0.1;
            [mid + side, mid - side]
        });
        assert_eq!(healthy.confidence, MonoConfidence::High);
        assert!(!healthy.matched);
        assert!((healthy.correlation.unwrap() - 0.8).abs() < 0.02);
        assert_eq!(healthy.mono_percent(), Some(90));

        let orthogonal = feed_stereo(&mut meter, 48000, |i| {
            let l = (i as f32 * TAU * 440.0 / 48000.0).sin() * 0.25;
            let r = (i as f32 * TAU * 880.0 / 48000.0).sin() * 0.125;
            [l, r]
        });
        assert_eq!(orthogonal.confidence, MonoConfidence::Moderate);
        assert!(!orthogonal.matched);
        assert!(orthogonal.correlation.unwrap().abs() < 0.02);
        assert_eq!(orthogonal.mono_percent(), Some(50));

        let weak = feed_stereo(&mut meter, 48000, |i| {
            let mid = (i as f32 * TAU * 440.0 / 48000.0).sin() * 0.2;
            let side = (i as f32 * TAU * 880.0 / 48000.0).sin() * 0.3;
            [mid + side, mid - side]
        });
        assert_eq!(weak.confidence, MonoConfidence::Low);
        assert!(weak.correlation.unwrap() < -0.3);

        let inverted = feed_stereo(&mut meter, 48000, |i| {
            let s = (i as f32 * TAU * 440.0 / 48000.0).sin() * 0.25;
            [s, -s]
        });
        assert_eq!(inverted.confidence, MonoConfidence::Cancelling);
        assert!((inverted.correlation.unwrap() + 1.0).abs() < 0.01);
        assert_eq!(inverted.mono_percent(), Some(0));
    }

    #[test]
    fn single_sided_quiet_and_mono_inputs_never_fake_stereo_phase() {
        let mut meter = PhaseMeter::default();
        let left_only = feed_stereo(&mut meter, 48000, |_| [0.25, 0.0]);
        assert_eq!(left_only.confidence, MonoConfidence::LeftOnly);
        assert_eq!(left_only.correlation, None);

        let right_only = feed_stereo(&mut meter, 48000, |_| [0.0, 0.25]);
        assert_eq!(right_only.confidence, MonoConfidence::RightOnly);
        assert_eq!(right_only.correlation, None);

        let quiet = feed_stereo(&mut meter, 48000, |_| [0.0005, 0.0005]);
        assert_eq!(quiet.confidence, MonoConfidence::Quiet);
        assert_eq!(quiet.correlation, None);

        let mono_fmt = Format {
            rate: 48000,
            channels: 1,
        };
        let mono_samples = vec![0.25; 24000];
        let mono = meter.observe(mono_fmt, &mono_samples);
        assert_eq!(mono.confidence, MonoConfidence::MonoDirect);
        assert_eq!(mono.correlation, None);
        assert_eq!(mono.mono_percent(), Some(100));
    }
}
