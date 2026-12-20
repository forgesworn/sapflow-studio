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
    assert!(playback.ready(48000, 1024, rx.slots(), 2048));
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
    assert!(!playback.ready(48000, 512, rx.slots(), 512));
    assert!(playback.ready(48000, 256, rx.slots(), 512));
    assert_eq!(playback.next(&mut rx, 300), Some([-0.5, 0.5]));
}

#[test]
fn matched_clocks_stay_at_unity_and_a_sustained_error_is_bounded() {
    let mut clock = Clock::default();
    for _ in 0..2000 {
        assert_eq!(clock.advance(48000, 512, 1536, 512), SCALE);
    }
    for (depth, bound) in [(7200, 500.), (512, -500.)] {
        for _ in 0..5000 {
            let old = clock.ppm;
            clock.advance(48000, 512, depth, 512);
            assert!((clock.ppm - old).abs() <= 25. * 512. / 48000. + 1e-10);
            assert!(clock.ppm.abs() <= 500.);
        }
        assert_eq!(clock.ppm, bound);
    }
}

#[test]
fn small_mixer_keeps_its_startup_latency_and_unity_clock() {
    let format = Format {
        rate: 48_000,
        channels: 2,
    };
    let route = ChannelRoute::Pair { left: 1, right: 2 };
    let (mut feed, mut output) = pair(format, route);
    feed.control.enable();
    let input = [0.5, -0.25].repeat(256);
    let mut block = [0_f32; 512];
    for tick in 1..=2000 {
        let now = feed.control.clock();
        feed.control.checked.store(now, Ordering::Relaxed);
        feed.push(format, route, &input);
        output.render(&mut block, now);
        assert!(!feed.control.stopped());
        assert_eq!(output.buffering, tick < 6);
        if tick >= 6 {
            assert_eq!(output.playback.step, SCALE);
            assert_eq!(output.rx.slots(), 5 * 256 - TAPS / 2);
        }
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
        simulate(48000, 1600, 480, 600, ppm);
        simulate(48000, 2048, 480, 600, ppm);
    }
}

#[test]
fn camera_catches_up_after_adjacent_late_blocks_without_a_monitor_refill() {
    let format = Format {
        rate: 48_000,
        channels: 2,
    };
    let route = ChannelRoute::Pair { left: 1, right: 2 };
    for ppm in [-250, 0, 250] {
        let (mut feed, mut output) = pair(format, route);
        feed.control.enable();
        let input = [0.5, -0.25].repeat(1600);
        let mut block = [0_f32; 960];
        // Independent clocks in microseconds. One late camera block at
        // startup, then two adjacent late blocks 90 s into the show. The
        // camera catches up in order, without losing any input samples.
        let at = |i: i64| 1000 + i * 1600 * 1_000_000_000_000 / (48_000 * (1_000_000 + ppm));
        let delivered = |i| match i {
            28 => at(27) + 65_000,
            2701 => at(2700) + 64_000,
            2702 => at(2700) + 129_000,
            _ => at(i),
        };
        let (mut sent, mut last, mut started) = (0, 0, false);
        let mut least = usize::MAX;
        let mut peak = 0;
        for tick in 0..=9200 {
            let time = tick * 10_000;
            let now = feed.control.clock();
            feed.control.checked.store(now, Ordering::Relaxed);
            while delivered(sent) <= time {
                feed.push(format, route, &input);
                last = last.max(delivered(sent));
                sent += 1;
            }
            let available = output.rx.slots();
            peak = peak.max(available);
            output.render(&mut block, now);
            assert!(!feed.control.stopped());
            if !started {
                assert_eq!(output.buffering, sent < 3);
                if output.buffering {
                    continue;
                }
                started = true;
            }
            assert!(
                !output.buffering,
                "{ppm} ppm, {time} us, {available} frames, input age {} us",
                time - last
            );
            least = least.min(available);
            assert!(block.chunks_exact(2).all(|p| p[0] > 0. && p[1] < 0.));
        }
        assert!(started && peak <= 120 * 48);
        println!("camera {ppm:+} ppm, before callback {least}..{peak} frames");
    }
}

#[test]
fn programme_monitor_survives_bunched_pictures_without_delaying_small_audio_blocks() {
    let format = Format {
        rate: 48_000,
        channels: 2,
    };
    let route = ChannelRoute::Pair { left: 1, right: 2 };
    for packet in [480, 1600, 2048] {
        let (feed, mut output) = pair(format, route);
        let mut feed = feed.for_programme();
        feed.control.enable();
        let input = [0.5, -0.25].repeat(packet);
        let (mut sent, mut started, mut peak) = (0, false, 0);
        let mut block = [0_f32; 960];
        for tick in 0..1500 {
            let now = feed.control.clock();
            feed.control.checked.store(now, Ordering::Relaxed);
            // One expensive picture then a catch-up turn. The 96th
            // block of 1600 frames lands at 3268 ms instead of 3200.
            while sent <= tick * 480 {
                if packet >= 1600 && sent >= 153600 && tick < 327 {
                    break;
                }
                feed.push(format, route, &input);
                sent += packet;
            }
            peak = peak.max(output.rx.slots());
            output.render(&mut block, now);
            assert!(!feed.control.stopped());
            if !started {
                if output.buffering {
                    continue;
                }
                assert!(tick <= if packet == 480 { 4 } else { 10 });
                started = true;
            }
            assert!(!output.buffering, "{packet} frames, callback {tick}");
            assert!(block.chunks_exact(2).all(|p| p[0] > 0. && p[1] < 0.));
        }
        assert!(started && peak <= 150 * 48);
    }
}

