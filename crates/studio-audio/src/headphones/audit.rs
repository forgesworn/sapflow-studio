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

/// Approximate a playback callback on this generated clock only. Leave
/// capture, UI and real CPAL playback at their existing priorities.
#[cfg(target_os = "macos")]
fn playback_priority() -> Result<(), &'static str> {
    use libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE;
    // SAFETY: the call changes only this dedicated worker. Both arguments
    // are valid by value. The thread exits when this audit ends.
    if unsafe { libc::pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) } == 0 {
        Ok(())
    } else {
        Err("Could not set scheduling priority for the silent monitor check.")
    }
}

// Use the same sort of periodic deadline as an output device. The
// generated worker has no HAL callback to schedule it. One preemptible
// half millisecond of computation every ten milliseconds, with a 1 ms
// constraint. Do not raise the priority of the app, test driver, or I/O.
#[cfg(target_os = "macos")]
#[allow(deprecated)] // One Mach timebase query via the existing locked libc ABI.
fn playback_deadline() -> Result<(), &'static str> {
    let error = "Could not schedule the silent monitor on its 10 ms deadline.";
    let mut scale = libc::mach_timebase_info { numer: 0, denom: 0 };
    // SAFETY: the Mach call initialises the supplied, correctly sized
    // structure. Use the existing Darwin ABI binding for this audit.
    let status = unsafe { libc::mach_timebase_info(&mut scale) };
    if status != 0 || scale.numer == 0 || scale.denom == 0 {
        return Err(error);
    }
    let ticks = |ns: u64| {
        u32::try_from(ns * u64::from(scale.denom) / u64::from(scale.numer))
            .ok()
            .filter(|&n| n > 0)
            .ok_or(error)
    };
    let mut policy = libc::thread_time_constraint_policy {
        period: ticks(PERIOD.as_nanos() as u64)?,
        computation: ticks(500_000)?,
        constraint: ticks(1_000_000)?,
        preemptible: 1,
    };
    // SAFETY: the thread port is borrowed from the live calling thread.
    // The policy and word count are the matching Darwin ABI pair and
    // thread_policy_set copies the fields synchronously.
    let result = unsafe {
        libc::thread_policy_set(
            libc::pthread_mach_thread_np(libc::pthread_self()),
            libc::THREAD_TIME_CONSTRAINT_POLICY as libc::thread_policy_flavor_t,
            std::ptr::from_mut(&mut policy).cast(),
            libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT,
        )
    };
    if result == 0 { Ok(()) } else { Err(error) }
}

#[derive(Clone, Copy)]
struct Timing {
    at_ms: u64,
    available: usize,
    input_age_ms: u64,
    lateness: Duration,
    interval: Duration,
}

impl Timing {
    fn print(self, event: &str) {
        println!(
            "Monitor {event} at {} ms, {} frames available, last input {} ms ago, late {:?}, interval {:?}",
            self.at_ms, self.available, self.input_age_ms, self.lateness, self.interval
        );
    }
}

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
    pub rebuffer_events: u64,
    pub longest_rebuffer_frames: u64,
    pub last_rebuffer_ms: Option<u64>,
    pub max_input_age_ms: u64,
    pub missed_periods: u64,
    pub max_lateness: Duration,
    pub max_interval: Duration,
    pub checked_windows: u64,
    pub bad_windows: u64,
    pub first_bad_frame: Option<u64>,
    pub longest_silence: u64,
}

