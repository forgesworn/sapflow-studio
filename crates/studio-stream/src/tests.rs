use super::*;
use std::net::TcpListener;

#[test]
fn first_idr_is_decodable_before_its_presentation_but_only_with_sound() {
    for t in [0, 22, 342, 750] {
        assert_eq!(picture_clock(t, true, true), (0, t as i32));
        assert_eq!(picture_clock(t, false, true), (t, 0));
        assert_eq!(picture_clock(t, true, false), (t, 0));
    }
    assert_eq!(picture_clock(751, true, true), (751, 0));
    assert_eq!(picture_clock(u32::MAX, true, true), (u32::MAX, 0));
}

fn queues(audio: bool) -> Ordered {
    Ordered {
        initial_pictures: 0,
        opening_backlog: 0,
        queues: Default::default(),
        latest: [None; 2],
        audio,
    }
}
fn picture(sync: bool) -> Packet {
    Packet::Picture {
        avcc: sync.then(|| vec![1, 2]),
        data: vec![3],
    }
}
fn sound() -> Packet {
    Packet::Sound(vec![4])
}

#[test]
fn no_host_input_no_refusal_text_or_key_in_errors() {
    for bad in [
        "",
        "..",
        "?query",
        "live/foo",
        "rtmp://example.invalid/live/name",
        "a b",
        "a\n",
    ] {
        assert!(LocalServer::new(1935, bad).is_err());
    }
    assert!(LocalServer::new(0, "event-studio").is_err());
    assert!(LocalServer::new(1935, "event-studio?user=test&pass=one-use").is_ok());
    assert_eq!(
        protocol(ClientError::Refused("sensitive reply".into())),
        REFUSED
    );
}

#[test]
fn delayed_aac_stays_in_order_across_a_video_cut() {
    let mut queue = queues(true);
    queue.push(0, picture(true)).unwrap();
    queue.push(33, picture(false)).unwrap();
    assert!(queue.pop(false).is_none());
    queue.push(0, sound()).unwrap();
    queue.push(21, sound()).unwrap();
    queue.push(43, sound()).unwrap();
    let mut times = vec![];
    while let Some((ms, _)) = queue.pop(false) {
        times.push(ms)
    }
    assert_eq!(times, [0, 33, 0, 21]);
    assert_eq!(queue.pop(true).unwrap().0, 43);
}

#[test]
fn stalled_tracks_are_bounded_and_video_only_does_not_wait() {
    let mut queue = queues(true);
    assert!(queue.push(0, picture(false)).is_err());
    for i in 0..48 {
        queue.push(i * 33, picture(i == 0)).unwrap();
    }
    assert!(queue.push(48 * 33, picture(false)).is_err());
    let mut queue = queues(false);
    assert!(queue.push(0, sound()).is_err());
    queue.push(0, picture(true)).unwrap();
    assert!(queue.pop(false).is_some());
    assert!(queue.push(0, picture(false)).is_err());
    assert!(queue.push(1000, picture(true)).is_err());
}

#[test]
fn stop_and_error_cannot_be_hidden_by_a_late_send() {
    let progress = Progress::default();
    assert!(progress.last_sent().is_none());
    progress.set(Status::Sending);
    let last = progress.last_sent().unwrap();
    progress.stop_sending();
    progress.set(Status::Sending);
    assert_eq!(progress.last_sent(), Some(last));
    assert_eq!(progress.read(), Status::Stopping);
    progress.set(Status::Stopped);
    progress.fail(CONNECTION);
    assert_eq!(progress.read(), Status::Stopped);
    let private = Progress::default();
    private.set(Status::Receiving(2));
    private.stop_sending();
    assert_eq!(private.read(), Status::Receiving(2));
    private.fail(MEDIA);
    private.set(Status::Saved(2));
    assert_eq!(private.read(), Status::Failed(MEDIA));
}

#[test]
fn delivery_report_completes_only_after_the_writer_and_preserves_failure() {
    for saved in [true, false] {
        let progress = Progress::default();
        let report = progress.begin_report();
        progress.set(Status::Sent);
        assert!(progress.read().finished());
        assert!(progress.report_pending());
        if saved {
            report.complete();
        } else {
            drop(report);
        }
        assert!(!progress.report_pending());
        assert_eq!(progress.delivery().report_failed, !saved);
    }
}

#[test]
fn handshake_survives_separate_reads_and_declares_both_tracks() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    let receiver = thread::spawn(move || {
        let mut server = server;
        server.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut rt = sapflow_rtmp::Connection::new(123);
        let mut buf = [0; 97];
        let mut declared = false;
        let mut configured = false;
        loop {
            let n = server.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            rt.feed(&buf[..n]).unwrap();
            while let Some(ev) = rt.poll().unwrap() {
                match ev {
                    sapflow_rtmp::Event::Publish { app, key } => {
                        assert_eq!(app, "live");
                        assert_eq!(key, "test");
                        rt.accept_publish();
                    }
                    sapflow_rtmp::Event::Tracks { tracks } => {
                        assert_eq!(tracks, TrackSet::AudioVideo);
                        declared = true;
                    }
                    sapflow_rtmp::Event::Audio { timestamp, data } => {
                        assert!(declared);
                        assert_eq!(timestamp, 0);
                        assert_eq!(data, [0xaf, 0, 0x11, 0x90]);
                        configured = true;
                    }
                    sapflow_rtmp::Event::Finished => {
                        assert!(configured);
                        return;
                    }
                    _ => panic!("unexpected event"),
                }
            }
            server.write_all(&rt.take_output()).unwrap();
        }
    });
    let mut wire = Wire::local(
        client,
        "test".into(),
        Some(AacRate::Hz48000),
        Progress::default(),
    )
    .unwrap();
    assert_eq!(wire.publisher.state(), PublisherState::Publishing);
    wire.publisher.finish().unwrap();
    wire.pump(false).unwrap();
    receiver.join().unwrap();
}

