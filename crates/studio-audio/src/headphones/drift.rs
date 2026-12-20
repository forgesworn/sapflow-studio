//! The input and headphone devices can advertise the same rate and still
//! have different crystals. Use only the monitor ring's depth to steer a
//! small, smooth correction. Never feed this clock back to capture.
use super::Frame;
use rtrb::Consumer;
use std::f64::consts::PI;

const SCALE: u64 = 1_000_000;
const MAX_PPM: f64 = 500.;
const SLEW_PER_SECOND: f64 = 25.;

#[derive(Default)]
struct Clock {
    programme_reserve: bool,
    elapsed: f64,
    level: f64,
    target: f64,
    ppm: f64,
}

impl Clock {
    fn advance(&mut self, rate: usize, frames: usize, available: usize, packet: usize) -> u64 {
        let dt = frames as f64 / rate as f64;
        // Estimate the depth at the middle of the output block. Average
        // the startup cadence so a synchronous pair can stay at unity.
        let depth = available as f64 / rate as f64 - 0.5 * dt;
        if self.elapsed < 2. {
            self.elapsed += dt;
            self.level += (depth - self.level) * dt / self.elapsed;
            // A large camera packet can span the normal startup buffer.
            // Weight its extra 10 ms of headroom like the observed depth.
            // The programme path already reserved a whole extra packet.
            let reserve = if !self.programme_reserve && packet >= rate.div_ceil(32) {
                0.010
            } else {
                0.
            };
            self.target += (depth + reserve - self.target) * dt / self.elapsed;
            if self.elapsed >= 2. {
                // Four 1600-frame packets at 48 kHz give a mean depth
                // around 112 ms. Clipping that to 90 ms would speed up
                // even matched clocks and spend the picture stall reserve.
                let ceiling = if self.programme_reserve { 0.125 } else { 0.090 };
                self.target = self.target.clamp(0.020, ceiling);
            }
            return SCALE;
        }
        // Filter out callback jitter and leave a half-millisecond dead
        // band. At 60 ppm/ms a steady 250 ppm error costs about 5 ms
        // of queue margin. Limit both speed and slew, even after a stall.
        self.level += (depth - self.level) * dt / (3. + dt);
        let delta = self.level - self.target;
        let want = (60_000. * (delta - delta.clamp(-0.0005, 0.0005))).clamp(-MAX_PPM, MAX_PPM);
        let slew = dt * SLEW_PER_SECOND;
        self.ppm += (want - self.ppm).clamp(-slew, slew);
        (SCALE as f64 + self.ppm.round()) as u64
    }
}

// Shared stereo fractional delay. Interpolate between neighbouring phases
// of a normalised Blackman-windowed sinc. Build the table off the callback.
// The integer path reads the same centre tap directly, keeping unity-rate
// samples exact and the delay constant when drift adjustment starts.
// Keep the pass band usable through 20 kHz at 44.1 kHz. This is a
// fractional delay for tiny clock offsets at the same nominal rate.
const TAPS: usize = 96;
const CENTRE: usize = TAPS / 2 - 1;
const PHASES: usize = 128;
// Prime the history from queued samples, so the first output is frame 0
// and the lookahead adds no extra silence or repeated output frames.
const LOOKAHEAD: u64 = (TAPS / 2) as u64 * SCALE;
type Kernel = [f32; TAPS];

fn kernel(phase: usize) -> Kernel {
    let taps: [f64; TAPS] = std::array::from_fn(|i| {
        let x = PI * (i as f64 - CENTRE as f64 - phase as f64 / PHASES as f64);
        if x == 0. {
            return 1.;
        }
        let a = x / (TAPS / 2) as f64;
        let window = 0.42 + 0.5 * a.cos() + 0.08 * (2. * a).cos();
        window * x.sin() / x
    });
    let sum: f64 = taps.iter().sum();
    taps.map(|x| (x / sum) as f32)
}