impl MonitorReport {
    fn starved(&mut self, timing: Timing, consecutive: &mut u64) {
        self.rebuffer_events += u64::from(*consecutive == 0);
        *consecutive += BLOCK as u64;
        self.rebuffer_frames += BLOCK as u64;
        self.longest_rebuffer_frames = self.longest_rebuffer_frames.max(*consecutive);
        self.last_rebuffer_ms = Some(timing.at_ms);
    }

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
        // Do not expose the feed to capture until the callback clock
        // is live. A recording may begin on the very next input block.
        let (ready, started) = std::sync::mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("Silent monitor check".into())
            .spawn(move || {
                #[cfg(target_os = "macos")]
                if let Err(error) = playback_priority() {
                    output.control.stop();
                    return Err(error);
                }
                let mut pilots = Pilots::new();
                let mut playing = false;
                // Keep logging off the playback clock, including on failure.
                let mut rebuffer = [None; 12];
                let mut consecutive = 0;
                let mut worst = None;
                #[cfg(target_os = "macos")]
                if let Err(error) = playback_deadline() {
                    output.control.stop();
                    return Err(error);
                }
                output.control.enable();
                ready.send(()).map_err(|_| STALE)?;
                let mut next = Instant::now();
                let mut previous = next;
                while !done.load(Ordering::Acquire) && !output.control.stopped() {
                    let tick = Instant::now();
                    let now = output.control.clock();
                    let timing = Timing {
                        at_ms: now,
                        available: output.rx.slots(),
                        input_age_ms: now
                            .saturating_sub(output.control.written.load(Ordering::Relaxed)),
                        lateness: tick.saturating_duration_since(next),
                        interval: tick - previous,
                    };
                    if timing.lateness >= PERIOD && timing.lateness > pilots.report.max_lateness {
                        worst = Some(timing);
                    }
                    pilots.report.callback(timing.lateness, timing.interval);
                    if playing {
                        pilots.report.max_input_age_ms =
                            pilots.report.max_input_age_ms.max(timing.input_age_ms);
                    }
                    previous = tick;
                    output.control.checked.store(now, Ordering::Relaxed);
                    let mut block = [0.0f32; 2 * BLOCK];
                    output.render(&mut block, now);
                    if !output.buffering {
                        playing = true;
                        consecutive = 0;
                        let (source, _) = output.playback.audit_position();
                        let preview = output.control.recording_offset.load(Ordering::Acquire);
                        pilots.observe(&block, source.saturating_sub(preview));
                    } else if playing {
                        // Sample the start of distinct interruptions. Still
                        // count every silent output period, even after 12.
                        if consecutive == 0 {
                            let index = pilots.report.rebuffer_events as usize;
                            if let Some(slot) = rebuffer.get_mut(index) {
                                *slot = Some(timing);
                            }
                        }
                        pilots.report.starved(timing, &mut consecutive);
                    }
                    // Retain every original deadline, even when behind.
                    next += PERIOD;
                    if let Some(wait) = next.checked_duration_since(Instant::now()) {
                        thread::sleep(wait);
                    }
                }
                let (_, ahead) = output.playback.audit_position();
                pilots.report.queued_frames = output.rx.slots() as u64 + ahead;
                let stopped = output.control.stopped();
                output.control.stop();
                for timing in rebuffer.into_iter().flatten() {
                    timing.print("rebuffering");
                }
                if let Some(timing) = worst {
                    timing.print("worst missed period");
                }
                if stopped {
                    Err(STALE)
                } else {
                    Ok(pilots.finish())
                }
            })
            .map_err(|_| OPEN)?;
        match started.recv_timeout(Duration::from_secs(2)) {
            Ok(()) => attach(feed)?,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(worker.join().ok().and_then(Result::err).unwrap_or(OPEN));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Err(OPEN),
        }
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

    #[cfg(target_os = "macos")]
    #[test]
    fn silent_playback_uses_an_interactive_worker() {
        use libc::qos_class_t::*;
        thread::spawn(|| {
            playback_priority().unwrap();
            let mut class = QOS_CLASS_UNSPECIFIED;
            let mut priority = 0;
            // SAFETY: the current thread remains alive, and both output
            // pointers refer to distinct, correctly sized stack variables.
            let result = unsafe {
                libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut priority)
            };
            assert_eq!(result, 0);
            assert!(matches!(class, QOS_CLASS_USER_INTERACTIVE));
            assert_eq!(priority, 0);
        })
        .join()
        .unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn dedicated_worker_has_a_bounded_periodic_budget() {
        thread::spawn(|| {
            playback_priority().unwrap();
            playback_deadline().unwrap();
            let mut policy = libc::thread_time_constraint_policy {
                period: 0,
                computation: 0,
                constraint: 0,
                preemptible: 0,
            };
            let mut count = libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT;
            let mut default = 0;
            // SAFETY: all pointers refer to independent writable values;
            // the requested type and size match this policy.
            let status = unsafe {
                libc::thread_policy_get(
                    libc::pthread_mach_thread_np(libc::pthread_self()),
                    libc::THREAD_TIME_CONSTRAINT_POLICY as libc::thread_policy_flavor_t,
                    std::ptr::from_mut(&mut policy).cast(),
                    &mut count,
                    &mut default,
                )
            };
            assert_eq!(status, 0);
            assert_eq!(default, 0);
            assert_eq!(count, libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT);
            assert!(policy.computation > 0);
            assert_eq!(policy.period, policy.constraint * 10);
            assert_eq!(policy.constraint, policy.computation * 2);
        })
        .join()
        .unwrap();
    }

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
    fn rebuffer_summary_includes_periods_beyond_the_timing_samples() {
        let mut report = MonitorReport::default();
        let mut at_ms = 0;
        for n in 1..=20 {
            let mut consecutive = 0;
            for _ in 0..n {
                at_ms += 10;
                report.starved(
                    Timing {
                        at_ms,
                        available: 444,
                        input_age_ms: 32,
                        lateness: Duration::ZERO,
                        interval: PERIOD,
                    },
                    &mut consecutive,
                );
            }
            at_ms += 250;
        }
        assert_eq!(report.rebuffer_frames, 210 * BLOCK as u64);
        assert_eq!(report.rebuffer_events, 20);
        assert_eq!(report.longest_rebuffer_frames, 20 * BLOCK as u64);
        assert_eq!(report.last_rebuffer_ms, Some(at_ms - 250));
        assert!(!report.verified(0, 0));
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
    fn capture_can_record_on_the_first_callback_after_attach() {
        let format = Format {
            rate: 48_000,
            channels: 2,
        };
        let route = ChannelRoute::Pair { left: 1, right: 2 };
        let mut keep = None;
        let monitor = MonitorAudit::start(format, route, |mut feed| {
            assert!(feed.control.ready.load(Ordering::Acquire));
            feed.mark_recording();
            feed.push(format, route, &[0.25; 2 * BLOCK]);
            keep = Some(feed);
            Ok(())
        })
        .unwrap();
        let report = monitor.finish().unwrap();
        assert_eq!(report.source_frames + report.queued_frames, BLOCK as u64);
        drop(keep);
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