#[test]
fn private_pair_starts_and_refuses_an_empty_recording() {
    let path = std::env::temp_dir().join(format!("studio-no-media-{}.mp4", std::process::id()));
    let (client, server) = rehearsal::start(path.clone(), Progress::default(), false).unwrap();
    let mut wire = Wire::local(client, "studio-check".into(), None, Progress::default()).unwrap();
    wire.publisher.finish().unwrap();
    wire.pump(false).unwrap();
    drop(wire);
    let result = server.join().unwrap();
    assert!(result.is_err());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn cancelling_setup_cannot_publish_late() {
    let progress = Progress::default();
    progress.stop_sending();
    let server = Endpoint::parse("rtmps://example.invalid/live")
        .unwrap()
        .with_key("test")
        .unwrap();
    assert!(
        Broadcast::open(
            Destination::Remote(server),
            Some(AacRate::Hz48000),
            progress.clone()
        )
        .is_err()
    );
    progress.fail(CONNECTION);
    assert_eq!(progress.read(), Status::Stopped);
}

#[test]
fn only_network_failures_retry() {
    for error in [
        CONNECTION,
        SLOW,
        EXPIRED,
        transport::REACH,
        transport::LOOKUP,
    ] {
        assert!(retryable(error), "{error}");
    }
    for error in [
        MEDIA,
        REFUSED,
        protocol(ClientError::InvalidConfig),
        protocol(ClientError::Refused("closed".into())),
        protocol(ClientError::UnexpectedResponse),
        protocol(ClientError::InvalidMedia),
        protocol(ClientError::InvalidHandshakeEcho),
    ] {
        assert!(!retryable(error), "{error}");
    }
}

#[test]
fn stopping_a_take_or_cancelling_blocks_every_late_reconnect() {
    for cancel in [true, false] {
        for radio in [true, false] {
            let state = Progress::default();
            assert!(state.reconnect(1, 9, radio).is_err());
            state.set(Status::Sending);
            state.reconnect(1, 9, radio).unwrap();
            assert_eq!(state.recoveries(), 0);
            if cancel {
                state.stop_sending();
            } else {
                state.end_take();
            }
            assert!(state.reconnect(2, 9, radio).is_err());
            assert!(state.check().is_err());
            state.set(Status::AudioOnly);
            state.set(Status::Sending);
            assert_eq!(state.read(), Status::Stopping);
            state.fail(CONNECTION);
            assert_eq!(state.read(), Status::Stopped);
            assert_eq!(state.recoveries(), 0);
        }
    }
    let flushing = Progress::default();
    flushing.set(Status::Sending);
    flushing.end_take();
    assert!(flushing.reconnect(1, 9, true).is_err());
    flushing.set(Status::Sent);
    assert_eq!(flushing.read(), Status::Sent);
}

#[test]
fn only_media_delivery_counts_as_recovery_and_restore_is_explicit() {
    let state = Progress::default();
    state.set(Status::Sending);
    state.restore_video();
    assert!(!state.take_restore_request());
    state.reconnect(1, 13, true).unwrap();
    state.reconnect(2, 13, true).unwrap();
    assert_eq!(
        state.read(),
        Status::Reconnecting {
            attempt: 2,
            limit: 13,
            audio_only: true
        }
    );
    state.set(Status::AudioOnly);
    state.set(Status::AudioOnly);
    assert_eq!(state.recoveries(), 1);
    assert!(state.last_sent().is_some());
    assert!(!state.take_restore_request());
    state.restore_video();
    assert!(state.take_restore_request());
    assert!(!state.take_restore_request());
    state.reconnect(1, 9, false).unwrap();
    state.set(Status::Sending);
    assert_eq!(state.recoveries(), 2);
}

#[test]
fn rescue_before_the_first_media_write_requires_an_authorised_opted_in_stream() {
    #[derive(Clone, Copy)]
    enum Case {
        OptedOut,
        VideoOnly,
        Stop,
        NoIdr,
        SlowIdr,
        Refused,
    }
    use Case::*;
    for case in [OptedOut, VideoOnly, Stop, NoIdr, SlowIdr, Refused] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut server = LocalServer::new(listener.local_addr().unwrap().port(), "test").unwrap();
        server.audio_fallback = !matches!(case, OptedOut);
        let audio = !matches!(case, VideoOnly);
        let receiver = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut rt = sapflow_rtmp::Connection::new(456);
            let mut buf = [0; 2048];
            loop {
                let n = socket.read(&mut buf).unwrap();
                if n == 0 {
                    return;
                }
                rt.feed(&buf[..n]).unwrap();
                while let Some(ev) = rt.poll().unwrap() {
                    if let sapflow_rtmp::Event::Publish { .. } = ev {
                        if matches!(case, Refused) {
                            rt.refuse_publish("NetStream.Publish.Denied", "Denied");
                            socket.write_all(&rt.take_output()).unwrap();
                            return;
                        }
                        rt.accept_publish();
                    }
                }
                socket.write_all(&rt.take_output()).unwrap();
            }
        });
        let state = Progress::default();
        assert!(state.reconnect(1, 9, true).is_err());
        let opened = Broadcast::open(
            Destination::Local(server),
            audio.then_some(AacRate::Hz48000),
            state.clone(),
        );
        if matches!(case, Refused) {
            assert!(matches!(opened, Err(REFUSED)));
            assert!(state.reconnect(1, 9, true).is_err());
            receiver.join().unwrap();
            continue;
        }
        let mut stream = opened.unwrap();
        if audio {
            for i in 0..104 {
                stream.push(i * 1024 / 48, sound()).unwrap();
            }
            assert!(stream.picture_starved(104 * 1024 / 48, &sound()));
            if matches!(case, SlowIdr) {
                assert_eq!(
                    stream.push_until(0, picture(true), Instant::now()),
                    Err(SLOW)
                );
            }
            assert_eq!(stream.take_sound().len(), 104);
        }
        assert_eq!(state.read(), Status::Starting);
        assert!(state.last_sent().is_none());
        assert!(state.reconnect(1, 9, false).is_err());
        if matches!(case, Stop) {
            state.end_take();
        }
        assert_eq!(
            state.reconnect(1, 9, true).is_ok(),
            matches!(case, NoIdr | SlowIdr)
        );
        drop(stream);
        receiver.join().unwrap();
    }
}

