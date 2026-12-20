//! Estimates from the 24-bit samples accepted by one WAV writer. No device
//! access, retained audio blocks or changes to the recording signal.
use crate::Format;
use crate::phase::AcPower;
use std::f64::consts::PI;

/// Live values update every 100 ms of written audio. A missing reading means
/// silence, insufficient audio or (for correlation) no usable stereo pair.
/// Advisory figures for the operator, without a compliance guarantee.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Measurements {
    /// K-weighted, over the latest complete 400 ms.
    pub momentary_lufs: Option<f32>,
    /// K-weighted, over the latest complete three seconds.
    pub short_term_lufs: Option<f32>,
    /// From the beginning of this take, gated in 0.01 LU bins.
    pub integrated_lufs: Option<f32>,
    /// Highest estimated peak in either channel, interpolated at four times
    /// the source rate. The last few frames are flushed when recording ends.
    pub true_peak_dbtp: Option<f32>,
    /// Linear stereo correlation from -1 to +1 over 400 ms, with DC removed.
    pub correlation: Option<f32>,
    /// A sustained loss of at least 6 dB when folded to mono.
    pub mono_warning: bool,
    pub had_mono_warning: bool,
}

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [f64; 2],
}

impl Biquad {
    fn step(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

// Two sections for BS.1770-style K weighting. Bilinear mapping keeps the
// corner frequencies in Hz at the input rate. The low-cut numerator is fixed.
fn weighting(rate: f64) -> [Biquad; 2] {
    let section = |hz: f64, q: f64, shelf: bool| {
        let k = (PI * hz / rate).tan();
        let d = 1. + k / q + k * k;
        let b = if shelf {
            let h = 10_f64.powf(3.999843854 / 20.);
            let m = h.powf(0.499666774);
            [
                (h + m * k / q + k * k) / d,
                2. * (k * k - h) / d,
                (h - m * k / q + k * k) / d,
            ]
        } else {
            [1., -2., 1.]
        };
        Biquad {
            b,
            a: [2. * (k * k - 1.) / d, (1. - k / q + k * k) / d],
            z: [0.; 2],
        }
    };
    [
        section(1681.974451, 0.707175237, true),
        section(38.135471, 0.500327037, false),
    ]
}

const TAPS: usize = 24;
type Kernel = [[f64; TAPS]; 3];

// Three intermediate positions between original samples. Window each sinc
// over 24 samples and normalise separately for unity gain on a DC signal.
fn interpolation() -> Kernel {
    std::array::from_fn(|phase| {
        let mut taps: [f64; TAPS] = std::array::from_fn(|i| {
            let x = PI * (i as f64 - (TAPS / 2 - 1) as f64 - (phase + 1) as f64 / 4.);
            let a = x / (TAPS / 2) as f64;
            let blackman = 0.42 + 0.5 * a.cos() + 0.08 * (2. * a).cos();
            blackman * x.sin() / x
        });
        let sum: f64 = taps.iter().sum();
        for tap in &mut taps {
            *tap /= sum;
        }
        taps
    })
}

#[derive(Clone, Copy)]
struct Channel {
    filters: [Biquad; 2],
    history: [f64; TAPS],
}

impl Channel {
    fn peak(&mut self, x: f64, kernel: &Kernel) -> f64 {
        self.history.copy_within(1.., 0);
        self.history[TAPS - 1] = x;
        let mut peak = x.abs();
        for phase in kernel {
            let mut value = 0.;
            for (a, b) in self.history.iter().zip(phase) {
                value += a * b;
            }
            peak = peak.max(value.abs());
        }
        peak
    }

    fn energy(&mut self, x: f64) -> f64 {
        let y = self.filters[0].step(x);
        self.filters[1].step(y).powi(2)
    }
}

#[derive(Clone, Copy, Default)]
struct Power {
    sum: f64,
    count: u64,
}

impl Power {
    fn merge(&mut self, other: Self) {
        self.sum += other.sum;
        self.count += other.count;
    }

    fn lufs(self) -> Option<f32> {
        let mean = self.sum / self.count.max(1) as f64;
        (mean > 1e-12).then(|| (-0.691 + 10. * mean.log10()) as f32)
    }
}

#[derive(Clone, Copy, Default)]
struct Window {
    weighted: Power,
    sum: [f64; 2],
    squares: [f64; 2],
    product: f64,
}

impl Window {
    fn combine(windows: &[Self]) -> Self {
        let mut result = Self::default();
        for window in windows {
            result.weighted.merge(window.weighted);
            result.product += window.product;
            for i in 0..2 {
                result.sum[i] += window.sum[i];
                result.squares[i] += window.squares[i];
            }
        }
        result
    }

    fn stereo(&self) -> (Option<f32>, bool) {
        let ac = AcPower::new(
            self.weighted.count,
            self.sum,
            [self.squares[0], self.squares[1], self.product],
        );
        let threshold = 1e-6 * self.weighted.count as f64;
        if ac.left < threshold || ac.right < threshold {
            return (None, false);
        }
        (Some(ac.correlation() as f32), ac.cancelling())
    }
}

// Absolute gate at -70 LUFS and relative gate 10 LU below the surviving
// mean. Binning the boundary keeps memory and work independent of duration.
const BINS_PER_LU: usize = 100;
const BINS: usize = 90 * BINS_PER_LU + 1;
struct Gate {
    total: Power,
    bins: Box<[Power]>,
}

impl Gate {
    fn new() -> Self {
        // Fixed storage on the WAV worker, allocated once per writer.
        Self {
            total: Power::default(),
            bins: vec![Power::default(); BINS].into_boxed_slice(),
        }
    }

    fn bucket(level: f32) -> usize {
        (((level + 70.) * BINS_PER_LU as f32) as usize).min(BINS - 1)
    }

    fn add(&mut self, window: Power) -> Option<f32> {
        if let Some(level) = window.lufs()
            && level >= -70.
        {
            let bucket = Self::bucket(level);
            let block = Power {
                sum: window.sum / window.count as f64,
                count: 1,
            };
            self.bins[bucket].merge(block);
            self.total.merge(block);
        }
        let first = Self::bucket(self.total.lufs()? - 10.);
        let mut kept = Power::default();
        // Never round the gate past a sustained tone. Only the bin that
        // straddles it is approximate. Compare that bin's actual mean
        // power to one tenth of the absolute-gated mean.
        let boundary = self.bins[first];
        let threshold = self.total.sum / self.total.count as f64 * 0.1;
        if boundary.sum >= threshold * boundary.count as f64 {
            kept.merge(boundary);
        }
        for &bin in &self.bins[first + 1..] {
            kept.merge(bin);
        }
        kept.lufs()
    }
}

// Match the WAV writer's clipping and quantisation, including float-to-
// integer conversion for non-finite device samples.
fn pcm_sample(sample: f32) -> f64 {
    let pcm = (sample * 8388608.).round().clamp(-8388608., 8388607.) as i32;
    f64::from(pcm) / 8388608.
}

pub(crate) struct Meter {
    format: Format,
    channels: [Channel; 2],
    kernel: Kernel,
    peak: f64,
    frames: u64,
    windows: u64,
    current: Window,
    recent: [Window; 30],
    gate: Gate,
    risk: u8,
    pub readings: Measurements,
}

impl Meter {
    pub fn new(format: Format) -> Self {
        Self {
            format,
            channels: [Channel {
                filters: weighting(f64::from(format.rate)),
                history: [0.; TAPS],
            }; 2],
            kernel: interpolation(),
            peak: 0.,
            frames: 0,
            windows: 0,
            current: Window::default(),
            recent: [Window::default(); 30],
            gate: Gate::new(),
            risk: 0,
            readings: Measurements::default(),
        }
    }

    /// Return true if a new display window was completed.
    pub fn observe(&mut self, samples: &[f32]) -> bool {
        let channels = usize::from(self.format.channels);
        let rate = u64::from(self.format.rate);
        let before = self.windows;
        let mut next = (self.windows + 1) * rate / 10;
        for frame in samples.chunks_exact(channels) {
            let mut left = 0.;
            for (i, &sample) in frame.iter().enumerate() {
                let x = pcm_sample(sample);
                let channel = &mut self.channels[i];
                self.peak = self.peak.max(channel.peak(x, &self.kernel));
                self.current.weighted.sum += channel.energy(x);
                self.current.sum[i] += x;
                self.current.squares[i] += x * x;
                if i == 0 {
                    left = x;
                } else {
                    self.current.product += x * left;
                }
            }
            self.frames += 1;
            self.current.weighted.count += 1;
            if self.frames == next {
                self.windows += 1;
                self.window();
                next = (self.windows + 1) * rate / 10;
            }
        }
        before != self.windows
    }

    fn window(&mut self) {
        self.recent.rotate_right(1);
        self.recent[0] = std::mem::take(&mut self.current);
        self.update_peak();
        if self.windows >= 4 {
            let moment = Window::combine(&self.recent[..4]);
            self.readings.momentary_lufs = moment.weighted.lufs();
            self.readings.integrated_lufs = self.gate.add(moment.weighted);
            let (correlation, loss) = moment.stereo();
            self.readings.correlation = correlation;
            self.risk = if loss { (self.risk + 1).min(5) } else { 0 };
            self.readings.mono_warning = self.risk == 5;
            self.readings.had_mono_warning |= self.readings.mono_warning;
        }
        if self.windows >= 30 {
            self.readings.short_term_lufs = Window::combine(&self.recent).weighted.lufs();
        }
    }

    fn update_peak(&mut self) {
        self.readings.true_peak_dbtp = (self.peak > 0.).then(|| (20. * self.peak.log10()) as f32);
    }

    pub fn finish(mut self) -> Measurements {
        for channel in &mut self.channels[..usize::from(self.format.channels)] {
            for _ in 0..TAPS / 2 {
                self.peak = self.peak.max(channel.peak(0., &self.kernel));
            }
        }
        self.update_peak();
        self.readings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, seconds: usize, right: Option<f32>) -> Vec<f32> {
        let mut samples = Vec::new();
        for i in 0..seconds * rate as usize {
            let x = (2. * PI * 1000. * i as f64 / f64::from(rate)).sin() as f32 * 0.1;
            samples.push(x);
            if let Some(gain) = right {
                samples.push(gain * x);
            }
        }
        samples
    }

    fn near(actual: Option<f32>, reference: f32) {
        assert!(
            (actual.unwrap() - reference).abs() < 0.12,
            "measured {actual:?}, expected about {reference}"
        );
    }

    #[test]
    fn stereo_and_mono_reference_levels_with_streaming_blocks() {
        for (channels, right, expected) in [(2, Some(1.), -20.), (1, None, -23.)] {
            let rate = 48_000;
            let signal = sine(rate, 3, right);
            let mut meter = Meter::new(Format { rate, channels });
            for samples in signal.chunks(518) {
                meter.observe(samples);
            }
            let m = meter.finish();
            near(m.true_peak_dbtp, -20.);
            near(m.momentary_lufs, expected);
            near(m.short_term_lufs, expected);
            near(m.integrated_lufs, expected);
            assert_eq!(m.correlation, right);
            assert!(!m.had_mono_warning);
        }
    }

    #[test]
    fn silence_stays_unrated_and_nonfinite_values_do_not_poison_the_filters() {
        let mut meter = Meter::new(Format {
            rate: 8000,
            channels: 2,
        });
        meter.observe(&[0., f32::NAN].repeat(8_000));
        assert_eq!(meter.readings, Measurements::default());
        meter.observe(&[f32::INFINITY, f32::NEG_INFINITY]);
        meter.observe(&sine(8000, 1, Some(1.)));
        assert!(meter.readings.momentary_lufs.unwrap().is_finite());
        assert!(meter.readings.true_peak_dbtp.unwrap().is_finite());
    }

    #[test]
    fn gate_excludes_quiet_material_and_timing_does_not_drift() {
        let mut gate = Gate::new();
        let block = |db: f64| Power {
            sum: 10_f64.powf((db + 0.691) / 10.),
            count: 1,
        };
        assert_eq!(gate.add(block(-75.)), None);
        near(gate.add(block(-50.)), -50.);
        near(gate.add(block(-18.)), -18.);
        near(gate.add(block(-18.)), -18.);
        let mut meter = Meter::new(Format {
            rate: 44_101,
            channels: 1,
        });
        meter.observe(&vec![0.; 44_100]);
        assert_eq!(meter.windows, 9);
        assert!(meter.observe(&[0.]));
        assert_eq!(meter.windows, 10);
    }

    #[test]
    fn relative_gate_checks_the_energy_of_the_boundary_bin() {
        let power = |db: f64| 10_f64.powf((db + 0.691) / 10.);
        for quiet in [-30.02, -30.06, -30.042, -30.046] {
            let mut gate = Gate::new();
            // Include levels either side of the gate in the *same*
            // 0.01 LU interval as the boundary at -30.044 LUFS.
            let loud = 101. * power(-20.044) - 100. * power(quiet);
            let block = Power {
                sum: loud,
                count: 1,
            };
            for _ in 0..100 {
                gate.add(Power {
                    sum: power(quiet),
                    count: 1,
                });
            }
            let expected = if quiet > -30.044 {
                -20.044
            } else {
                block.lufs().unwrap()
            };
            near(gate.add(block), expected);
        }
    }

    #[test]
    fn packed_24_bit_samples_and_meter_agree_to_the_last_bit() {
        let rate = 48000;
        let mut signal: Vec<f32> = (0..rate)
            .map(|i| (0.125 * (2. * PI * 997. * f64::from(i) / f64::from(rate)).sin()) as f32)
            .collect();
        let mut bytes = Vec::new();
        crate::pcm24(&signal, &mut bytes);
        let decode = |b: &[u8]| f64::from(i32::from_le_bytes([0, b[0], b[1], b[2]])) / 2147483648.;
        let mut noise = 0.;
        for (sample, b) in signal.iter().zip(bytes.chunks_exact(3)) {
            let error = decode(b) - f64::from(*sample);
            assert!(error.abs() <= 0.5 / 8388608.);
            noise += error * error;
        }
        let rms_db = 10. * (noise / f64::from(rate)).log10();
        println!("997 Hz at 1/8 scale, rounded PCM24 error {rms_db:.3} dBFS RMS");
        assert!((-150. ..-148.).contains(&rms_db));
        signal.extend([
            1.,
            -1.,
            1.2,
            -1.2,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
        ]);
        crate::pcm24(&signal, &mut bytes);
        let packed: Vec<f32> = bytes.chunks_exact(3).map(|b| decode(b) as f32).collect();
        assert!(
            signal
                .iter()
                .zip(&packed)
                .all(|(&input, &output)| pcm_sample(input) == f64::from(output))
        );
        let meter = |samples: &[f32]| {
            let mut m = Meter::new(Format { rate, channels: 1 });
            m.observe(samples);
            m.finish()
        };
        assert_eq!(meter(&signal), meter(&packed));
    }

    #[test]
    fn cancellation_needs_sustained_loss_and_clears_while_the_history_remains() {
        let mut meter = Meter::new(Format {
            rate: 8000,
            channels: 2,
        });
        let inverted = sine(8000, 1, Some(-1.));
        meter.observe(&inverted[..11_200]);
        assert!(!meter.readings.mono_warning);
        meter.observe(&inverted[11_200..]);
        assert!(meter.readings.mono_warning);
        assert_eq!(meter.readings.correlation, Some(-1.));
        meter.observe(&sine(8000, 1, Some(-0.05)));
        assert_eq!(meter.readings.correlation, Some(-1.));
        assert!(!meter.readings.mono_warning);
        meter.observe(&sine(8000, 1, Some(0.)));
        assert_eq!(meter.readings.correlation, None);
        assert!(meter.readings.had_mono_warning);
    }

    #[test]
    fn intersample_peak_above_full_scale_is_visible_even_in_a_short_take() {
        let mut meter = Meter::new(Format {
            rate: 48_000,
            channels: 1,
        });
        meter.observe(&[0.8, 0.8, -0.8, -0.8].repeat(20));
        assert!(meter.readings.true_peak_dbtp.is_none());
        let final_reading = meter.finish();
        assert!(final_reading.true_peak_dbtp.unwrap() > 1.);
        assert!(final_reading.integrated_lufs.is_none());
    }
}

#[cfg(test)]
mod reference_tests;
