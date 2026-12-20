use super::*;
use crate::{
    ChannelRoute, Format,
    headphones::{MAX_PERCENT, pair},
};
use rtrb::RingBuffer;
use std::sync::atomic::Ordering;

#[test]
fn unity_is_exact_and_a_stale_filter_cannot_replay_or_survive_a_rebuffer() {
    let mut playback = Playback::new();
    let (mut tx, mut rx) = RingBuffer::new(2048);
    let sample = |i| (i as f32 / 2048.0) - 0.25;
    for i in 0..2048 {
        tx.push(Frame {
            at: 0,
            pair: [sample(i), -sample(i)],
        })
        .unwrap();
    }
    assert!(playback.ready(48000, 1024, rx.slots()));
    for i in 0..1024 {
        assert_eq!(playback.next(&mut rx, 0), Some([sample(i), -sample(i)]));
    }
    // Newly arriving input cannot freshen the old history.
    while rx.pop().is_ok() {}
    for _ in 0..512 {
        tx.push(Frame {
            at: 300,
            pair: [-0.5, 0.5],
        })
        .unwrap();
    }
    assert_eq!(playback.next(&mut rx, 300), None);
    assert!(!playback.ready(48000, 512, rx.slots()));
    assert!(playback.ready(48000, 256, rx.slots()));
    assert_eq!(playback.next(&mut rx, 300), Some([-0.5, 0.5]));
}

#[test]
fn matched_clocks_stay_at_unity_and_a_sustained_error_is_bounded() {
    let mut clock = Clock::default();
    for _ in 0..2000 {
        assert_eq!(clock.advance(48000, 512, 1536), SCALE);
    }
    for (depth, bound) in [(7200, 500.), (512, -500.)] {
        for _ in 0..5000 {
            let old = clock.ppm;
            clock.advance(48000, 512, depth);
            assert!((clock.ppm - old).abs() <= 25. * 512. / 48000. + 1e-10);
            assert!(clock.ppm.abs() <= 500.);
        }
        assert_eq!(clock.ppm, bound);
    }
}

#[test]
fn phase_sweep_matches_a_continuous_tone_on_both_channels() {
    let mut playback = Playback::new();
    let (mut tx, mut rx) = RingBuffer::new(8192);
    for (rate, hz) in [(48000., 1000.), (48000., 18000.), (44100., 20000.)] {
        let omega = 2. * PI * hz / rate;
        playback.phase = LOOKAHEAD;
        playback.step = SCALE + 500;
        playback.oldest = None;
        for i in 0..4096 {
            let t = omega * f64::from(i);
            tx.push(Frame {
                at: 0,
                pair: [t.cos() as f32, t.sin() as f32],
            })
            .unwrap();
        }
        let mut max = 0f64;
        let mut sum = 0f64;
        for i in 0..4000 {
            let [l, r] = playback.next(&mut rx, 0).unwrap();
            if i >= 2000 {
                let t = omega * (f64::from(i + 1) * 1.0005 - 1.);
                let err = (f64::from(l) - t.cos()).powi(2) + (f64::from(r) - t.sin()).powi(2);
                max = max.max(err);
                sum += err;
            }
        }
        println!(
            "{rate} Hz, {hz} Hz tone, fractional phase sweep, peak vector error {:.6}, RMS error {:.2} dB",
            max.sqrt(),
            10. * (sum / 2000.).log10()
        );
        assert!(max.sqrt() < 0.00025, "error {} at {hz}", max.sqrt());
        while rx.pop().is_ok() {}
    }
}