#[test]
fn radio_declares_only_sound_and_preserves_the_44100_clock() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let server = LocalServer::new(listener.local_addr().unwrap().port(), "test").unwrap();
    assert!(!server.audio_fallback);
    assert!(
        Broadcast::open_tracks(
            Destination::Local(server.clone()),
            None,
            true,
            Progress::default()
        )
        .is_err()
    );
    let receiver = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut rt = sapflow_rtmp::Connection::new(456);
        let mut buf = [0; 2048];
        let mut heard = vec![];
        let mut declared = false;
        loop {
            let n = socket.read(&mut buf).unwrap();
            assert!(n > 0);
            rt.feed(&buf[..n]).unwrap();
            while let Some(ev) = rt.poll().unwrap() {
                match ev {
                    sapflow_rtmp::Event::Publish { .. } => rt.accept_publish(),
                    sapflow_rtmp::Event::Tracks { tracks } => {
                        assert_eq!(tracks, TrackSet::AudioOnly);
                        declared = true;
                    }
                    sapflow_rtmp::Event::Audio { timestamp, data } => {
                        assert!(declared);
                        if data[1] == 0 {
                            assert_eq!(data, [0xaf, 0, 0x12, 0x10]);
                        } else {
                            heard.push(timestamp);
                        }
                    }
                    sapflow_rtmp::Event::Finished => return heard,
                    _ => panic!("unexpected media in audio-only stream"),
                }
            }
            socket.write_all(&rt.take_output()).unwrap();
        }
    });
    let state = Progress::default();
    state.set(Status::Sending);
    state.reconnect(1, 9, true).unwrap();
    let mut stream = Broadcast::open_tracks(
        Destination::Local(server),
        Some(AacRate::Hz44100),
        true,
        state.clone(),
    )
    .unwrap();
    assert!(stream.push(0, picture(true)).is_err());
    for ms in [0, 23, 46, 70] {
        stream.push(ms, sound()).unwrap();
        assert_eq!(state.read(), Status::AudioOnly);
    }
    stream.finish().unwrap();
    assert_eq!(receiver.join().unwrap(), [0, 23, 46, 70]);
}

#[test]
fn deliberate_handover_waits_for_release_but_has_a_deadline() {
    for release in [true, false] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server = LocalServer::new(listener.local_addr().unwrap().port(), "test").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let receiver = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut rt = sapflow_rtmp::Connection::new(456);
            let mut buf = [0; 2048];
            loop {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                rt.feed(&buf[..n]).unwrap();
                while let Some(ev) = rt.poll().unwrap() {
                    match ev {
                        sapflow_rtmp::Event::Publish { .. } => rt.accept_publish(),
                        sapflow_rtmp::Event::Finished => {
                            if release {
                                thread::sleep(Duration::from_millis(60));
                                tx.send(()).unwrap();
                            } else {
                                thread::sleep(Duration::from_millis(650));
                            }
                            return;
                        }
                        _ => (),
                    }
                }
                socket.write_all(&rt.take_output()).unwrap();
            }
        });
        let mut stream = Broadcast::open_tracks(
            Destination::Local(server),
            Some(AacRate::Hz48000),
            true,
            Progress::default(),
        )
        .unwrap();
        stream.push(0, sound()).unwrap();
        // A spent write deadline cannot receive a fresh release budget.
        assert_eq!(stream.wire.pump_until(false, Instant::now()), Err(SLOW));
        assert_eq!(stream.wire.wait_for_release(Instant::now()), Err(SLOW));
        // A legacy close that has already flushed does not need a new
        // acknowledgement or fail merely because the deadline elapsed.
        assert_eq!(stream.wire.verify_close(Ok(()), Instant::now()), Ok(()));
        if release {
            stream.handover().unwrap();
            rx.try_recv()
                .expect("the old publication was released first");
        } else {
            assert_eq!(stream.handover(), Err(SLOW));
        }
        receiver.join().unwrap();
    }
}

#[test]
fn a_duplicate_or_reversed_camera_time_requests_a_music_handover() {
    let mut ordered = queues(true);
    ordered.push(10, picture(true)).unwrap();
    ordered.push(50, picture(false)).unwrap();
    for time in [0, 49, 50] {
        assert!(ordered.picture_starved(time, &picture(false)));
    }
    assert!(!ordered.picture_starved(51, &picture(false)));
}

#[test]
fn a_restored_camera_burst_requests_sound_only_before_queue_exhaustion() {
    let mut ordered = queues(true);
    for i in 0..48 {
        ordered.push(i * 15, picture(i == 0)).unwrap();
    }
    ordered.push(0, sound()).unwrap();
    assert!(matches!(
        ordered.pop(false),
        Some((0, Packet::Picture { .. }))
    ));
    assert!(matches!(
        ordered.pop(false),
        Some((15, Packet::Picture { .. }))
    ));
    assert!(matches!(ordered.pop(false), Some((0, Packet::Sound(_)))));
    for i in 48..50 {
        assert!(!ordered.picture_starved(i * 15, &picture(false)));
        ordered.push(i * 15, picture(false)).unwrap();
    }
    assert!(ordered.picture_starved(750, &picture(false)));
    assert!(!ordered.picture_starved(21, &sound()));
    ordered.push(21, sound()).unwrap();
    assert!(matches!(ordered.pop(false), Some((21, Packet::Sound(_)))));
}

#[test]
fn a_restarted_first_picture_cannot_overrun_the_opening_audio_clock() {
    for first_picture in [750, 751, 2054] {
        let mut audio_first = queues(true);
        for i in 0..96 {
            audio_first.push(i * 1024 / 48, sound()).unwrap();
        }
        assert_eq!(
            audio_first.picture_starved(first_picture, &picture(true)),
            first_picture > 750
        );
        let late = first_picture > 750;
        assert_eq!(
            audio_first.push(first_picture, picture(true)).is_err(),
            late
        );
        assert_eq!(audio_first.queues[1].len(), 96);
        let mut video_first = queues(true);
        assert_eq!(
            video_first.picture_starved(first_picture, &picture(true)),
            late
        );
        assert_eq!(
            video_first.push(first_picture, picture(true)).is_err(),
            late
        );
        assert_eq!(video_first.latest[0].is_none(), late);
        video_first.push(0, sound()).unwrap();
        assert_eq!(video_first.queues[1].len(), 1);
    }
    for ms in [999, 1000] {
        let mut opened = queues(true);
        opened.push(32, sound()).unwrap();
        assert!(opened.picture_starved(751, &picture(true)));
        assert!(opened.push(751, picture(true)).is_err());
        opened.push(750, picture(true)).unwrap();
        opened.pop(false).unwrap();
        assert_eq!(opened.picture_starved(ms, &picture(false)), ms >= 1000);
        assert_eq!(opened.push(ms, picture(false)).is_err(), ms >= 1000);
        assert_eq!(opened.queues[1].len(), 1);
    }
}

