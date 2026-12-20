//! Silent, generated 48 kHz desk check. Run the actual queue, resampler and
//! gain ramp on a separate 10 ms clock. Never select an output device.
use super::{
    AtomicBool, ChannelRoute, Control, Feed, Format, OPEN, Ordering, STALE, START_PERCENT, pair,
};
use std::{
    f64::consts::TAU,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const BLOCK: usize = 480;
const PERIOD: Duration = Duration::from_millis(10);
const WINDOW: usize = 5 * BLOCK;

impl Feed {
    /// Called immediately before each programme block. Mark the first
    /// recording frame on the input clock, even with preview still queued.
    pub(crate) fn mark_recording(&self) {
        if self.control.recording_offset.load(Ordering::Relaxed) == u64::MAX {
            self.control
                .recording_offset
                .store(self.sent, Ordering::Release);
        }
    }
}

#[derive(Debug, Default)]
pub struct MonitorReport {
    pub rendered_frames: u64,
    pub source_frames: u64,
    pub queued_frames: u64,
    pub rebuffer_frames: u64,
    pub missed_periods: u64,
    pub max_lateness: Duration,
    pub max_interval: Duration,
    pub checked_windows: u64,
    pub bad_windows: u64,
    pub first_bad_frame: Option<u64>,
    pub longest_silence: u64,
}

impl MonitorReport {
    fn callback(&mut self, late: Duration, interval: Duration) {
        // An immediate catch-up call still missed its own scheduled period.
        self.missed_periods += u64::from(late >= PERIOD);
        self.max_lateness = self.max_lateness.max(late);
        self.max_interval = self.max_interval.max(interval);
    }

    /// The source and render clocks can drift. Reconcile the former with
    /// the WAV, allowing only the measured ring and filter tail, plus at
    /// most one camera block between the two stop commands.
    pub fn verified(&self, requested_frames: u64, wav_frames: u64) -> bool {
        let received = self.source_frames + self.queued_frames;
        self.checked_windows > 0
            && self.bad_windows == 0
            && self.longest_silence < BLOCK as u64
            && self.rebuffer_frames == 0
            && self.max_lateness < PERIOD * 2
            && received >= requested_frames
            && received <= wav_frames
            && wav_frames - received <= 1600
    }
}

// The two generated pilots complete 22 and 44 cycles in 50 ms. Measure
// each bin on each channel independently of oscillator phase. A final
// partial window reuses the last 50 ms in circular order, which changes
// phase only. Keep no other samples.
fn amplitude(samples: &[[f32; 2]; WINDOW], side: usize, hz: f64) -> f64 {
    let factor = 2. * (TAU * hz / 48000.).cos();
    let (mut a, mut b) = (0., 0.);
    for pair in samples {
        (a, b) = (f64::from(pair[side]) + factor * a - b, a);
    }
    (a * a + b * b - factor * a * b).sqrt() * (2. / WINDOW as f64)
}

struct Pilots {
    tail: [[f32; 2]; WINDOW],
    quiet: [u64; 2],
    report: MonitorReport,
}

impl Pilots {
    fn new() -> Self {
        Self {
            tail: [[0.; 2]; WINDOW],
            quiet: [0; 2],
            report: MonitorReport::default(),
        }
    }

    fn check(&mut self) {
        // Allow for the sync pulse and deterministic broadband stress.
        let gain = f64::from(START_PERCENT) * 0.01;
        let mut good = true;
        for side in 0..2 {
            let own = amplitude(&self.tail, side, [440., 880.][side]);
            let opposite = amplitude(&self.tail, side, [880., 440.][side]);
            good &= own >= 0.012 * gain && own >= 1.25 * opposite;
        }
        let r = &mut self.report;
        r.checked_windows += 1;
        if !good {
            r.first_bad_frame
                .get_or_insert(r.rendered_frames - WINDOW as u64);
            r.bad_windows += 1;
        }
    }

    fn observe(&mut self, block: &[f32; 2 * BLOCK], source: u64) {
        self.report.source_frames = source;
        // Ignore preview, including the prefix of the callback containing
        // the boundary. The drift filter can interpolate across one frame.
        let skip = BLOCK.saturating_sub(source as usize);
        for pair in block.chunks_exact(2).skip(skip) {
            let pos = self.report.rendered_frames as usize % WINDOW;
            self.tail[pos].copy_from_slice(pair);
            for (count, x) in self.quiet.iter_mut().zip(pair) {
                *count = if *x == 0. { *count + 1 } else { 0 };
                self.report.longest_silence = self.report.longest_silence.max(*count);
            }
            self.report.rendered_frames += 1;
            if pos + 1 == WINDOW {
                self.check();
            }
        }
    }

    fn finish(mut self) -> MonitorReport {
        if self.report.rendered_frames > WINDOW as u64
            && !self.report.rendered_frames.is_multiple_of(WINDOW as u64)
        {
            self.check();
        }
        self.report
    }
}

pub struct MonitorAudit {
    control: Arc<Control>,
    finish: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<Result<MonitorReport, &'static str>>>,
}

impl MonitorAudit {
    pub(crate) fn start(
        format: Format,
        route: ChannelRoute,
        attach: impl FnOnce(Feed) -> Result<(), &'static str>,
    ) -> Result<Self, &'static str> {
        if format.rate != 48000 || format.channels != 2 {
            return Err(STALE);
        }
        let (feed, mut output) = pair(format, route);
        let control = feed.control.clone();
        let finish = Arc::new(AtomicBool::new(false));
        let done = finish.clone();
        attach(feed)?;
        let worker = thread::Builder::new()
            .name("Silent monitor check".into())
            .spawn(move || {
                let mut pilots = Pilots::new();
                let mut playing = false;
                output.control.enable();
                let mut next = Instant::now();
                let mut previous = next;
                while !done.load(Ordering::Acquire) && !output.control.stopped() {
                    let tick = Instant::now();
                    pilots.report.callback(tick.saturating_duration_since(next), tick - previous);
                    previous = tick;
                    let now = output.control.clock();
                    output.control.checked.store(now, Ordering::Relaxed);
                    let mut block = [0.0f32; 2 * BLOCK];
                    output.render(&mut block, now);
                    if !output.buffering {
                        playing = true;
                        let (source, _) = output.playback.audit_position();
                        let preview = output.control.recording_offset.load(Ordering::Acquire);
                        pilots.observe(&block, source.saturating_sub(preview));
                    } else if playing {
                        if pilots.report.rebuffer_frames < 12 * BLOCK as u64 {
                            println!("Monitor rebuffering at {now} ms, {} frames available, last input {} ms ago",
                                output.rx.slots(), now.saturating_sub(output.control.written.load(Ordering::Relaxed)));
                        }
                        pilots.report.rebuffer_frames += BLOCK as u64;
                    }
                    next += PERIOD;
                    thread::sleep(next.saturating_duration_since(Instant::now()));
                }
                let (_, ahead) = output.playback.audit_position();
                pilots.report.queued_frames = output.rx.slots() as u64 + ahead;
                let stopped = output.control.stopped();
                output.control.stop();
                if stopped { Err(STALE) } else { Ok(pilots.finish()) }
            })
            .map_err(|_| OPEN)?;
        Ok(Self {
            control,
            finish,
            worker: Some(worker),
        })
    }

    pub fn finish(mut self) -> Result<MonitorReport, &'static str> {
        // Finish between callbacks. Muting part-way through render would
        // count a synthetic block of zeroes at the end of every such race.
        self.finish.store(true, Ordering::Release);
        self.worker.take().unwrap().join().map_err(|_| STALE)?
    }
}