pub(super) struct Playback {
    clock: Clock,
    kernels: Box<[Kernel]>,
    // Mirrored ring keeps the convolution contiguous. The oldest sample
    // must satisfy the same stale limit as a newly dequeued frame.
    history: [Frame; 2 * TAPS],
    oldest: Option<usize>,
    phase: u64,
    step: u64,
    #[cfg(feature = "audit-monitor")]
    consumed: u64,
}

impl Playback {
    pub fn new() -> Self {
        Self {
            clock: Clock::default(),
            kernels: (0..=PHASES).map(kernel).collect(),
            history: [Frame {
                at: 0,
                pair: [0.; 2],
            }; 2 * TAPS],
            oldest: None,
            phase: LOOKAHEAD,
            step: SCALE,
            #[cfg(feature = "audit-monitor")]
            consumed: 0,
        }
    }

    /// Learn the reserve selected at startup, even if packet sizes vary
    /// during the first two seconds. A refill makes a fresh selection.
    pub fn set_programme_reserve(&mut self, enabled: bool) {
        self.clock.programme_reserve = enabled;
    }

    /// Source frames presented and frames still ahead of the centre tap.
    #[cfg(feature = "audit-monitor")]
    pub(super) fn audit_position(&self) -> (u64, u64) {
        let ahead = if self.oldest.is_some() {
            LOOKAHEAD / SCALE
        } else {
            0
        };
        (self.consumed.saturating_sub(ahead), ahead)
    }

    /// Check the exact input needed for a complete callback before taking
    /// any samples. An underrun restarts the clock at unity, but must not
    /// skip the 48 fresh frames already dequeued ahead of the centre tap.
    pub fn ready(&mut self, rate: usize, frames: usize, available: usize, packet: usize) -> bool {
        self.step = self.clock.advance(rate, frames, available, packet);
        let need = (self.phase + frames.min(rate) as u64 * self.step) / SCALE;
        if frames > rate || need > available as u64 {
            self.clock = Clock::default();
            return false;
        }
        true
    }

    pub fn stale(&self, now: u64) -> bool {
        self.oldest.is_some_and(|i| self.history[i].stale(now))
    }

    fn discard_stale(&mut self) -> Option<[f32; 2]> {
        self.oldest = None;
        self.phase = LOOKAHEAD;
        None
    }

    pub fn next(&mut self, rx: &mut Consumer<Frame>, now: u64) -> Option<[f32; 2]> {
        self.phase += self.step;
        // Once primed the bounded step consumes zero, one or two frames.
        while self.phase >= SCALE {
            self.phase -= SCALE;
            let mut frame = rx.pop().ok()?;
            #[cfg(feature = "audit-monitor")]
            {
                self.consumed += 1;
            }
            if frame.stale(now) {
                return self.discard_stale();
            }
            frame.pair = frame.pair.map(|x| x.clamp(-1., 1.));
            let i = *self.oldest.get_or_insert_with(|| {
                self.history.fill(frame);
                0
            });
            self.history[i] = frame;
            self.history[i + TAPS] = frame;
            self.oldest = Some((i + 1) % TAPS);
        }
        let start = self.oldest?;
        let history = &self.history[start..start + TAPS];
        if history[0].stale(now) {
            return self.discard_stale();
        }
        if self.phase == 0 {
            return Some(history[CENTRE].pair);
        }
        let pos = self.phase * PHASES as u64;
        let index = (pos / SCALE) as usize;
        let fraction = (pos % SCALE) as f32 / SCALE as f32;
        let a = &self.kernels[index];
        let b = &self.kernels[index + 1];
        let mut pair = [0.; 2];
        for i in 0..TAPS {
            let k = a[i] + fraction * (b[i] - a[i]);
            pair[0] += k * history[i].pair[0];
            pair[1] += k * history[i].pair[1];
        }
        Some(pair)
    }
}

#[cfg(test)]
#[path = "drift_tests.rs"]
mod tests;