#[test]
fn opening_audio_is_bounded_and_the_allowance_cannot_reopen() {
    for hz in [44_100, 48_000] {
        let ms = |i: u64| i * 1_024_000 / hz;
        for video_first in [true, false] {
            let mut ordered = queues(true);
            if video_first {
                ordered.push(0, picture(true)).unwrap();
            }
            for i in 0..96 {
                assert!(!ordered.picture_starved(ms(i), &sound()));
                ordered.push(ms(i), sound()).unwrap();
                while let Some((_, packet)) = ordered.pop(false) {
                    assert!(matches!(packet, Packet::Picture { .. }));
                }
            }
            if !video_first {
                ordered.push(0, picture(true)).unwrap();
                ordered.pop(false).unwrap();
            }
            let mut sound_count = 0;
            for i in 1..=70 {
                ordered.push(i * 33, picture(false)).unwrap();
                while let Some((time, packet)) = ordered.pop(false) {
                    if matches!(packet, Packet::Sound(_)) {
                        assert_eq!(time, ms(sound_count));
                        sound_count += 1;
                    }
                }
                if i == 1 {
                    assert!(!ordered.picture_starved(ms(96), &sound()));
                }
            }
            assert_eq!(sound_count, 96);
            assert!(!ordered.opening_audio());
            for i in 96..144 {
                ordered.push(ms(i), sound()).unwrap();
                if i == 135 {
                    assert!(ordered.picture_starved(ms(i + 1), &sound()));
                }
            }
            assert!(ordered.push(ms(144), sound()).is_err());
        }
        let mut stalled = queues(true);
        for i in 0..112 {
            stalled.push(ms(i), sound()).unwrap();
        }
        assert!(stalled.picture_starved(ms(112), &sound()));
        assert!(stalled.push(ms(112), sound()).is_err());
    }
}

#[test]
fn replacement_music_cannot_keep_the_opening_allowance_alive() {
    let mut queue = queues(true);
    for i in 0..96 {
        queue.push(i * 1024 / 48, sound()).unwrap();
    }
    // The first sound after picture zero is also held until picture one.
    for i in 0..96 {
        queue.push(i * 1024 / 48, picture(i == 0)).unwrap();
        while queue.pop(false).is_some() {}
        queue.push((i + 96) * 1024 / 48, sound()).unwrap();
    }
    assert_eq!(queue.queues[1].len(), 96);
    let at = 192 * 1024 / 48;
    assert!(!queue.picture_starved(at, &sound()));
    queue.push(96 * 1024 / 48, picture(false)).unwrap();
    while queue.pop(false).is_some() {}
    assert_eq!(queue.queues[1].len(), 95);
    assert!(queue.picture_starved(at, &sound()));
    assert!(queue.push(at, sound()).is_err());
}

#[test]
fn stalled_picture_hands_over_before_rejecting_any_music() {
    for hz in [44_100, 48_000] {
        let mut ordered = queues(true);
        ordered.push(0, picture(true)).unwrap();
        ordered.push(33, picture(false)).unwrap();
        for i in 0..=40 {
            let ms = i * 1_024_000 / hz;
            if ordered.picture_starved(ms, &sound()) {
                assert_eq!(i, 40);
                assert_eq!(ordered.queues[1].len(), 40);
                break;
            }
            assert!(i < 40);
            ordered.push(ms, sound()).unwrap();
        }
        assert!(!ordered.picture_starved(1032, &picture(true)));
        assert!(ordered.picture_starved(1033, &picture(true)));
    }
    assert!(!queues(false).picture_starved(1000, &picture(true)));
}

#[test]
fn repeated_restores_leave_room_for_real_outages() {
    let now = Instant::now();
    let mut budget = RestoreBudget::default();
    for _ in 0..3 {
        assert!(budget.spend(now));
    }
    assert!(!budget.spend(now));
    assert_eq!(
        budget.wait(now + Duration::from_secs(119)),
        Duration::from_secs(1)
    );
    let later = now + Duration::from_secs(120);
    assert!(budget.spend(later));
    assert!(!budget.spend(later));
    assert_eq!(
        budget.wait(later + Duration::from_secs(360)),
        Duration::ZERO
    );
    assert_eq!(budget.spent, 0);
}

#[test]
fn a_fourth_immediate_restore_leaves_the_music_on_air() {
    let progress = Progress::default();
    for _ in 0..3 {
        progress.set(Status::AudioOnly);
        progress.restore_video();
        assert!(progress.take_restore_request());
        progress.reconnect(1, 13, false).unwrap();
    }
    progress.set(Status::AudioOnly);
    progress.restore_video();
    assert!(!progress.take_restore_request());
    assert!(progress.reconnect(1, 13, false).is_err());
    assert_eq!(progress.read(), Status::AudioOnly);
    assert!(progress.reconnect(1, 13, true).is_ok());
}

#[test]
fn stop_sending_also_stops_the_secondary_after_a_primary_failure() {
    let progress = Progress::default();
    progress.set_secondary(Status::Starting);
    progress.fail(CONNECTION);
    assert!(progress.secondary_active());
    progress.stop_sending();
    progress.set_secondary(Status::AudioOnly);
    assert_eq!(progress.secondary(), Some(Status::Stopping));
    progress.set_secondary(Status::Stopped);
    assert!(!progress.secondary_active());
    assert_eq!(progress.read(), Status::Failed(CONNECTION));
}

#[test]
fn failed_write_recovers_only_definitely_unsent_sound_in_order() {
    let mut queue = queues(true);
    queue.push(43, sound()).unwrap();
    queue.retain_unwritten(21, sound(), false);
    queue.retain_unwritten(0, sound(), true);
    queue.retain_unwritten(0, picture(true), false);
    assert_eq!(queue.pop(true).unwrap().0, 21);
    assert_eq!(queue.pop(true).unwrap().0, 43);
    assert!(queue.pop(true).is_none());
}

#[test]
fn a_late_camera_fault_reports_failure_after_all_sound_reaches_the_peer() {
    let (mut live, receiver) = loopback_tracks();
    live.push(0, picture(true)).unwrap();
    live.push(33, picture(false)).unwrap();
    let expected: Vec<u32> = (0..20).map(|i| i * 1024 / 48).collect();
    for &ms in &expected {
        live.push(ms.into(), sound()).unwrap();
    }
    assert!(live.finish().unwrap_err().contains("out of sync"));
    assert_eq!(receiver.join().unwrap().0, expected);
}

type Tracks = (Vec<u32>, Vec<(u32, i32)>);