impl Drop for MonitorAudit {
    fn drop(&mut self) {
        self.control.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pilot(i: usize, ppm: i32) -> [f32; 2] {
        let t = i as f64 / 48_000. * (1. + f64::from(ppm) * 1e-6);
        let sync = if t.fract() < 0.1 {
            0.36 * (TAU * 1000. * t).sin()
        } else {
            0.
        };
        [440., 880.].map(|freq| (sync + 0.04 * (TAU * freq * t).sin()) as f32)
    }

    fn block(tick: usize) -> [f32; 2 * BLOCK] {
        std::array::from_fn(|i| {
            pilot(tick * BLOCK + i / 2, 0)[i % 2] * f32::from(START_PERCENT) * 0.01
        })
    }

    #[test]
    fn a_good_preview_and_first_half_cannot_mask_later_silence_swap_or_fold() {
        for fault in 0..4 {
            let mut check = Pilots::new();
            check.observe(&block(0), 0);
            assert_eq!(check.report.rendered_frames, 0);
            for tick in 0..100 {
                let mut b = block(tick);
                if tick >= 50 {
                    for pair in b.chunks_exact_mut(2) {
                        match fault {
                            0 => pair[1] = 0.,
                            1 => pair.swap(0, 1),
                            2 => pair.fill((pair[0] + pair[1]) * 0.5),
                            _ => (),
                        }
                    }
                }
                check.observe(&b, ((tick + 1) * BLOCK) as u64);
            }
            let report = check.finish();
            assert_eq!(report.checked_windows, 20);
            assert_eq!(report.verified(48000, 48000), fault == 3, "{report:?}");
            if fault < 3 {
                assert_eq!(report.bad_windows, 10);
                assert_eq!(report.first_bad_frame, Some(24000));
            }
        }
    }

    #[test]
    fn catch_up_never_hides_a_late_callback_or_unexplained_missing_samples() {
        let mut check = Pilots::new();
        for tick in 0..5 {
            check.observe(&block(tick), ((tick + 1) * BLOCK) as u64);
        }
        let mut report = check.finish();
        report.queued_frames = 1600;
        assert!(report.verified(4000, 4000));
        assert!(report.verified(4000, 5600));
        assert!(!report.verified(4001, 4001));
        assert!(!report.verified(4000, 5601));
        assert!(!report.verified(3000, 3999));
        report.callback(PERIOD, PERIOD * 2);
        assert_eq!(report.missed_periods, 1);
        assert!(report.verified(4000, 4000));
        for late in (0..=5).rev() {
            report.callback(
                PERIOD * late,
                if late == 5 {
                    PERIOD * 6
                } else {
                    Duration::ZERO
                },
            );
        }
        assert_eq!(report.missed_periods, 6);
        assert_eq!(report.max_lateness, PERIOD * 5);
        assert_eq!(report.max_interval, PERIOD * 6);
        assert!(!report.verified(4000, 4000));
    }

    #[test]
    fn first_recording_block_has_an_exact_source_offset_and_bounded_filter_tail() {
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let route = ChannelRoute::Pair { left: 1, right: 2 };
        let (mut feed, mut output) = pair(format, route);
        feed.control.enable();
        feed.push(format, route, &[0.; 1600 * 2]);
        for i in 0..3 {
            feed.mark_recording();
            let samples: Vec<_> = (i * 1600..(i + 1) * 1600)
                .flat_map(|j| pilot(j, 0))
                .collect();
            feed.push(format, route, &samples);
        }
        let preview = feed.control.recording_offset.load(Ordering::Acquire);
        assert_eq!(preview, 1600);
        let mut check = Pilots::new();
        for _ in 0..12 {
            let mut samples = [0.; 2 * BLOCK];
            output.render(&mut samples, feed.control.clock());
            let (source, _) = output.playback.audit_position();
            check.observe(&samples, source.saturating_sub(preview));
        }
        let mut report = check.finish();
        report.queued_frames = output.rx.slots() as u64 + output.playback.audit_position().1;
        assert_eq!(report.rendered_frames, 4160);
        assert_eq!(report.checked_windows, 2);
        assert_eq!(report.queued_frames, 640);
        assert!(report.verified(4800, 4800), "{report:?}");
    }

    #[test]
    fn tail_silence_is_caught_even_inside_a_partial_window() {
        let mut check = Pilots::new();
        for tick in 0..5 {
            check.observe(&block(tick), ((tick + 1) * BLOCK) as u64);
        }
        check.observe(&[0.; 2 * BLOCK], 2880);
        let report = check.finish();
        assert_eq!(report.checked_windows, 2);
        assert_eq!(report.longest_silence, BLOCK as u64);
        assert!(!report.verified(2880, 2880));
    }

    #[test]
    fn stress_pilots_survive_sync_pulses_and_the_full_drift_range() {
        for ppm in [-500, 500] {
            let mut check = Pilots::new();
            let mut noise = 17_u32;
            for tick in 0..11000 {
                let mut samples = [0.; 2 * BLOCK];
                for (i, pair) in samples.chunks_exact_mut(2).enumerate() {
                    for (out, value) in pair.iter_mut().zip(pilot(tick * BLOCK + i, ppm)) {
                        noise ^= noise << 13;
                        noise ^= noise >> 17;
                        noise ^= noise << 5;
                        let stress = (noise as f32 / 2147483648. - 1.) * 0.065;
                        *out = (value + stress) * f32::from(START_PERCENT) * 0.01;
                    }
                }
                check.observe(&samples, ((tick + 1) * BLOCK) as u64);
            }
            let report = check.finish();
            assert_eq!(report.bad_windows, 0, "{report:?}");
        }
    }
}