// The picture encoder holds one callback 90 seconds into the programme.
// Catch up in order. The delayed packet starts on its own capture clock,
// so a slow input sees the same interruption as a matched one.
fn late_programme_packet(packet: usize, ppm: i64, delay_ms: usize) {
    let format = Format {
        rate: 48_000,
        channels: 2,
    };
    let route = ChannelRoute::Pair { left: 1, right: 2 };
    let (feed, mut output) = pair(format, route);
    let mut feed = feed.for_programme();
    feed.control.enable();
    let input = [0.5, -0.25].repeat(packet);
    let mut block = [0_f32; 960];
    let due = |at: usize| (at as i64 * (1_000_000 + ppm) / 1_000_000) as usize;
    let delayed = 90 * 48_000 / packet * packet;
    let (mut sent, mut played, mut peak, mut max_step) = (0, 0, 0, 0);
    let mut minimum = usize::MAX;
    for tick in 0..=9200 {
        let at = tick * 480;
        let now = feed.control.clock();
        feed.control.checked.store(now, Ordering::Relaxed);
        while sent <= due(at) {
            if sent == delayed && sent > due(at.saturating_sub(delay_ms * 48)) {
                break;
            }
            feed.push(format, route, &input);
            sent += packet;
        }
        let available = output.rx.slots();
        peak = peak.max(available);
        let before = output.playback.clock.ppm;
        output.render(&mut block, now);
        assert!(!feed.control.stopped());
        if played == 0 {
            let initial = if packet == 1600 { 4 } else { 3 };
            assert_eq!(output.buffering, sent < initial * packet);
            if output.buffering {
                continue;
            }
        }
        assert!(
            !output.buffering,
            "{packet} frames, {ppm:+} ppm, callback {tick}, {available} available"
        );
        assert!(block.chunks_exact(2).all(|p| p[0] > 0. && p[1] < 0.));
        played += 480;
        minimum = minimum.min(output.rx.slots());
        let correction = output.playback.clock.ppm;
        assert!((correction - before).abs() <= SLEW_PER_SECOND / 100. + 1e-9);
        assert!(correction.abs() <= MAX_PPM);
        if due(at) < delayed {
            max_step = max_step.max(output.playback.step.abs_diff(SCALE));
            if ppm == 0 {
                assert_eq!(sent - output.rx.slots(), played + TAPS / 2);
            }
        }
    }
    println!(
        "programme {packet} frames at {ppm:+} ppm, {delay_ms} ms late, queue {minimum}..{peak}, pre-stall peak {max_step} ppm"
    );
    assert!(played > 91 * 48_000 && sent > delayed + packet);
    assert!(minimum > 0 && peak <= 150 * 48);
    if ppm == 0 {
        assert_eq!(max_step, 0, "matched clocks must stay at unity");
    } else {
        let used = sent - output.rx.slots() - TAPS / 2;
        assert!((used as f64 - played as f64) * ppm as f64 > 0.);
    }
}

#[test]
fn programme_matched_clocks_keep_their_reserve_until_a_late_picture() {
    late_programme_packet(1600, 0, 71);
    late_programme_packet(2048, 0, 68);
}

#[test]
fn programme_drift_correction_survives_a_late_picture() {
    for ppm in [-250, 250] {
        late_programme_packet(1600, ppm, 68);
        late_programme_packet(2048, ppm, 68);
    }
}

#[test]
fn a_late_headphone_callback_does_not_stop_large_block_capture() {
    let format = Format {
        rate: 48_000,
        channels: 2,
    };
    let route = ChannelRoute::Pair { left: 1, right: 2 };
    for packet in [1600, 2048] {
        for ppm in [-500_i64, 500] {
            let (mut feed, mut output) = pair(format, route);
            feed.control.enable();
            let input = [0.5, -0.25].repeat(packet);
            let mut sent = 0;
            let mut started = false;
            let mut high = 0;
            let mut out = [0_f32; 960];
            for tick in 0..1200 {
                let now = feed.control.clock();
                feed.control.checked.store(now, Ordering::Relaxed);
                let due = ((tick * 480) as i64 * (1_000_000 + ppm) / 1_000_000) as usize;
                while sent + packet <= due {
                    feed.push(format, route, &input);
                    sent += packet;
                }
                high = high.max(output.rx.slots());
                // A 60 ms output scheduler stall does not delay input.
                if (300..306).contains(&tick) {
                    continue;
                }
                output.render(&mut out, now);
                assert!(
                    !feed.control.stopped(),
                    "{packet} at {ppm} ppm stopped at tick {tick}"
                );
                if started {
                    assert!(!output.buffering, "rebuffer at {tick}");
                    assert!(out.chunks_exact(2).all(|p| p[0] > 0. && p[1] < 0.));
                }
                started |= !output.buffering;
            }
            assert!(started && sent > 570_000);
            assert!(high < 48 * 220);
            if packet == 1600 {
                assert!(high > 48 * 150, "exercise the previous limit");
            }
        }
    }
}

#[test]
fn repeated_stalls_still_mute_at_the_ring_limit() {
    let format = Format {
        rate: 48_000,
        channels: 2,
    };
    let route = ChannelRoute::Pair { left: 1, right: 2 };
    let (mut feed, mut output) = pair(format, route);
    feed.control.enable();
    for _ in 0..7 {
        feed.push(format, route, &[0.25, -0.25].repeat(1600));
    }
    let mut out = [1_f32; 960];
    output.render(&mut out, feed.control.clock());
    assert!(feed.control.stopped());
    assert_eq!(out, [0.; 960]);
}