fn loopback_tracks() -> (Broadcast, thread::JoinHandle<Tracks>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let server = LocalServer::new(listener.local_addr().unwrap().port(), "test").unwrap();
    let receiver = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut rt = sapflow_rtmp::Connection::new(457);
        let mut buf = [0; 2048];
        let mut heard = vec![];
        let mut pictures = vec![];
        loop {
            let n = socket.read(&mut buf).unwrap();
            assert!(n > 0);
            rt.feed(&buf[..n]).unwrap();
            while let Some(ev) = rt.poll().unwrap() {
                match ev {
                    sapflow_rtmp::Event::Publish { .. } => rt.accept_publish(),
                    sapflow_rtmp::Event::Audio { timestamp, data } if data[1] == 1 => {
                        heard.push(timestamp)
                    }
                    sapflow_rtmp::Event::Video { timestamp, data } if data[1] == 1 => {
                        let offset = i32::from_be_bytes([0, data[2], data[3], data[4]]);
                        pictures.push((timestamp, offset));
                    }
                    sapflow_rtmp::Event::Finished => return (heard, pictures),
                    _ => (),
                }
            }
            socket.write_all(&rt.take_output()).unwrap();
        }
    });
    let live = Broadcast::open(
        Destination::Local(server),
        Some(AacRate::Hz48000),
        Progress::default(),
    )
    .unwrap();
    (live, receiver)
}

#[test]
fn late_first_idr_keeps_composition_and_every_early_aac_unit_on_the_wire() {
    let (mut live, receiver) = loopback_tracks();
    let expected: Vec<u32> = (0..36).map(|i| i * 1024 / 48).collect();
    for &ms in &expected {
        live.push(ms.into(), sound()).unwrap();
    }
    live.push(750, picture(true)).unwrap();
    live.push(783, picture(false)).unwrap();
    live.push(816, picture(true)).unwrap();
    live.finish().unwrap();
    let (audio, video) = receiver.join().unwrap();
    assert_eq!(audio, expected);
    assert_eq!(video, [(0, 750), (783, 0), (816, 0)]);
}

fn sf1_status(code: &str, description: Option<&str>) -> Vec<u8> {
    let mut fields = vec![
        (
            "level".into(),
            sapflow_rtmp::amf0::Value::String("status".into()),
        ),
        (
            "code".into(),
            sapflow_rtmp::amf0::Value::String(code.into()),
        ),
    ];
    if let Some(text) = description {
        fields.push((
            "description".into(),
            sapflow_rtmp::amf0::Value::String(text.into()),
        ));
    }
    let mut payload = vec![];
    for value in [
        sapflow_rtmp::amf0::Value::String("onStatus".into()),
        sapflow_rtmp::amf0::Value::Number(0.),
        sapflow_rtmp::amf0::Value::Null,
        sapflow_rtmp::amf0::Value::Object(fields),
    ] {
        sapflow_rtmp::amf0::encode(&value, &mut payload);
    }
    payload
}

fn sf1_chunk(code: &str, description: Option<&str>) -> Vec<u8> {
    let mut out = vec![];
    let writer = sapflow_rtmp::chunk::ChunkWriter::default();
    writer.write(&mut out, 2, 1, 0, 0, &128u32.to_be_bytes());
    writer.write(&mut out, 3, 20, 1, 0, &sf1_status(code, description));
    out
}

fn open_test_tls_broadcast(addr: SocketAddr, progress: Progress) -> Result<Broadcast> {
    let socket = transport::test_tls::connect(addr, true, &progress)?;
    let config = PublisherConfig::new("live".into(), "test".into(), format!("rtmps://{addr}/live"));
    let wire = Wire::new(
        socket,
        config,
        Some(AacRate::Hz48000),
        true,
        progress.clone(),
        None,
    )?;
    Ok(Broadcast {
        wire: WireKind::Standard(wire),
        receiver: None,
        progress,
        pending: Ordered {
            initial_pictures: 0,
            opening_backlog: 0,
            queues: Default::default(),
            latest: [None; 2],
            audio: true,
        },
        audio_only: true,
        config: None,
        picture_ended: false,
    })
}

fn spawn_rtmps_successor(epoch: u128) -> (SocketAddr, thread::JoinHandle<()>) {
    spawn_closing_peer(epoch, false)
}

fn spawn_closing_peer(epoch: u128, reset: bool) -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (mut server, mut tcp) = transport::test_tls::accept(&listener);
        let mut rt = sapflow_rtmp::Connection::new(702);
        let mut buf = [0; 2048];
        loop {
            let n = match server.reader().read(&mut buf) {
                Ok(0) => return,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    match server.read_tls(&mut tcp) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {
                            if server.process_new_packets().is_err() {
                                return;
                            }
                            continue;
                        }
                    }
                }
                Err(_) => return,
            };
            rt.feed(&buf[..n]).unwrap();
            while let Some(ev) = rt.poll().unwrap() {
                match ev {
                    sapflow_rtmp::Event::Publish { .. } => {
                        let pre = rt.take_output();
                        if !pre.is_empty() {
                            transport::test_tls::write_all(&mut server, &mut tcp, &pre);
                        }
                        rt.accept_publish();
                        let _ = rt.take_output();
                        let start = sf1_chunk(
                            "NetStream.Publish.Start",
                            Some(&format!("Started publishing. SF1:{epoch:032x}:0")),
                        );
                        transport::test_tls::write_all(&mut server, &mut tcp, &start);
                    }
                    sapflow_rtmp::Event::Finished => {
                        if reset {
                            socket2::SockRef::from(&tcp)
                                .set_linger(Some(Duration::ZERO))
                                .unwrap();
                            return;
                        }
                        server.send_close_notify();
                        while server.wants_write() {
                            if server.write_tls(&mut tcp).is_err() {
                                break;
                            }
                        }
                        return;
                    }
                    _ => (),
                }
            }
            let out = rt.take_output();
            if !out.is_empty() {
                transport::test_tls::write_all(&mut server, &mut tcp, &out);
            }
        }
    });
    (addr, handle)
}

#[test]
fn a_real_reset_at_tls_handover_does_not_release_the_stream() {
    let (addr, peer) = spawn_closing_peer(23, true);
    let mut stream = open_test_tls_broadcast(addr, Progress::default()).unwrap();
    stream.push(0, sound()).unwrap();
    assert_eq!(stream.handover(), Err(CONNECTION));
    peer.join().unwrap();
}

#[test]
fn a_blocked_tls_close_keeps_the_release_reader_in_charge() {
    for blocked in [1, 3] {
        let (addr, peer) = spawn_rtmps_successor(23);
        let mut stream = open_test_tls_broadcast(addr, Progress::default()).unwrap();
        stream.push(0, sound()).unwrap();
        let before = stream.wire.socket.writes;
        stream.wire.socket.blocked_writes = blocked;
        stream.handover().unwrap();
        assert_eq!(stream.wire.socket.blocked_writes, 0);
        assert!(stream.wire.socket.writes > before);
        peer.join().unwrap();
    }
}

