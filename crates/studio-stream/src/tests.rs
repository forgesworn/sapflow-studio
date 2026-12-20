use super::*;
use std::net::TcpListener;

fn queues(audio: bool) -> Ordered {
    Ordered {
        initial_pictures: 0,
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