fn simulate(rate: u32, packet: usize, block: usize, seconds: usize, ppm: i32) {
    let format = Format { rate, channels: 2 };
    let route = ChannelRoute::Pair { left: 1, right: 2 };
    let (mut feed, mut output) = pair(format, route);
    feed.control.enable();
    feed.control.volume.store(MAX_PERCENT, Ordering::Relaxed);
    let hz = rate as usize;
    // A 1 kHz quadrature pair detects silence, amplitude changes, phase
    // reversals and sample jumps without recording or retaining the audio.
    let omega = 2. * PI * 1000. / f64::from(rate);
    let tone: Vec<_> = (0..hz / 1000)
        .map(|i| {
            let t = omega * i as f64;
            [0.5 * t.cos() as f32, 0.5 * t.sin() as f32]
        })
        .collect();
    let (s, c) = omega.sin_cos();
    let mut input = Vec::with_capacity(packet * 2);
    let mut out = vec![0.; block * 2];
    let mut sent = 0;
    let mut played = 0;
    let mut old: Option<[f64; 2]> = None;
    let mut max_error = 0f64;
    let mut max_radius_error = 0f64;
    let mut low = usize::MAX;
    let mut high = 0;
    let mut max_ppm = 0f64;
    for tick in 1..=seconds * hz / block {
        // Independent integral capture and playout clocks with up to 2 ms
        // of deterministic delivery jitter and whole-block arrivals.
        let due =
            (tick as u64 * block as u64 * (SCALE as i64 + i64::from(ppm)) as u64 / SCALE) as usize;
        let jitter = ((tick - 1) * 997 % 201) * hz / 100_000;
        let due = due.saturating_sub(jitter);
        let now = feed.control.clock();
        feed.control.checked.store(now, Ordering::Relaxed);
        while sent + packet <= due {
            input.clear();
            for i in sent..sent + packet {
                input.extend(tone[i % tone.len()]);
            }
            feed.push(format, route, &input);
            sent += packet;
        }
        high = high.max(output.rx.slots());
        let before = output.playback.clock.ppm;
        output.render::<f32>(&mut out, now);
        assert!(!feed.control.stopped(), "stopped after {played} frames");
        if output.buffering {
            assert_eq!(played, 0, "mid-run underrun at {tick}");
            assert!(out.iter().all(|&x| x == 0.));
            continue;
        }
        let after = output.playback.clock.ppm;
        assert!((after - before).abs() <= SLEW_PER_SECOND * block as f64 / f64::from(rate) + 1e-9);
        max_ppm = max_ppm.max(after.abs());
        low = low.min(output.rx.slots());
        for frame in out.chunks_exact(2) {
            played += 1;
            if played < hz / 20 {
                continue; // initial gain ramp
            }
            let x = f64::from(frame[0]) * 8.;
            let y = f64::from(frame[1]) * 8.;
            max_radius_error = max_radius_error.max((x * x + y * y - 1.).abs());
            if let Some([l, r]) = old {
                max_error =
                    max_error.max((x - c * l + s * r).powi(2) + (y - s * l - c * r).powi(2));
            }
            old = Some([x, y]);
        }
    }
    let used = sent - output.rx.slots() - TAPS / 2;
    let actual = (used as f64 / played as f64 - 1.) * 1e6;
    println!(
        "{rate} Hz, {packet}->{block} frames, {seconds} s, {ppm:+} ppm, {played} played, mean {actual:+.2} ppm, max {max_ppm:.1} ppm, queue {:.2}..{:.2} ms, max complex step error {:.6}, max power error {max_radius_error:.6}",
        1000. * low as f64 / f64::from(rate),
        1000. * high as f64 / f64::from(rate),
        max_error.sqrt()
    );
    assert!(played >= (seconds - 1) * hz);
    assert!(low > 0 && high < hz * 150 / 1000);
    assert!(max_ppm <= MAX_PPM);
    assert!(max_radius_error < 0.0005);
    assert!(max_error.sqrt() < 0.0008);
    assert!(actual * f64::from(ppm) > 0.);
    if seconds >= 600 {
        assert!((actual - f64::from(ppm)).abs() < 30.);
    }
}

#[test]
fn bounded_correction_tracks_faster_and_slower_capture() {
    for ppm in [-350, 350] {
        simulate(8000, 96, 80, 20, ppm);
    }
}

#[test]
#[ignore = "accelerated ten-minute stereo monitor stress in each direction"]
fn ten_minute_headphone_drift() {
    for ppm in [-250, 250] {
        simulate(48000, 576, 512, 600, ppm);
        simulate(48000, 1536, 1024, 600, ppm);
    }
}