#[test]
fn an_expired_batch_does_not_gain_another_write_or_lose_unsent_aac() {
    let (addr, peer) = spawn_rtmps_successor(23);
    let mut stream = open_test_tls_broadcast(addr, Progress::default()).unwrap();
    stream.push(0, sound()).unwrap();
    let before = stream.wire.socket.writes;
    for n in 1..40 {
        stream.pending.push(n * 1024 / 48, sound()).unwrap();
    }
    let spent = Instant::now();
    assert_eq!(stream.push_until(40 * 1024 / 48, sound(), spent), Err(SLOW));
    assert_eq!(stream.wire.socket.writes, before);
    let pending = stream.take_sound();
    assert_eq!(pending.len(), 40);
    for (i, (ms, packet)) in pending.into_iter().enumerate() {
        assert_eq!(ms, (i as u64 + 1) * 1024 / 48);
        assert!(matches!(packet, Packet::Sound(bytes) if bytes == [4]));
    }
    stream.stop_sending().unwrap();
    peer.join().unwrap();
}

#[test]
fn rtmps_graceful_shutdown_preserves_receipt_and_recovers_on_new_epoch() {
    for (close_notify, path) in [
        (true, "sending"),
        (false, "sending"),
        (false, "legacy"),
        (true, "failed write"),
        (true, "failed seal"),
        (false, "blocked seal"),
        (false, "spent legacy"),
        (true, "spent media"),
        (true, "spent stop"),
        (true, "spent pump"),
    ] {
        let epoch1 = 0x11u128;
        let (release, wait_for_verdict) = std::sync::mpsc::sync_channel(1);
        let epoch2 = 0x22u128;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr1 = listener.local_addr().unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let server1 = thread::spawn(move || {
            let (mut server, mut tcp) = transport::test_tls::accept(&listener);
            let mut rt = sapflow_rtmp::Connection::new(701);
            let mut buf = [0; 2048];
            let mut audio_seen = 0usize;
            loop {
                let n = transport::test_tls::read(&mut server, &mut tcp, &mut buf);
                rt.feed(&buf[..n]).unwrap();
                while let Some(ev) = rt.poll().unwrap() {
                    match ev {
                        sapflow_rtmp::Event::Publish { .. } => {
                            let pre = rt.take_output();
                            if !pre.is_empty() {
                                transport::test_tls::write_all(&mut server, &mut tcp, &pre);
                            }
                            rt.accept_publish();
                            let _ = rt.take_output();
                            let start = sf1_chunk(
                                "NetStream.Publish.Start",
                                Some(&format!("Started publishing. SF1:{epoch1:032x}:0")),
                            );
                            transport::test_tls::write_all(&mut server, &mut tcp, &start);
                        }
                        sapflow_rtmp::Event::Audio { data, .. } if data.get(1) == Some(&1) => {
                            audio_seen += 1;
                            if audio_seen == 5 {
                                ready_rx.recv_timeout(TIMEOUT).unwrap();
                                let mut shutdown = vec![];
                                let writer = sapflow_rtmp::chunk::ChunkWriter::default();
                                if path == "failed write" {
                                    writer.write(
                                        &mut shutdown,
                                        3,
                                        20,
                                        1,
                                        0,
                                        &sf1_status(
                                            "NetStream.Publish.Notify",
                                            Some("Control before shutdown."),
                                        ),
                                    );
                                }
                                // Exceed one 16 KiB read buffer and one TLS record before the receipt.
                                for i in 1u32..=1500 {
                                    // A peer cannot acknowledge more bytes than it
                                    // received. Pad the shutdown with valid RTMP
                                    // ping responses, independent of the AAC size.
                                    let mut pong = [0, 7, 0, 0, 0, 0];
                                    pong[2..].copy_from_slice(&i.to_be_bytes());
                                    writer.write(&mut shutdown, 2, 4, 0, 0, &pong);
                                }
                                writer.write(
                                    &mut shutdown,
                                    3,
                                    20,
                                    1,
                                    0,
                                    &sf1_status(
                                        "NetStream.Publish.Notify",
                                        Some(&format!("Stopped publishing. SF1:{epoch1:032x}:3")),
                                    ),
                                );
                                server.writer().write_all(&shutdown).unwrap();
                                if close_notify {
                                    server.send_close_notify();
                                }
                                while server.wants_write() {
                                    server.write_tls(&mut tcp).unwrap();
                                }
                                done_tx.send(()).unwrap();
                                if matches!(path, "legacy" | "blocked seal" | "spent legacy") {
                                    // No FIN or second receipt. A short count must
                                    // be conclusive before we close this socket.
                                    wait_for_verdict.recv_timeout(TIMEOUT).unwrap();
                                }
                                drop(tcp);
                                return;
                            }
                        }
                        _ => (),
                    }
                }
                let out = rt.take_output();
                if !out.is_empty() {
                    transport::test_tls::write_all(&mut server, &mut tcp, &out);
                }
            }
        });
        let progress = Progress::default();
        let mut live = open_test_tls_broadcast(addr1, progress.clone()).unwrap();
        for i in 0u64..5 {
            live.push(i * 21, Packet::Sound(vec![i as u8 + 10]))
                .unwrap();
        }
        ready_tx.send(()).unwrap();
        done_rx.recv_timeout(TIMEOUT).unwrap();
        transport::test_tls::wait_readable(&live.wire.socket);
        match path {
            "legacy" => {
                assert_eq!(live.wire.tail.terminal(), None);
                assert_eq!(
                    live.wire
                        .verify_close(Ok(()), Instant::now() + Duration::from_millis(450)),
                    Err(CONNECTION)
                );
                assert_eq!(live.wire.tail.terminal(), Some(false));
            }
            "blocked seal" => {
                live.wire.socket.block_seal = true;
                live.wire.publisher.finish().unwrap();
                let until = Instant::now() + Duration::from_millis(90);
                assert_eq!(live.wire.pump_until(false, until), Err(SLOW));
                assert!(!live.wire.socket.block_seal);
                assert!(live.wire.socket.blocked_writes > 0);
                assert!(!live.wire.socket.flushed());
                assert_eq!(live.wire.tail.terminal(), Some(false));
            }
            "spent legacy" => {
                let until = Instant::now();
                assert_eq!(live.wire.verify_close(Ok(()), until), Err(CONNECTION));
                assert_eq!(live.wire.tail.terminal(), Some(false));
            }
            "spent media" | "spent stop" => {
                let writes = live.wire.socket.writes;
                let next = Packet::Sound(vec![15]);
                let result = if path == "spent media" {
                    live.push_until(105, next, Instant::now())
                } else {
                    live.pending.push(105, next).unwrap();
                    live.finish_live(Instant::now())
                };
                assert_eq!(result, Err(SLOW));
                assert_eq!(live.wire.socket.writes, writes);
                assert_eq!(live.wire.tail.terminal(), Some(false));
                let held = live.take_sound();
                assert_eq!(held.len(), 1);
                assert_eq!(held[0].0, 105);
            }
            "spent pump" => {
                let writes = live.wire.socket.writes;
                assert_eq!(live.wire.pump_until(false, Instant::now()), Err(SLOW));
                assert_eq!(live.wire.tail.terminal(), Some(false));
                assert_eq!(live.wire.socket.writes, writes);
            }
            "failed seal" => {
                live.wire.socket.fail_seal = true;
                live.wire.publisher.finish().unwrap();
                assert_eq!(live.wire.pump(false), Err(CONNECTION));
                assert!(!live.wire.socket.fail_seal);
                assert_eq!(live.wire.tail.terminal(), Some(false));
            }
            "failed write" => {
                transport::test_tls::fail_writes(&mut live.wire.socket);
                assert_eq!(live.push(105, Packet::Sound(vec![15])), Err(CONNECTION));
                assert_eq!(live.take_sound().len(), 1);
                assert_eq!(live.wire.tail.terminal(), Some(false));
            }
            _ => {
                assert_eq!(live.push(105, Packet::Sound(vec![15])), Err(CONNECTION));
                let unsent = live.take_sound();
                assert_eq!(unsent.len(), 1);
                assert_eq!(unsent[0].0, 105);
            }
        }
        if matches!(path, "legacy" | "blocked seal" | "spent legacy") {
            release.send(()).unwrap();
        }
        let tail1 = live.take_tail();
        drop(live);
        server1.join().unwrap();

        let (addr2, server2) = spawn_rtmps_successor(epoch2);
        let next = open_test_tls_broadcast(addr2, progress.clone()).unwrap();
        let recovered = next.missing_sound(tail1);
        assert_eq!(recovered.len(), 2);
        assert_eq!(recovered[0].0, 63);
        assert!(matches!(&recovered[0].1, Packet::Sound(b) if b.as_slice() == [13]));
        assert_eq!(recovered[1].0, 84);
        assert!(matches!(&recovered[1].1, Packet::Sound(b) if b.as_slice() == [14]));
        assert_eq!(
            progress.delivery(),
            Delivery {
                reconciled: 1,
                unverified: 0,
                requeued: 2,
                expired: 0,
                outside_tail: 0,
                earliest_expiry_ms: None,
                latest_expiry_ms: None,
                report_failed: false,
            }
        );
        next.stop_sending().unwrap();
        server2.join().unwrap();
    }
}

#[test]
fn opening_closing_is_retryable_and_trailing_feed_none_keeps_new_epoch_recovery() {
    // Part 1: pump(true) must honour Stopped publishing instead of failing non-retryably.
    {
        let epoch = 0x33u128;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut server, mut tcp) = transport::test_tls::accept(&listener);
            let mut rt = sapflow_rtmp::Connection::new(703);
            let mut buf = [0; 2048];
            loop {
                let n = transport::test_tls::read(&mut server, &mut tcp, &mut buf);
                rt.feed(&buf[..n]).unwrap();
                while let Some(ev) = rt.poll().unwrap() {
                    if let sapflow_rtmp::Event::Publish { .. } = ev {
                        let pre = rt.take_output();
                        if !pre.is_empty() {
                            transport::test_tls::write_all(&mut server, &mut tcp, &pre);
                        }
                        rt.accept_publish();
                        let _ = rt.take_output();
                        let mut burst = sf1_chunk(
                            "NetStream.Publish.Start",
                            Some(&format!("Started publishing. SF1:{epoch:032x}:5")),
                        );
                        let writer = sapflow_rtmp::chunk::ChunkWriter::default();
                        writer.write(
                            &mut burst,
                            3,
                            20,
                            1,
                            0,
                            &sf1_status(
                                "NetStream.Publish.Notify",
                                Some(&format!("Stopped publishing. SF1:{epoch:032x}:5")),
                            ),
                        );
                        server.writer().write_all(&burst).unwrap();
                        server.send_close_notify();
                        while server.wants_write() {
                            if server.write_tls(&mut tcp).is_err() {
                                break;
                            }
                        }
                        return;
                    }
                }
                let out = rt.take_output();
                if !out.is_empty() {
                    transport::test_tls::write_all(&mut server, &mut tcp, &out);
                }
            }
        });
        let err = open_test_tls_broadcast(addr, Progress::default())
            .err()
            .unwrap();
        assert_eq!(err, CONNECTION);
        assert!(retryable(err));
        server.join().unwrap();
    }

    // Part 2: trailing non-SF1 feed None keeps valid stopped; duplicate stop is rejected.
    for duplicate_stop in [false, true] {
        let epoch1 = 0x44u128;
        let epoch2 = 0x55u128;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr1 = listener.local_addr().unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
        let server1 = thread::spawn(move || {
            let (mut server, mut tcp) = transport::test_tls::accept(&listener);
            let mut rt = sapflow_rtmp::Connection::new(704);
            let mut buf = [0; 2048];
            let mut audio_seen = 0usize;
            loop {
                let n = transport::test_tls::read(&mut server, &mut tcp, &mut buf);
                rt.feed(&buf[..n]).unwrap();
                while let Some(ev) = rt.poll().unwrap() {
                    match ev {
                        sapflow_rtmp::Event::Publish { .. } => {
                            let pre = rt.take_output();
                            if !pre.is_empty() {
                                transport::test_tls::write_all(&mut server, &mut tcp, &pre);
                            }
                            rt.accept_publish();
                            let _ = rt.take_output();
                            let start = sf1_chunk(
                                "NetStream.Publish.Start",
                                Some(&format!("Started publishing. SF1:{epoch1:032x}:0")),
                            );
                            transport::test_tls::write_all(&mut server, &mut tcp, &start);
                        }
                        sapflow_rtmp::Event::Audio { data, .. } if data.get(1) == Some(&1) => {
                            audio_seen += 1;
                            if audio_seen == 3 {
                                ready_rx.recv_timeout(TIMEOUT).unwrap();
                                let mut shutdown = vec![];
                                let writer = sapflow_rtmp::chunk::ChunkWriter::default();
                                writer.write(
                                    &mut shutdown,
                                    3,
                                    20,
                                    1,
                                    0,
                                    &sf1_status(
                                        "NetStream.Publish.Notify",
                                        Some(&format!("Stopped publishing. SF1:{epoch1:032x}:1")),
                                    ),
                                );
                                if duplicate_stop {
                                    writer.write(
                                        &mut shutdown,
                                        3,
                                        20,
                                        1,
                                        0,
                                        &sf1_status(
                                            "NetStream.Publish.Notify",
                                            Some(&format!(
                                                "Stopped publishing. SF1:{epoch1:032x}:2"
                                            )),
                                        ),
                                    );
                                } else {
                                    // Malformed SetChunkSize forces Opening::feed to return None.
                                    writer.write(&mut shutdown, 2, 1, 0, 0, &[0; 3]);
                                }
                                server.writer().write_all(&shutdown).unwrap();
                                server.send_close_notify();
                                while server.wants_write() {
                                    server.write_tls(&mut tcp).unwrap();
                                }
                                drop(tcp);
                                done_tx.send(()).unwrap();
                                return;
                            }
                        }
                        _ => (),
                    }
                }
                let out = rt.take_output();
                if !out.is_empty() {
                    transport::test_tls::write_all(&mut server, &mut tcp, &out);
                }
            }
        });
        let progress = Progress::default();
        let mut live = open_test_tls_broadcast(addr1, progress.clone()).unwrap();
        for i in 0u64..3 {
            live.push(i * 21, Packet::Sound(vec![i as u8 + 20]))
                .unwrap();
        }
        ready_tx.send(()).unwrap();
        done_rx.recv_timeout(TIMEOUT).unwrap();
        transport::test_tls::wait_readable(&live.wire.socket);
        let push_result = live.push(63, Packet::Sound(vec![23]));
        if duplicate_stop {
            assert!(push_result.is_err());
        } else {
            assert_eq!(push_result, Err(CONNECTION));
        }
        let tail1 = live.take_tail();
        drop(live);
        server1.join().unwrap();

        let (addr2, server2) = spawn_rtmps_successor(epoch2);
        let next = open_test_tls_broadcast(addr2, progress.clone()).unwrap();
        let recovered = next.missing_sound(tail1);
        let report = progress.delivery();
        if duplicate_stop {
            assert!(recovered.is_empty());
            assert_eq!(
                (report.reconciled, report.unverified, report.requeued),
                (0, 1, 0)
            );
        } else {
            assert_eq!(recovered.len(), 2);
            assert_eq!(recovered[0].0, 21);
            assert_eq!(recovered[1].0, 42);
            assert_eq!(
                (report.reconciled, report.unverified, report.requeued),
                (1, 0, 2)
            );
        }
        next.stop_sending().unwrap();
        server2.join().unwrap();
    }
}

#[test]
fn progress_ending_reflects_end_take_without_stopping_established_streams() {
    for status in [Status::Sending, Status::AudioOnly] {
        let progress = Progress::default();
        assert!(!progress.ending());
        progress.set(status);
        progress.end_take();
        assert!(progress.ending());
        assert_eq!(progress.read(), status);
        assert!(progress.reconnect(1, 9, true).is_err());
        progress.restore_video();
        assert!(!progress.take_restore_request());
    }
    for status in [
        Status::Starting,
        Status::Reconnecting {
            attempt: 1,
            limit: 9,
            audio_only: false,
        },
    ] {
        let progress = Progress::default();
        progress.set(status);
        progress.end_take();
        assert!(progress.ending());
        assert_eq!(progress.read(), Status::Stopping);
    }
}

#[test]
fn picture_config_changed_detects_new_avcc_before_accepting_and_fails_explicitly() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let server = LocalServer::new(listener.local_addr().unwrap().port(), "test").unwrap();
    let receiver = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut rt = sapflow_rtmp::Connection::new(458);
        let mut buf = [0; 2048];
        let mut audio = vec![];
        let mut avccs = vec![];
        loop {
            let n = socket.read(&mut buf).unwrap();
            assert!(n > 0);
            rt.feed(&buf[..n]).unwrap();
            while let Some(ev) = rt.poll().unwrap() {
                match ev {
                    sapflow_rtmp::Event::Publish { .. } => rt.accept_publish(),
                    sapflow_rtmp::Event::Audio { timestamp, data } if data.get(1) == Some(&1) => {
                        audio.push(timestamp);
                    }
                    sapflow_rtmp::Event::Video { data, .. } if data.len() >= 5 && data[1] == 0 => {
                        avccs.push(data[5..].to_vec());
                    }
                    sapflow_rtmp::Event::Finished => return (audio, avccs),
                    _ => (),
                }
            }
            socket.write_all(&rt.take_output()).unwrap();
        }
    });
    let mut live = Broadcast::open(
        Destination::Local(server),
        Some(AacRate::Hz48000),
        Progress::default(),
    )
    .unwrap();
    let key = |avcc: Vec<u8>| Packet::Picture {
        avcc: Some(avcc),
        data: vec![3],
    };
    assert!(!live.picture_config_changed(&key(vec![1, 2])));

    // Pre-drain: picture 0 is still queued in Ordered while self.config is None.
    live.push(0, key(vec![1, 2])).unwrap();
    assert!(live.config.is_none());
    assert!(!live.picture_config_changed(&key(vec![1, 2])));
    assert!(!live.picture_config_changed(&picture(false)));
    assert!(!live.picture_config_changed(&sound()));
    assert!(!live.picture_config_changed(&key(vec![])));
    assert!(!live.picture_config_changed(&Packet::Picture {
        avcc: Some(vec![9, 9]),
        data: vec![],
    }));
    assert!(live.picture_config_changed(&key(vec![9, 9])));
    assert_eq!(live.push(33, key(vec![9, 9])), Err(FORMAT_CHANGED));
    assert!(!retryable(FORMAT_CHANGED));
    assert_eq!(live.pending.latest[0], Some(0));
    assert_eq!(live.pending.queues[0].len(), 1);
    assert_eq!(live.push(33, key(vec![])), Err(MEDIA));

    // Post-drain: self.config is set and queued audio remains intact on rejection.
    live.push(33, picture(false)).unwrap();
    live.push(0, sound()).unwrap();
    live.push(21, sound()).unwrap();
    live.push(42, sound()).unwrap();
    assert_eq!(live.config.as_deref(), Some(&[1, 2][..]));
    assert!(!live.picture_config_changed(&key(vec![1, 2])));
    assert!(live.picture_config_changed(&key(vec![9, 9])));
    assert_eq!(live.push(66, key(vec![9, 9])), Err(FORMAT_CHANGED));
    assert_eq!(live.pending.latest[0], Some(33));
    let held = live.take_sound();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].0, 42);

    live.finish().unwrap();
    assert_eq!(receiver.join().unwrap(), (vec![0, 21], vec![vec![1, 2]]));
}
