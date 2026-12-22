//! Private loopback regressions with exact, numbered audio payloads.
use super::*;

struct TestDir(std::path::PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "studio-recovery-{label}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wait_until(deadline: Instant, mut ready: impl FnMut() -> bool) {
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for condition");
        thread::sleep(Duration::from_millis(5));
    }
}

// Offer AAC until the publisher's main loop consumes the restore request
// and opens the picture gate, avoiding any race with `collect_available`
// inside the previous catch-up drain loop.
fn activate_restore(
    owner: &mut Owner,
    progress: &Progress,
    next_i: &mut u64,
    deadline: Instant,
) -> u64 {
    progress.restore_video();
    loop {
        let i = *next_i;
        *next_i += 1;
        let ms = i * 1024 / 48;
        owner.offer(ms, Packet::Sound(vec![i as u8])).unwrap();
        let step = Instant::now() + Duration::from_millis(25);
        while Instant::now() < step {
            if owner.queue.gate.ticket().is_some() && owner.queue.sent.load(Relaxed) >= ms {
                return ms;
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert!(Instant::now() < deadline, "timed out activating restore");
    }
}

#[derive(Default)]
struct MockConn {
    audio: Vec<(u32, Vec<u8>)>,
    video: Vec<(u32, Vec<u8>)>,
    avcc: Vec<Vec<u8>>,
    finished: bool,
}

struct PublishGate {
    conn_index: usize,
    arrived: mpsc::SyncSender<()>,
    release: mpsc::Receiver<()>,
}

#[derive(Clone, Copy)]
enum WireFault {
    // Drop the first connection after the opener has processed Publish.Start.
    DropAfterStart,
    // Drop after one unit, optionally advertising the next SF1 count.
    DropAfterOne(Option<u64>),
    // Keep the socket healthy but set or suppress its terminal count.
    Terminal(Option<u64>),
    Legacy,
}

fn receipt(start: bool, count: u64, confirm: bool) -> Vec<u8> {
    use sapflow_rtmp::{
        amf0::{Value, encode},
        chunk::ChunkWriter,
    };
    let (code, verb) = if start {
        ("Start", "Started")
    } else {
        ("Notify", "Stopped")
    };
    let mut payload = Vec::new();
    for value in [
        Value::String("onStatus".into()),
        Value::Number(0.),
        Value::Null,
        Value::Object(vec![
            ("level".into(), Value::String("status".into())),
            (
                if start && confirm {
                    "sf1Close"
                } else {
                    "unused"
                }
                .into(),
                Value::Boolean(true),
            ),
            (
                "code".into(),
                Value::String(format!("NetStream.Publish.{code}")),
            ),
            (
                "description".into(),
                Value::String(format!("{verb} publishing. SF1:{:032x}:{count}", 99)),
            ),
        ]),
    ] {
        encode(&value, &mut payload);
    }
    let writer = ChunkWriter::default();
    let mut out = Vec::new();
    if start {
        writer.write(&mut out, 2, 1, 0, 0, &128u32.to_be_bytes());
    }
    writer.write(&mut out, 3, 20, 1, 0, &payload);
    out
}

struct MockRtmp {
    port: u16,
    stop: Arc<AtomicBool>,
    conns: Arc<std::sync::Mutex<Vec<MockConn>>>,
    accept: Option<thread::JoinHandle<()>>,
}

impl MockRtmp {
    fn start(gate: Option<PublishGate>) -> Self {
        Self::with_disconnect(gate, None)
    }
    fn with_disconnect(gate: Option<PublishGate>, break_before_accept: Option<usize>) -> Self {
        Self::with_fault(gate, break_before_accept, None)
    }
    fn with_fault(
        gate: Option<PublishGate>,
        break_before_accept: Option<usize>,
        fault: Option<WireFault>,
    ) -> Self {
        use sapflow_rtmp::{Connection, Event};
        use std::io::{Read, Write};
        use std::net::{Ipv4Addr, TcpListener, TcpStream};
        use std::sync::Mutex;

        // Use the same RTMP parser as Sapflow. Stop a chosen publish at
        // the admission boundary without varying media timestamps.
        fn serve(
            mut socket: TcpStream,
            mut gate: Option<PublishGate>,
            index: usize,
            fault: Option<WireFault>,
        ) -> MockConn {
            let mut received = MockConn::default();
            socket.set_nodelay(true).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            socket
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut conn = Connection::new(2);
            let mut bytes = [0; 16384];
            while let Ok(n) = socket.read(&mut bytes) {
                if n == 0 {
                    break;
                }
                conn.feed(&bytes[..n]).unwrap();
                while let Some(event) = conn.poll().unwrap() {
                    match event {
                        Event::Publish { .. } => {
                            if index == 0 && matches!(fault, Some(WireFault::DropAfterStart)) {
                                conn.accept_publish();
                                socket.write_all(&conn.take_output()).unwrap();
                                let g = gate.take().unwrap();
                                g.release.recv_timeout(Duration::from_secs(5)).unwrap();
                                socket.shutdown(std::net::Shutdown::Both).unwrap();
                                g.arrived.send(()).unwrap();
                                return received;
                            }
                            if let Some(g) = gate.take() {
                                g.arrived.send(()).unwrap();
                                g.release.recv_timeout(Duration::from_secs(5)).unwrap();
                            }
                            let start = match fault {
                                Some(WireFault::Legacy | WireFault::Terminal(_)) => Some(0),
                                Some(WireFault::DropAfterOne(count)) => {
                                    count.map(|n| if index == 0 { 0 } else { n })
                                }
                                None | Some(WireFault::DropAfterStart) => None,
                            };
                            if let Some(count) = start {
                                socket.write_all(&conn.take_output()).unwrap();
                                conn.accept_publish();
                                let _ = conn.take_output();
                                socket
                                    .write_all(&receipt(
                                        true,
                                        count,
                                        !matches!(fault, Some(WireFault::Legacy)),
                                    ))
                                    .unwrap();
                            } else {
                                conn.accept_publish();
                            }
                        }
                        Event::Audio { timestamp, data } if data.get(1) == Some(&1) => {
                            received.audio.push((timestamp, data[2..].to_vec()));
                            if index == 0 && matches!(fault, Some(WireFault::DropAfterOne(_))) {
                                return received;
                            }
                        }
                        Event::Video { timestamp, data } if data.len() >= 5 => match data[1] {
                            0 => received.avcc.push(data[5..].to_vec()),
                            1 => received.video.push((timestamp, data[5..].to_vec())),
                            _ => panic!("Unexpected AVC packet"),
                        },
                        Event::Finished => {
                            received.finished = true;
                            let count = match fault {
                                Some(WireFault::Legacy) => None,
                                Some(WireFault::Terminal(n)) => n,
                                Some(WireFault::DropAfterOne(n)) => {
                                    n.map(|before| before + received.audio.len() as u64)
                                }
                                None | Some(WireFault::DropAfterStart) => None,
                            };
                            if let Some(n) = count {
                                let _ = socket.write_all(&receipt(false, n, false));
                            }
                            return received;
                        }
                        _ => {}
                    }
                }
                if socket.write_all(&conn.take_output()).is_err() {
                    break;
                }
            }
            received
        }

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let conns: Arc<Mutex<Vec<MockConn>>> = Arc::new(Mutex::new(Vec::new()));
        let stop_flag = stop.clone();
        let shared = conns.clone();
        let accept = thread::spawn(move || {
            let mut workers = Vec::new();
            let mut pending_gate = gate;
            while let Ok((socket, _)) = listener.accept() {
                if stop_flag.load(Relaxed) {
                    break;
                }
                let index = {
                    let mut guard = shared.lock().unwrap();
                    let idx = guard.len();
                    guard.push(MockConn::default());
                    idx
                };
                let conn_gate = pending_gate.take_if(|g| g.conn_index == index);
                if break_before_accept == Some(index) {
                    if let Some(g) = conn_gate {
                        g.arrived.send(()).unwrap();
                        g.release.recv_timeout(Duration::from_secs(5)).unwrap();
                    }
                    drop(socket);
                    continue;
                }
                let slot = shared.clone();
                workers.push(thread::spawn(move || {
                    let result = serve(socket, conn_gate, index, fault);
                    slot.lock().unwrap()[index] = result;
                }));
            }
            for w in workers {
                w.join().unwrap();
            }
        });
        Self {
            port,
            stop,
            conns,
            accept: Some(accept),
        }
    }

    fn server(&self, audio_fallback: bool) -> Destination {
        let mut target = LocalServer::new(self.port, "test").unwrap();
        target.audio_fallback = audio_fallback;
        Destination::Local(target)
    }

    fn finish(mut self) -> Vec<MockConn> {
        self.shutdown();
        std::mem::take(&mut *self.conns.lock().unwrap())
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Relaxed);
        let _ = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, self.port));
        if let Some(handle) = self.accept.take() {
            handle.join().unwrap();
        }
    }
}

impl Drop for MockRtmp {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[test]
fn take_end_on_sending_flushes_all_audio_without_handover() {
    let deadline = Instant::now() + Duration::from_secs(8);
    // 1) Sending + end_take() + 41 queued AAC (triggers picture_starved at 40) + owner.end().
    {
        let mock = MockRtmp::start(None);
        let dir = TestDir::new("end-40-aac");
        let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
        let mut owner = owner.unwrap();
        owner
            .offer(
                0,
                Packet::Picture {
                    avcc: Some(vec![1, 2]),
                    data: vec![3],
                },
            )
            .unwrap();
        owner
            .offer(
                33,
                Packet::Picture {
                    avcc: None,
                    data: vec![3],
                },
            )
            .unwrap();
        for i in 0u64..2 {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        wait_until(deadline, || progress.read() == StreamStatus::Sending);
        progress.end_take();
        for i in 2u64..43 {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        owner.end();
        drop(owner);
        wait_until(deadline, || {
            progress.read().finished() && !progress.report_pending()
        });
        let conns = mock.finish();
        assert_eq!(progress.recoveries(), 0);
        assert!(
            matches!(progress.read(), StreamStatus::Failed(msg) if msg.contains("out of sync")),
            "{:?}",
            progress.read()
        );
        assert_eq!(conns.len(), 1);
        assert!(conns[0].finished);
        let heard: Vec<u8> = conns[0].audio.iter().map(|(_, b)| b[0]).collect();
        assert_eq!(heard, (0u8..43).collect::<Vec<_>>());
    }

    // 2) Sending + end_take() + shed + in-sync end finishes cleanly as Sent without handover.
    {
        let mock = MockRtmp::start(None);
        let dir = TestDir::new("end-shed-sync");
        let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
        let mut owner = owner.unwrap();
        owner
            .offer(
                0,
                Packet::Picture {
                    avcc: Some(vec![1, 2]),
                    data: vec![3],
                },
            )
            .unwrap();
        owner
            .offer(
                33,
                Packet::Picture {
                    avcc: None,
                    data: vec![3],
                },
            )
            .unwrap();
        for i in 0u64..2 {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        wait_until(deadline, || progress.read() == StreamStatus::Sending);
        progress.end_take();
        owner.queue.gate.shed(owner.queue.gate.ticket());
        for i in 2u64..4 {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        owner
            .offer(
                66,
                Packet::Picture {
                    avcc: None,
                    data: vec![3],
                },
            )
            .unwrap();
        owner.end();
        drop(owner);
        wait_until(deadline, || {
            progress.read().finished() && !progress.report_pending()
        });
        let conns = mock.finish();
        assert_eq!(progress.read(), StreamStatus::Sent);
        assert_eq!(progress.recoveries(), 0);
        assert_eq!(conns.len(), 1);
        assert!(conns[0].finished);
        let heard: Vec<u8> = conns[0].audio.iter().map(|(_, b)| b[0]).collect();
        assert_eq!(heard, vec![0, 1, 2, 3]);
    }

    // 3) opening_rescue + immediate owner.end() delivers all opening AAC via AudioOnly.
    {
        let mock = MockRtmp::start(None);
        let dir = TestDir::new("opening-rescue-end");
        let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
        let mut owner = owner.unwrap();
        for i in 0u64..120 {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        owner.end();
        drop(owner);
        wait_until(deadline, || {
            progress.read().finished() && !progress.report_pending()
        });
        let conns = mock.finish();
        assert_eq!(progress.read(), StreamStatus::Sent);
        assert_eq!(progress.recoveries(), 1);
        assert_eq!(conns.len(), 2);
        assert!(conns[0].finished);
        assert!(conns[1].finished);
        let heard: Vec<u8> = conns[1].audio.iter().map(|(_, b)| b[0]).collect();
        assert_eq!(heard, (0u8..120).collect::<Vec<_>>());
    }

    // 4) Explicit cancellation via stop_sending() stops cleanly without reconnecting.
    {
        let mock = MockRtmp::start(None);
        let dir = TestDir::new("cancel-sending");
        let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
        let mut owner = owner.unwrap();
        owner
            .offer(
                0,
                Packet::Picture {
                    avcc: Some(vec![1, 2]),
                    data: vec![3],
                },
            )
            .unwrap();
        owner
            .offer(
                33,
                Packet::Picture {
                    avcc: None,
                    data: vec![3],
                },
            )
            .unwrap();
        owner.offer(0, Packet::Sound(vec![0])).unwrap();
        wait_until(deadline, || progress.read() == StreamStatus::Sending);
        progress.stop_sending();
        let _ = owner.offer(21, Packet::Sound(vec![1]));
        owner.end();
        drop(owner);
        wait_until(deadline, || {
            progress.read().finished() && !progress.report_pending()
        });
        let conns = mock.finish();
        assert_eq!(progress.read(), StreamStatus::Stopped);
        assert_eq!(progress.recoveries(), 0);
        assert_eq!(conns.len(), 1);
    }
}

#[test]
fn prepare_handover_returns_true_after_collecting_audio_up_to_end() {
    let (tx, rx) = mpsc::sync_channel(8);
    let queue = Arc::new(Queue {
        rescue_audio: true,
        ..Queue::default()
    });
    let mut owner = Owner {
        secondary: None,
        tx,
        queue: queue.clone(),
        video: VideoBudget::default(),
        newest: 0,
        rate: Arc::default(),
    };
    owner.offer(21, Packet::Sound(vec![1])).unwrap();
    owner.offer(42, Packet::Sound(vec![2])).unwrap();
    owner.end();
    let progress = Progress::default();
    let link = Link {
        dest: Destination::Local(LocalServer::new(1, "test").unwrap()),
        audio: Some(AacRate::Hz48000),
        progress: &progress,
        queue: &queue,
        rx: &rx,
        audio_only: false,
        attempts: 0,
        healthy: None,
    };
    let mut held = Backlog::default();
    assert!(link.prepare_handover(&mut held));
    assert!(queue.gate.ticket().is_none());
    assert_eq!(queue.samples.load(Relaxed), 0);
    assert_eq!(held.sound, [(21, vec![1]), (42, vec![2])]);
}

#[test]
fn empty_backlog_restore_switches_to_audio_only_on_stalled_frame_three() {
    restore_after_pair(PairTail::Stall);
}

#[test]
fn final_restore_pair_after_the_last_aac_leaves_the_unused_socket_empty() {
    restore_after_pair(PairTail::End);
}

#[test]
fn delayed_aac_releases_all_dependent_pictures_or_rescues_on_the_picture_limit() {
    restore_after_pair(PairTail::LateAudio);
    restore_after_pair(PairTail::Full);
}

#[test]
fn a_burst_after_the_first_restored_aac_sheds_only_video() {
    restore_after_pair(PairTail::Burst);
}

#[test]
fn duplicate_or_oversize_picture_after_restore_keeps_every_aac_unit() {
    restore_after_pair(PairTail::Duplicate);
    restore_after_pair(PairTail::Oversize);
}

#[test]
fn shed_reference_before_the_first_restored_aac_never_releases_the_pair() {
    restore_after_pair(PairTail::ShedBeforeAudio);
}

#[test]
fn shed_opening_idr_starts_with_one_audio_only_connection() {
    let mock = MockRtmp::start(None);
    let dir = TestDir::new("opening-idr-oversize");
    let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
    let mut owner = owner.unwrap();
    owner
        .offer(
            23,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![3; MAX_PACKET_BYTES + 1],
            },
        )
        .unwrap();
    // One AAC access unit alone must be enough. No later picture or
    // prolonged run of audio should be needed to reveal a known loss.
    owner.offer(0, Packet::Sound(vec![0])).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    wait_until(deadline, || progress.read() == StreamStatus::AudioOnly);
    for i in 1u64..16 {
        owner
            .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
            .unwrap();
    }
    owner.end();
    drop(owner);
    wait_until(deadline, || {
        progress.read().finished() && !progress.report_pending()
    });
    assert_eq!(progress.read(), StreamStatus::Sent);
    let conns = mock.finish();
    assert_eq!(conns.len(), 1);
    assert!(conns[0].finished && conns[0].video.is_empty());
    assert_eq!(
        conns[0].audio.iter().map(|(_, b)| b[0]).collect::<Vec<_>>(),
        (0..16).collect::<Vec<_>>()
    );
}

#[test]
fn direct_audio_only_drains_a_slow_open_on_one_healthy_socket() {
    let mock = MockRtmp::start(None);
    let dir = TestDir::new("direct-slow-open");
    let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
    let owner = owner.unwrap();
    let queue = &owner.queue;
    queue.gate.shed(queue.gate.ticket());
    // Simulate the queue timestamps after transport + RTMP set-up took
    // four seconds. Use a real peer and normal admission for the drain.
    let start = Instant::now() - Duration::from_secs(4);
    for i in 0..188u64 {
        let ms = i * 1024 / 48;
        queue.bytes.fetch_add(1, Relaxed);
        queue.samples.fetch_add(1, Relaxed);
        owner
            .tx
            .try_send(Message::Sample(
                start + Duration::from_millis(ms),
                ms,
                1,
                Packet::Sound(vec![i as u8]),
            ))
            .unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    wait_until(deadline, || queue.sent.load(Relaxed) == 187 * 1024 / 48);
    owner.end();
    drop(owner);
    wait_until(deadline, || {
        progress.read().finished() && !progress.report_pending()
    });
    assert_eq!(progress.read(), StreamStatus::Sent);
    assert_eq!(progress.recoveries(), 0);
    let conns = mock.finish();
    assert_eq!(conns.len(), 1);
    assert!(conns[0].finished && conns[0].video.is_empty());
    assert_eq!(
        conns[0].audio.iter().map(|(_, b)| b[0]).collect::<Vec<_>>(),
        (0..188).collect::<Vec<_>>()
    );
}

#[test]
#[cfg(target_os = "macos")]
fn native_loss_without_fallback_refuses_the_primary_but_keeps_the_backup() {
    use std::net::{Ipv4Addr, UdpSocket};
    let mock = MockRtmp::start(None);
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut server = LocalServer::new(mock.port, "test").unwrap();
    server.secondary = Some(
        studio_stream::Secondary::new(
            &socket.local_addr().unwrap().to_string(),
            "live/event-secondary",
            "",
        )
        .unwrap(),
    );
    let dir = TestDir::new("loss-secondary");
    let (progress, _, owner) =
        publisher(Destination::Local(server), &dir.0, Some(AacRate::Hz48000));
    let mut owner = owner.unwrap();
    // SAFETY: the sole producer reports a failed first encoder generation.
    unsafe {
        studio_offer(
            &mut owner,
            false,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            0,
        );
    }
    owner.offer(0, Packet::Sound(vec![7])).unwrap();
    assert!(progress.secondary_active());
    assert!(matches!(progress.read(), StreamStatus::Failed(reason) if reason.contains("picture")));
    assert_eq!(owner.queue.samples.load(Relaxed), 0);
    owner.end();
    drop(owner);
    progress.stop_sending();
    wait_until(Instant::now() + Duration::from_secs(3), || {
        !progress.secondary_active() && !progress.report_pending()
    });
    assert!(mock.finish().is_empty());
}

#[test]
fn direct_audio_only_retries_a_disconnect_before_the_first_media_write() {
    let (closed, notice) = mpsc::sync_channel(1);
    let (release, ready) = mpsc::sync_channel(1);
    let gate = PublishGate {
        conn_index: 0,
        arrived: closed,
        release: ready,
    };
    let mock = MockRtmp::with_fault(Some(gate), None, Some(WireFault::DropAfterStart));
    let (tx, rx) = mpsc::sync_channel(MEDIA_SLOTS + 1);
    let queue = Arc::new(Queue {
        rescue_audio: true,
        ..Default::default()
    });
    let mut owner = Owner {
        secondary: None,
        tx,
        queue: queue.clone(),
        video: VideoBudget::default(),
        newest: 0,
        rate: Arc::default(),
    };
    // Discard an already queued picture on the direct sound-only opener.
    // Its retirement tells the peer that admission has actually completed.
    owner
        .offer(
            23,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![3],
            },
        )
        .unwrap();
    owner.invalid_picture(owner.queue.gate.ticket()).unwrap();
    let dest = mock.server(true);
    let worker =
        thread::spawn(move || publish(dest, Some(AacRate::Hz48000), &queue.progress, &queue, rx));
    let deadline = Instant::now() + Duration::from_secs(5);
    wait_until(deadline, || owner.queue.sent.load(Relaxed) == 23);
    assert_eq!(owner.queue.progress.read(), StreamStatus::Starting);
    release.send(()).unwrap();
    notice.recv_timeout(Duration::from_secs(5)).unwrap();
    for i in 0..16u64 {
        owner
            .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
            .unwrap();
    }
    owner.end();
    let progress = owner.queue.progress.clone();
    drop(owner);
    worker.join().unwrap().unwrap();
    assert_eq!(progress.read(), StreamStatus::Sent);
    assert_eq!(progress.recoveries(), 1);
    let conns = mock.finish();
    assert_eq!(conns.len(), 2);
    assert!(conns[0].audio.is_empty() && !conns[0].finished);
    assert!(conns[1].finished && conns[1].video.is_empty());
    assert_eq!(
        conns[1].audio.iter().map(|(_, b)| b[0]).collect::<Vec<_>>(),
        (0..16).collect::<Vec<_>>()
    );
}

#[derive(PartialEq)]
enum PairTail {
    End,
    Stall,
    LateAudio,
    Full,
    Burst,
    Duplicate,
    Oversize,
    ShedBeforeAudio,
}

fn restore_after_pair(tail: PairTail) {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mock = MockRtmp::start(None);
    let dir = TestDir::new("empty-restore-switch");
    let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
    let mut owner = owner.unwrap();
    let mut next_i = 0u64;
    while next_i < 105 {
        owner
            .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
            .unwrap();
        next_i += 1;
    }
    wait_until(deadline, || {
        progress.read() == StreamStatus::AudioOnly
            && owner.queue.sent.load(Relaxed) >= 104 * 1024 / 48
    });

    let last_ms = activate_restore(&mut owner, &progress, &mut next_i, deadline);
    let _ = owner.take_keyframe_request();
    let cand_ms = last_ms + 40;
    let open1_ms = cand_ms + 20;
    let open2_ms = open1_ms + 33;

    // Candidate keyframe triggers restore; open A/V with empty held backlog.
    owner
        .offer(
            cand_ms,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![3],
            },
        )
        .unwrap();
    wait_until(deadline, || {
        matches!(
            progress.read(),
            StreamStatus::Reconnecting {
                audio_only: false,
                ..
            }
        ) && owner.queue.gate.ticket().is_some()
            && owner.take_keyframe_request()
    });

    // Two opening pictures without audio leave status in Reconnecting.
    owner
        .offer(
            open1_ms,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![3],
            },
        )
        .unwrap();
    owner
        .offer(
            open2_ms,
            Packet::Picture {
                avcc: None,
                data: vec![3],
            },
        )
        .unwrap();
    wait_until(deadline, || {
        owner.queue.samples.load(Relaxed) == 0 && owner.queue.sent.load(Relaxed) >= cand_ms
    });
    assert!(matches!(
        progress.read(),
        StreamStatus::Reconnecting {
            audio_only: false,
            ..
        }
    ));

    let after_audio = matches!(
        tail,
        PairTail::Burst | PairTail::Duplicate | PairTail::Oversize
    );
    // A stalled third frame or a full opening must fall back without
    // sending an incomplete dependency chain. Otherwise keep every frame.
    if tail != PairTail::End {
        let (count, step) = match tail {
            PairTail::Full => (MAX_OPENING_PICTURES - 1, 1),
            PairTail::Stall => (1, 1000),
            PairTail::Burst => (38, 1),
            PairTail::Duplicate | PairTail::Oversize | PairTail::ShedBeforeAudio => (0, 1),
            _ => (1, 33),
        };
        for n in 1..=count {
            owner
                .offer(
                    open2_ms + n as u64 * step,
                    Packet::Picture {
                        avcc: None,
                        data: vec![4],
                    },
                )
                .unwrap();
        }
        if tail == PairTail::ShedBeforeAudio {
            // Both opening pictures are buffered and the worker is waiting
            // for AAC. Lose their next reference before that sound arrives.
            owner
                .offer(
                    open2_ms + 33,
                    Packet::Picture {
                        avcc: None,
                        data: vec![5; MAX_PACKET_BYTES + 1],
                    },
                )
                .unwrap();
        }
        if after_audio {
            // This AAC precedes both pictures. With 40 opening pictures
            // it leaves 38 queued, so the eleventh new picture overflows
            // Ordered unless the publisher hands over before admission.
            owner
                .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
                .unwrap();
            next_i += 1;
            wait_until(deadline, || progress.read() == StreamStatus::Sending);
            let burst = if tail == PairTail::Burst { 11 } else { 1 };
            for n in 1..=burst {
                let ms = if tail == PairTail::Duplicate {
                    open2_ms
                } else {
                    open2_ms + count as u64 + n
                };
                let size = if tail == PairTail::Oversize {
                    (1 << 20) - 4
                } else {
                    1
                };
                owner
                    .offer(
                        ms,
                        Packet::Picture {
                            avcc: None,
                            data: vec![5; size],
                        },
                    )
                    .unwrap();
            }
        }
        for _ in 0..10 {
            owner
                .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
                .unwrap();
            next_i += 1;
        }
        let status = if tail == PairTail::LateAudio {
            StreamStatus::Sending
        } else {
            StreamStatus::AudioOnly
        };
        wait_until(deadline, || progress.read() == status);
        for _ in 0..5 {
            owner
                .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
                .unwrap();
            next_i += 1;
        }
    }
    owner.end();
    drop(owner);
    wait_until(deadline, || {
        progress.read().finished() && !progress.report_pending()
    });
    let conns = mock.finish();
    assert_eq!(progress.read(), StreamStatus::Sent);
    assert_eq!(
        conns.len(),
        if after_audio
            || matches!(
                tail,
                PairTail::Stall | PairTail::Full | PairTail::ShedBeforeAudio
            )
        {
            4
        } else {
            3
        }
    );
    assert!(conns.iter().all(|c| c.finished));
    if after_audio {
        assert_eq!(conns[2].video.len(), 2);
        assert_eq!(conns[2].audio.len(), 1);
        assert!(conns[3].video.is_empty());
        assert_eq!(conns[3].audio.len(), 15);
    } else if tail == PairTail::LateAudio {
        assert_eq!(
            conns[2].video.iter().map(|(_, d)| d[0]).collect::<Vec<_>>(),
            [3, 3, 4]
        );
    } else {
        assert!(conns[2].video.is_empty() && conns[2].audio.is_empty());
        if tail == PairTail::ShedBeforeAudio {
            assert!(conns[3].video.is_empty());
            assert_eq!(conns[3].audio.len(), 15);
        }
    }
    let heard: Vec<u8> = conns
        .iter()
        .flat_map(|c| c.audio.iter().map(|(_, b)| b[0]))
        .collect();
    assert_eq!(heard, (0..next_i as u8).collect::<Vec<_>>());
}

#[test]
fn avcc_change_rescues_audio_with_fallback_and_fails_without() {
    let deadline = Instant::now() + Duration::from_secs(8);
    for fallback in [true, false] {
        let mock = MockRtmp::start(None);
        let dir = TestDir::new(if fallback {
            "avcc-fallback"
        } else {
            "avcc-strict"
        });
        let (progress, _, owner) = publisher(mock.server(fallback), &dir.0, Some(AacRate::Hz48000));
        let mut owner = owner.unwrap();
        owner
            .offer(
                0,
                Packet::Picture {
                    avcc: Some(vec![1, 2]),
                    data: vec![3],
                },
            )
            .unwrap();
        owner
            .offer(
                33,
                Packet::Picture {
                    avcc: None,
                    data: vec![3],
                },
            )
            .unwrap();
        for i in 0u64..2 {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        wait_until(deadline, || {
            progress.read() == StreamStatus::Sending && owner.queue.sent.load(Relaxed) >= 21
        });
        for i in 2u64..7 {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        wait_until(deadline, || {
            owner.queue.samples.load(Relaxed) == 0
                && owner.queue.sent.load(Relaxed) >= 6 * 1024 / 48
        });
        owner
            .offer(
                150,
                Packet::Picture {
                    avcc: Some(vec![9, 9]),
                    data: vec![3],
                },
            )
            .unwrap();
        if fallback {
            wait_until(deadline, || progress.read() == StreamStatus::AudioOnly);
            for i in 7u64..12 {
                owner
                    .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                    .unwrap();
            }
            owner.end();
            drop(owner);
            wait_until(deadline, || {
                progress.read().finished() && !progress.report_pending()
            });
            let conns = mock.finish();
            assert_eq!(progress.read(), StreamStatus::Sent);
            assert_eq!(progress.recoveries(), 1);
            assert_eq!(conns.len(), 2);
            assert!(conns[0].finished);
            assert!(conns[1].finished);
            assert_eq!(conns[0].avcc, vec![vec![1, 2]]);
            let heard: Vec<u8> = conns[0]
                .audio
                .iter()
                .chain(&conns[1].audio)
                .map(|(_, b)| b[0])
                .collect();
            assert_eq!(heard, (0u8..12).collect::<Vec<_>>());
        } else {
            wait_until(deadline, || progress.read().finished());
            drop(owner);
            let conns = mock.finish();
            assert_eq!(
                progress.read(),
                StreamStatus::Failed("Stream picture format changed. Check the camera.")
            );
            assert_eq!(progress.recoveries(), 0);
            assert_eq!(conns.len(), 1);
            assert_eq!(conns[0].avcc, vec![vec![1, 2]]);
        }
    }
}

#[test]
fn rejected_or_stalled_restore_resets_discarding_and_clears_shed() {
    let deadline = Instant::now() + Duration::from_secs(8);
    for stall_with_shed in [false, true] {
        let mock = MockRtmp::start(None);
        let dir = TestDir::new(if stall_with_shed {
            "restore-stalled"
        } else {
            "restore-rejected"
        });
        let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
        let mut owner = owner.unwrap();
        let mut next_i = 0u64;
        while next_i < 105 {
            owner
                .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
                .unwrap();
            next_i += 1;
        }
        wait_until(deadline, || {
            progress.read() == StreamStatus::AudioOnly
                && owner.queue.sent.load(Relaxed) >= 104 * 1024 / 48
        });
        let last_ms = activate_restore(&mut owner, &progress, &mut next_i, deadline);
        let marker = last_ms + 40;
        if stall_with_shed {
            owner.queue.gate.shed(owner.queue.gate.ticket());
            owner
                .offer(
                    marker,
                    Packet::Picture {
                        avcc: None,
                        data: vec![3],
                    },
                )
                .unwrap();
        } else {
            progress.end_take();
            owner
                .offer(
                    marker,
                    Packet::Picture {
                        avcc: Some(vec![1, 2]),
                        data: vec![3],
                    },
                )
                .unwrap();
        }
        owner
            .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
            .unwrap();
        next_i += 1;
        wait_until(deadline, || {
            owner.queue.samples.load(Relaxed) == 0 && owner.queue.sent.load(Relaxed) >= marker
        });
        assert!(owner.queue.gate.ticket().is_none());
        assert!(!owner.queue.gate.lost());
        assert!(!owner.take_keyframe_request());
        assert_eq!(progress.read(), StreamStatus::AudioOnly);

        owner
            .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
            .unwrap();
        next_i += 1;
        owner.end();
        drop(owner);
        wait_until(deadline, || {
            progress.read().finished() && !progress.report_pending()
        });
        let conns = mock.finish();
        assert_eq!(progress.read(), StreamStatus::Sent);
        assert_eq!(conns.len(), 2);
        let heard: Vec<u8> = conns[1].audio.iter().map(|(_, b)| b[0]).collect();
        assert_eq!(heard, (0..next_i as u8).collect::<Vec<_>>());
    }
}

#[test]
fn non_fallback_reconnect_drains_stale_queue_and_avoids_full() {
    let mock = MockRtmp::start(None);
    let dest = mock.server(false);
    let (tx, rx) = mpsc::sync_channel(MEDIA_SLOTS + 1);
    let queue = Arc::new(Queue {
        rescue_audio: false,
        ..Queue::default()
    });
    let progress = queue.progress.clone();
    let mut initial =
        Broadcast::open(dest.clone(), Some(AacRate::Hz48000), progress.clone()).unwrap();
    initial
        .push(
            0,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![3],
            },
        )
        .unwrap();
    initial
        .push(
            33,
            Packet::Picture {
                avcc: None,
                data: vec![3],
            },
        )
        .unwrap();
    initial.push(0, Packet::Sound(vec![4])).unwrap();
    assert_eq!(progress.read(), StreamStatus::Sending);
    drop(initial);

    let mut owner = Owner {
        secondary: None,
        tx,
        queue: queue.clone(),
        video: VideoBudget::default(),
        newest: 0,
        rate: Arc::default(),
    };
    for i in 0..570u64 {
        let packet = if i % 2 == 0 {
            Packet::Picture {
                avcc: (i == 0).then(|| vec![1, 2]),
                data: vec![5; 64],
            }
        } else {
            Packet::Sound(vec![6; 32])
        };
        owner.offer(100 + i * 10, packet).unwrap();
    }
    assert_eq!(queue.samples.load(Relaxed), 570);

    let mut link = Link {
        dest,
        audio: Some(AacRate::Hz48000),
        progress: &progress,
        queue: &queue,
        rx: &rx,
        audio_only: false,
        attempts: 0,
        healthy: None,
    };
    let mut held = Backlog {
        progress: Some(progress.clone()),
        ..Default::default()
    };
    let stream = link.reconnect(false, &mut held).unwrap();
    assert_eq!(queue.samples.load(Relaxed), 0);
    assert_eq!(queue.bytes.load(Relaxed), 0);
    assert!(held.sound.is_empty());
    assert_eq!(progress.delivery().expired, 0);
    assert!(queue.gate.ticket().is_some());

    for i in 0..20u64 {
        owner
            .offer(
                10_000 + i * 33,
                Packet::Picture {
                    avcc: (i == 0).then(|| vec![1, 2]),
                    data: vec![7; 64],
                },
            )
            .unwrap();
    }
    assert_eq!(queue.samples.load(Relaxed), 20);
    stream.stop_sending().unwrap();
    let _ = mock.finish();
}

#[test]
fn held_over_opening_hold_skips_opening_and_hands_over_cleanly() {
    // Unit check: held > 750 ms skips opening immediately without requesting a keyframe.
    {
        let (tx, rx) = mpsc::sync_channel(8);
        let queue = Arc::new(Queue {
            rescue_audio: true,
            ..Queue::default()
        });
        let mut owner = Owner {
            secondary: None,
            tx,
            queue: queue.clone(),
            video: VideoBudget::default(),
            newest: 0,
            rate: Arc::default(),
        };
        let progress = Progress::default();
        let link = Link {
            dest: Destination::Local(LocalServer::new(1, "test").unwrap()),
            audio: Some(AacRate::Hz48000),
            progress: &progress,
            queue: &queue,
            rx: &rx,
            audio_only: false,
            attempts: 1,
            healthy: None,
        };
        let mut held = Backlog::default();
        held.push(0, Packet::Sound(vec![1]));
        held.push(751, Packet::Sound(vec![2]));
        let start = Instant::now();
        assert!(matches!(
            link.opening(&mut held, Some(0)),
            Ok(Restart::AudioOnly)
        ));
        assert!(start.elapsed() < Duration::from_millis(100));
        assert!(!owner.take_keyframe_request());

        // Growing past 750 ms during opening also exits immediately.
        let mut growing = Backlog::default();
        growing.push(0, Packet::Sound(vec![1]));
        owner.offer(751, Packet::Sound(vec![2])).unwrap();
        let start = Instant::now();
        assert!(matches!(
            link.opening(&mut growing, Some(0)),
            Ok(Restart::AudioOnly)
        ));
        assert!(start.elapsed() < Duration::from_millis(100));
        assert_eq!(growing.sound.len(), 2);

        // Changed avcC between first and second opening pictures falls back to AudioOnly.
        let mut empty = Backlog::default();
        owner
            .offer(
                100,
                Packet::Picture {
                    avcc: Some(vec![1, 2]),
                    data: vec![3],
                },
            )
            .unwrap();
        owner
            .offer(
                133,
                Packet::Picture {
                    avcc: Some(vec![9, 9]),
                    data: vec![3],
                },
            )
            .unwrap();
        assert!(matches!(
            link.opening(&mut empty, Some(100)),
            Ok(Restart::AudioOnly)
        ));
    }

    // End-to-end: held growing > 750 ms during restore handshake skips opening and calls handover().
    let deadline = Instant::now() + Duration::from_secs(8);
    let (arrived_tx, arrived_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let mock = MockRtmp::start(Some(PublishGate {
        conn_index: 2,
        arrived: arrived_tx,
        release: release_rx,
    }));
    let dir = TestDir::new("held-skip-opening");
    let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
    let mut owner = owner.unwrap();
    let mut next_i = 0u64;
    while next_i < 105 {
        owner
            .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
            .unwrap();
        next_i += 1;
    }
    wait_until(deadline, || {
        progress.read() == StreamStatus::AudioOnly
            && owner.queue.sent.load(Relaxed) >= 104 * 1024 / 48
    });
    let last_ms = activate_restore(&mut owner, &progress, &mut next_i, deadline);
    owner
        .offer(
            last_ms + 40,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![3],
            },
        )
        .unwrap();
    arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    // Offer 40 AAC units (~832 ms > 750 ms) while connection 2's publish is pending.
    for _ in 0..40 {
        owner
            .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
            .unwrap();
        next_i += 1;
    }
    let start = Instant::now();
    release_tx.send(()).unwrap();
    wait_until(deadline, || progress.read() == StreamStatus::AudioOnly);
    assert!(start.elapsed() < Duration::from_millis(500));

    owner.end();
    drop(owner);
    wait_until(deadline, || {
        progress.read().finished() && !progress.report_pending()
    });
    let conns = mock.finish();
    assert_eq!(progress.read(), StreamStatus::Sent);
    assert_eq!(conns.len(), 4);
    assert!(conns[2].finished);
    assert!(conns[2].video.is_empty());
    let heard: Vec<u8> = conns[1]
        .audio
        .iter()
        .chain(&conns[3].audio)
        .map(|(_, b)| b[0])
        .collect();
    assert_eq!(heard, (0..next_i as u8).collect::<Vec<_>>());
}

#[test]
fn closing_stalled_picture_never_strands_aac_on_the_existing_socket() {
    for failure in ["format", "jump", "freeze"] {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mock = MockRtmp::start(None);
        let dir = TestDir::new("end-video");
        let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
        let mut owner = owner.unwrap();
        owner
            .offer(
                0,
                Packet::Picture {
                    avcc: Some(vec![1, 2]),
                    data: vec![3],
                },
            )
            .unwrap();
        owner
            .offer(
                33,
                Packet::Picture {
                    avcc: None,
                    data: vec![3],
                },
            )
            .unwrap();
        for i in 0u64..2 {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        wait_until(deadline, || progress.read() == StreamStatus::Sending);
        progress.end_take();

        if failure != "freeze" {
            owner
                .offer(
                    if failure == "jump" { 1033 } else { 66 },
                    Packet::Picture {
                        avcc: Some(if failure == "format" {
                            vec![1, 3]
                        } else {
                            vec![1, 2]
                        }),
                        data: vec![3],
                    },
                )
                .unwrap();
        }
        for i in 2u64..80 {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        owner.end();
        drop(owner);
        wait_until(deadline, || {
            progress.read().finished() && !progress.report_pending()
        });
        let conns = mock.finish();
        assert_eq!(progress.recoveries(), 0);
        assert!(
            matches!(progress.read(), StreamStatus::Failed(msg) if msg.contains("out of sync")),
            "{:?}",
            progress.read()
        );
        assert_eq!(conns.len(), 1);
        assert!(conns[0].finished);
        let heard: Vec<u8> = conns[0].audio.iter().map(|(_, b)| b[0]).collect();
        assert_eq!(heard, (0u8..80).collect::<Vec<_>>());
    }
}

#[test]
fn end_before_opening_or_during_authorisation_keeps_every_unoffered_unit() {
    for (count, gate) in [(1, false), (31, false), (104, false), (106, true)] {
        let (arrived, waiting) = mpsc::sync_channel(1);
        let (release, gate_rx) = mpsc::sync_channel(1);
        let mock = MockRtmp::start(gate.then_some(PublishGate {
            conn_index: 1,
            arrived,
            release: gate_rx,
        }));
        let dir = TestDir::new("short-take");
        let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
        let mut owner = owner.unwrap();
        for i in 0..count {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        if gate {
            waiting.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        owner.end();
        drop(owner);
        if gate {
            release.send(()).unwrap();
        }
        wait_until(Instant::now() + Duration::from_secs(6), || {
            progress.read().finished() && !progress.report_pending()
        });
        let conns = mock.finish();
        assert_eq!(progress.read(), StreamStatus::Sent, "{count} packets");
        assert_eq!(conns.len(), 2);
        assert!(conns.iter().all(|peer| peer.finished));
        assert_eq!(
            conns
                .iter()
                .flat_map(|peer| peer.audio.iter().map(|(_, b)| b[0]))
                .collect::<Vec<_>>(),
            (0..count as u8).collect::<Vec<_>>()
        );
    }
}

#[test]
fn final_music_survives_a_failed_first_rescue_connection() {
    for count in [27u64, 120] {
        let mock = MockRtmp::with_disconnect(None, Some(1));
        let dir = TestDir::new("end-first-retry");
        let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
        let mut owner = owner.unwrap();
        for i in 0..count {
            owner
                .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
                .unwrap();
        }
        owner.end();
        drop(owner);
        wait_until(Instant::now() + Duration::from_secs(7), || {
            progress.read().finished() && !progress.report_pending()
        });
        let conns = mock.finish();
        assert_eq!(progress.read(), StreamStatus::Sent, "{count} packets");
        assert_eq!(conns.len(), 3);
        assert!(conns[0].finished && conns[2].finished);
        assert_eq!(
            conns[2].audio.iter().map(|(_, b)| b[0]).collect::<Vec<_>>(),
            (0..count as u8).collect::<Vec<_>>()
        );
    }
}

#[test]
fn one_picture_cannot_confirm_a_playable_stream() {
    let mock = MockRtmp::start(None);
    let progress = Progress::default();
    let mut socket =
        Broadcast::open(mock.server(true), Some(AacRate::Hz48000), progress.clone()).unwrap();
    socket
        .push(
            0,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![3],
            },
        )
        .unwrap();
    socket.push(0, Packet::Sound(vec![1])).unwrap();
    assert!(socket.unstarted_music());
    assert_eq!(progress.read(), StreamStatus::Starting);
    assert!(socket.finish().is_err());
}

#[test]
fn a_deadline_preserves_the_unit_that_triggered_a_final_drain() {
    let mock = MockRtmp::start(None);
    let progress = Progress::default();
    let mut socket =
        Broadcast::open(mock.server(true), Some(AacRate::Hz48000), progress.clone()).unwrap();
    socket
        .push(
            0,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![3],
            },
        )
        .unwrap();
    socket
        .push(
            33,
            Packet::Picture {
                avcc: None,
                data: vec![4],
            },
        )
        .unwrap();
    for i in 0..42u64 {
        socket
            .push(i * 1024 / 48, Packet::Sound(vec![i as u8]))
            .unwrap();
    }
    progress.end_take();
    assert!(
        socket
            .push_closing(42 * 1024 / 48, Packet::Sound(vec![42]), Instant::now())
            .is_err()
    );
    assert_eq!(socket.take_sound().len(), 41);
}

#[test]
fn empty_or_short_audio_tail_when_a_restore_finishes_opening() {
    finish_restore(false);
}

#[test]
fn end_during_opening_drains_even_before_the_producer_sets_ended() {
    finish_restore(true);
}

fn finish_restore(end_during_opening: bool) {
    for count in [4, 0] {
        let deadline = Instant::now() + Duration::from_secs(8);
        let (arrived_tx, arrived_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let mock = MockRtmp::start(Some(PublishGate {
            conn_index: 2,
            arrived: arrived_tx,
            release: release_rx,
        }));
        let dir = TestDir::new("restore-eof");
        let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
        let mut owner = owner.unwrap();
        let mut next_i = 0u64;
        while next_i < 105 {
            owner
                .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
                .unwrap();
            next_i += 1;
        }
        wait_until(deadline, || {
            progress.read() == StreamStatus::AudioOnly
                && owner.queue.sent.load(Relaxed) >= 104 * 1024 / 48
        });
        let last_ms = activate_restore(&mut owner, &progress, &mut next_i, deadline);
        owner
            .offer(
                last_ms + 40,
                Packet::Picture {
                    avcc: Some(vec![1, 2]),
                    data: vec![3],
                },
            )
            .unwrap();
        arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        for _ in 0..count {
            owner
                .offer(next_i * 1024 / 48, Packet::Sound(vec![next_i as u8]))
                .unwrap();
            next_i += 1;
        }
        if end_during_opening {
            // Clear the earlier restore request. The next one proves the
            // worker is waiting for the opening pair on the new socket.
            let _ = owner.take_keyframe_request();
            release_tx.send(()).unwrap();
            wait_until(deadline, || owner.take_keyframe_request());
            // Pause Owner::end immediately after posting its ordered EOF.
            // The consumer must be able to finish with the sender still
            // alive and before the final release store.
            owner.queue.ended_at.set(Instant::now()).unwrap();
            owner.queue.sealed.set(()).unwrap();
            owner.tx.try_send(Message::End).unwrap();
            wait_until(deadline, || progress.read().finished());
            assert!(!owner.queue.ended.load(Acquire));
            owner.queue.ended.store(true, Release);
            drop(owner);
        } else {
            owner.end();
            drop(owner);
            release_tx.send(()).unwrap();
        }
        wait_until(deadline, || {
            progress.read().finished() && !progress.report_pending()
        });
        let conns = mock.finish();
        assert_eq!(progress.read(), StreamStatus::Sent);
        assert_eq!(conns.len(), if count == 0 { 3 } else { 4 });
        assert!(conns.iter().all(|c| c.finished));
        assert_eq!(
            conns
                .iter()
                .flat_map(|c| c.audio.iter().map(|(_, b)| b[0]))
                .collect::<Vec<_>>(),
            (0..next_i as u8).collect::<Vec<_>>()
        );
    }
}

#[test]
fn failed_final_close_requires_evidence_even_if_the_replacement_is_empty() {
    for count in [None, Some(0), Some(1)] {
        let mock = MockRtmp::with_fault(None, None, Some(WireFault::DropAfterOne(count)));
        let queue = Queue {
            rescue_audio: true,
            ..Default::default()
        };
        let progress = Progress::default();
        let (_tx, rx) = mpsc::sync_channel(1);
        let dest = mock.server(true);
        let audio = Some(AacRate::Hz48000);
        let mut stream =
            Broadcast::open_tracks(dest.clone(), audio, true, progress.clone()).unwrap();
        stream.push(0, Packet::Sound(vec![55])).unwrap();
        wait_until(Instant::now() + Duration::from_secs(3), || {
            !mock.conns.lock().unwrap()[0].audio.is_empty()
        });
        let mut link = Link {
            dest,
            audio,
            queue: &queue,
            progress: &progress,
            rx: &rx,
            audio_only: true,
            attempts: 0,
            healthy: None,
        };
        let result = link.finish_music(stream, 0, &mut StopBudget::default());
        let conns = mock.finish();
        assert_eq!(conns.len(), 2, "{count:?} {result:?}");
        assert!(conns[1].finished);
        assert_eq!(conns[1].audio.len(), usize::from(count == Some(0)));
        if count == Some(0) {
            assert_eq!(conns[1].audio[0].1, [55]);
        }
        assert_eq!(result.is_ok(), count.is_some(), "{count:?} {result:?}");
        assert_eq!(progress.read() == StreamStatus::Sent, count.is_some());
        assert_eq!(progress.delivery().unverified, u32::from(count.is_none()));
    }
}

#[test]
fn encoder_eof_during_a_retry_keeps_the_unoffered_music() {
    let (arrived, rx) = mpsc::sync_channel(1);
    let (release, gate) = mpsc::sync_channel(1);
    let mock = MockRtmp::with_disconnect(
        Some(PublishGate {
            conn_index: 1,
            arrived,
            release: gate,
        }),
        Some(1),
    );
    let dir = TestDir::new("eof-mid-retry");
    let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
    let mut owner = owner.unwrap();
    for i in 0..110u64 {
        owner
            .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
            .unwrap();
    }
    rx.recv_timeout(Duration::from_secs(4)).unwrap();
    for i in 110..125u64 {
        owner
            .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
            .unwrap();
    }
    owner.end();
    drop(owner);
    release.send(()).unwrap();
    wait_until(Instant::now() + Duration::from_secs(5), || {
        progress.read().finished() && !progress.report_pending()
    });
    let conns = mock.finish();
    assert_eq!(progress.read(), StreamStatus::Sent);
    assert_eq!(conns.len(), 3);
    assert!(conns[2].finished);
    assert_eq!(
        conns[2]
            .audio
            .iter()
            .map(|(_, data)| data[0])
            .collect::<Vec<_>>(),
        (0..125u8).collect::<Vec<_>>()
    );
}

#[test]
fn final_drain_owns_replacement_music_after_the_opening_allowance_expires() {
    let mock = MockRtmp::start(None);
    let progress = Progress::default();
    let mut stream =
        Broadcast::open(mock.server(true), Some(AacRate::Hz48000), progress.clone()).unwrap();
    let sound = |i: u64| Packet::Sound(vec![i as u8]);
    let picture = |i: u64| Packet::Picture {
        avcc: (i == 0).then_some(vec![1, 2]),
        data: vec![3],
    };
    for i in 0..96u64 {
        stream.push(i * 1024 / 48, sound(i)).unwrap();
    }
    for i in 0..96u64 {
        stream.push(i * 1024 / 48, picture(i)).unwrap();
        stream.push((i + 96) * 1024 / 48, sound(i + 96)).unwrap();
    }
    stream.push(96 * 1024 / 48, picture(96)).unwrap();
    progress.end_take();
    stream
        .push_closing(
            192 * 1024 / 48,
            sound(192),
            Instant::now() + Duration::from_secs(3),
        )
        .unwrap();
    assert!(stream.finish().is_err());
    let conns = mock.finish();
    assert_eq!(conns.len(), 1);
    assert!(conns[0].finished);
    assert_eq!(
        conns[0]
            .audio
            .iter()
            .map(|(_, data)| data[0])
            .collect::<Vec<_>>(),
        (0..193u8).collect::<Vec<_>>()
    );
}

#[test]
fn authorisation_cannot_restart_a_short_closing_deadline() {
    let (arrived, rx) = mpsc::sync_channel(1);
    let (release, gate) = mpsc::sync_channel(1);
    let mock = MockRtmp::start(Some(PublishGate {
        conn_index: 0,
        arrived,
        release: gate,
    }));
    let now = Instant::now();
    let result = Broadcast::open_tracks_until(
        mock.server(true),
        Some(AacRate::Hz48000),
        true,
        Progress::default(),
        Some(now + Duration::from_millis(350)),
    );
    let elapsed = now.elapsed();
    rx.recv_timeout(Duration::from_secs(1)).unwrap();
    release.send(()).unwrap();
    assert!(
        result.is_err() && elapsed < Duration::from_secs(1),
        "{elapsed:?}"
    );
    assert!(mock.finish()[0].audio.is_empty());
}

#[test]
fn negotiated_sapflow_stop_requires_the_exact_packet_count() {
    for count in [None, Some(1), Some(2), Some(3)] {
        let mock = MockRtmp::with_fault(None, None, Some(WireFault::Terminal(count)));
        let progress = Progress::default();
        let mut stream = Broadcast::open_tracks(
            mock.server(true),
            Some(AacRate::Hz48000),
            true,
            progress.clone(),
        )
        .unwrap();
        stream.push(0, Packet::Sound(vec![43])).unwrap();
        stream.push(21, Packet::Sound(vec![44])).unwrap();
        progress.end_take();
        let result = stream.finish();
        assert_eq!(result.is_ok(), count == Some(2), "{count:?} {result:?}");
        assert_eq!(progress.read() == StreamStatus::Sent, count == Some(2));
        let conns = mock.finish();
        assert_eq!(conns.len(), 1);
        assert!(conns[0].finished);
        assert_eq!(conns[0].audio.len(), 2);
    }
}

#[test]
fn disappearing_encoder_never_opens_a_replacement_after_a_failed_retry() {
    let (arrived, rx) = mpsc::sync_channel(1);
    let (release, gate) = mpsc::sync_channel(1);
    let mock = MockRtmp::with_disconnect(
        Some(PublishGate {
            conn_index: 1,
            arrived,
            release: gate,
        }),
        Some(1),
    );
    let dir = TestDir::new("abandoned-retry");
    let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
    let mut owner = owner.unwrap();
    for i in 0..110u64 {
        owner
            .offer(i * 1024 / 48, Packet::Sound(vec![i as u8]))
            .unwrap();
    }
    rx.recv_timeout(Duration::from_secs(4)).unwrap();
    drop(owner);
    release.send(()).unwrap();
    wait_until(Instant::now() + Duration::from_secs(5), || {
        progress.read().finished() && !progress.report_pending()
    });
    assert!(matches!(progress.read(), StreamStatus::Failed(_)));
    assert_eq!(mock.finish().len(), 2);
}

#[test]
fn legacy_sf1_does_not_promise_a_reply_to_a_normal_stop() {
    let mock = MockRtmp::with_fault(None, None, Some(WireFault::Legacy));
    let progress = Progress::default();
    let mut stream = Broadcast::open_tracks(
        mock.server(true),
        Some(AacRate::Hz48000),
        true,
        progress.clone(),
    )
    .unwrap();
    stream.push(0, Packet::Sound(vec![1])).unwrap();
    progress.end_take();
    stream.finish().unwrap();
    assert_eq!(progress.read(), StreamStatus::Sent);
    assert!(mock.finish()[0].finished);
}

#[test]
fn closing_without_fallback_drains_a_full_opening_and_its_trigger() {
    let mock = MockRtmp::start(None);
    let progress = Progress::default();
    let mut stream =
        Broadcast::open(mock.server(false), Some(AacRate::Hz48000), progress.clone()).unwrap();
    for i in 0..112u64 {
        stream
            .push(i * 1024 / 48, Packet::Sound(vec![i as u8]))
            .unwrap();
    }
    for i in 0..2u64 {
        stream
            .push(
                i * 33,
                Packet::Picture {
                    avcc: (i == 0).then_some(vec![1, 2]),
                    data: vec![3],
                },
            )
            .unwrap();
    }
    for i in 112..114u64 {
        stream
            .push(i * 1024 / 48, Packet::Sound(vec![i as u8]))
            .unwrap();
    }
    progress.end_take();
    stream
        .push_closing(
            114 * 1024 / 48,
            Packet::Sound(vec![114]),
            Instant::now() + Duration::from_secs(3),
        )
        .unwrap();
    assert!(stream.finish().is_err());
    let conns = mock.finish();
    assert!(conns[0].finished);
    assert_eq!(
        conns[0].audio.iter().map(|(_, d)| d[0]).collect::<Vec<_>>(),
        (0..115u8).collect::<Vec<_>>()
    );
}

#[test]
fn a_late_picture_without_any_audio_cannot_confirm_an_empty_take() {
    let (arrived, rx) = mpsc::sync_channel(1);
    let (release, gate) = mpsc::sync_channel(1);
    let mock = MockRtmp::start(Some(PublishGate {
        conn_index: 1,
        arrived,
        release: gate,
    }));
    let dir = TestDir::new("no-sound");
    let (progress, _, owner) = publisher(mock.server(true), &dir.0, Some(AacRate::Hz48000));
    let mut owner = owner.unwrap();
    owner
        .offer(
            751,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![3],
            },
        )
        .unwrap();
    rx.recv_timeout(Duration::from_secs(3)).unwrap();
    owner.end();
    drop(owner);
    release.send(()).unwrap();
    wait_until(Instant::now() + Duration::from_secs(4), || {
        progress.read().finished() && !progress.report_pending()
    });
    assert!(matches!(progress.read(), StreamStatus::Failed(_)));
    let conns = mock.finish();
    assert_eq!(conns.len(), 2);
    assert!(
        conns
            .iter()
            .all(|c| c.finished && c.audio.is_empty() && c.video.is_empty())
    );
}

#[test]
fn handshake_time_counts_against_the_non_renewable_tail_budget() {
    let queue = Queue::default();
    let now = Instant::now();
    let mut budget = StopBudget::default();
    budget.limit(true, now);
    queue.ended_at.set(now - Duration::from_secs(5)).unwrap();
    budget.observe(&queue);
    assert_eq!(budget.limit(true, now), Some(now + Duration::from_secs(10)));
}

#[test]
fn throttled_400kbps_ladder_audio_only_handover_restore_and_master_reconciliation() {
    let mock = MockRtmp::start(None);
    let dir = TestDir::new("4g-ladder-reconcile");
    std::fs::write(dir.0.join("Video-001.mp4"), b"ftypmp42").unwrap();
    std::fs::write(dir.0.join("Audio-001.wav"), b"RIFF0000").unwrap();
    std::fs::write(dir.0.join("Cues.jsonl"), b"{}\n").unwrap();

    let mut cfg = crate::RecordConfig::for_profile(crate::VideoProfile::UHD4K60);
    cfg.codec = crate::ArchiveCodec::Hevc;
    cfg.set_preset(crate::StreamPreset::Pub4G, crate::VideoProfile::UHD4K60);
    cfg.stream_audio_bitrate_bps = crate::AacBitrate::Kbps192.bps();

    let meta = StreamMeta {
        capture: crate::VideoProfile::UHD4K60,
        archive_codec: cfg.codec,
        stream_profile: cfg.stream_profile,
        stream_preset: cfg.preset(),
        requested_codec: crate::StreamCodec::H264,
        audio_bitrate: crate::AacBitrate::Kbps192,
        audio_channels: 2,
    };
    let mut server = mock.server(true);
    if let Destination::Local(ref mut srv) = server {
        srv.audio_bitrate = crate::AacBitrate::Kbps192;
    }
    let (progress, rate, owner) =
        publisher_with_meta(server, &dir.0, Some(AacRate::Hz48000), Some(meta));
    let mut owner = owner.unwrap();
    assert_eq!(rate.load(Relaxed), 2_000_000);

    let deadline = Instant::now() + Duration::from_secs(10);
    // Open A/V connection first.
    owner
        .offer(
            0,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![3],
            },
        )
        .unwrap();
    owner.offer(0, Packet::Sound(vec![0])).unwrap();
    owner
        .offer(
            33,
            Packet::Picture {
                avcc: None,
                data: vec![4],
            },
        )
        .unwrap();
    wait_until(deadline, || progress.read() == StreamStatus::Sending);

    // Simulate congested uplink driving newest - sent lag through all Pub/4G ladder steps down to 400 kb/s
    // while keeping monotonic AAC frames so the connection stays healthy until handover.
    let mut ms = 66u64;
    let mut next_i = 1u64;
    let floor = loop {
        while next_i * 1024 / 48 <= ms {
            let a_ms = next_i * 1024 / 48;
            owner
                .offer(a_ms, Packet::Sound(vec![next_i as u8]))
                .unwrap();
            next_i += 1;
        }
        owner.queue.sent.store(ms.saturating_sub(260), Relaxed);
        let next = owner
            .offer(
                ms,
                Packet::Picture {
                    avcc: None,
                    data: vec![5],
                },
            )
            .unwrap();
        if next == 400_000 {
            break next;
        }
        ms += 350;
        assert!(ms < 8000, "ladder failed to reach 400 kb/s floor");
    };
    assert_eq!(floor, 400_000);

    // Trigger audio-only handover via oversized picture (simulating capture stall/loss on weak 4G).
    owner
        .offer(
            ms + 10,
            Packet::Picture {
                avcc: None,
                data: vec![0; MAX_PACKET_BYTES + 1],
            },
        )
        .unwrap();
    wait_until(deadline, || {
        let a_ms = next_i * 1024 / 48;
        owner
            .offer(a_ms, Packet::Sound(vec![next_i as u8]))
            .unwrap();
        next_i += 1;
        progress.read() == StreamStatus::AudioOnly
    });

    // Restore video when link recovers.
    let restore_ms = activate_restore(&mut owner, &progress, &mut next_i, deadline);
    let _ = owner.take_keyframe_request();
    let cand_ms = restore_ms + 33;
    owner
        .offer(
            cand_ms,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![6],
            },
        )
        .unwrap();
    // Wait for reconnect + link.opening() to open the picture gate on the new connection.
    wait_until(deadline, || {
        let a_ms = next_i * 1024 / 48;
        if a_ms <= cand_ms + 600 {
            let _ = owner.offer(a_ms, Packet::Sound(vec![next_i as u8]));
            next_i += 1;
        }
        owner.take_keyframe_request()
    });
    let open_ms = (next_i * 1024 / 48).max(cand_ms + 33);
    owner
        .offer(
            open_ms,
            Packet::Picture {
                avcc: Some(vec![1, 2]),
                data: vec![7],
            },
        )
        .unwrap();
    while next_i * 1024 / 48 <= open_ms + 33 {
        let a_ms = next_i * 1024 / 48;
        owner
            .offer(a_ms, Packet::Sound(vec![next_i as u8]))
            .unwrap();
        next_i += 1;
    }
    owner
        .offer(
            open_ms + 33,
            Packet::Picture {
                avcc: None,
                data: vec![8],
            },
        )
        .unwrap();
    wait_until(deadline, || progress.read() == StreamStatus::Sending);

    #[cfg(target_os = "macos")]
    unsafe {
        crate::relay::studio_encoded_audio(&owner, &[0xb7; 32], 12, 0, 12 * 1024, 0, 0);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let seal = EncodedAudio::checked([0xb7; 32], 12, 0, 12 * 1024, 0, 0).unwrap();
        let _ = owner.queue.encoded.set(seal);
    }

    owner.end();
    drop(owner);
    wait_until(deadline, || {
        progress.read().finished() && !progress.report_pending()
    });
    assert_eq!(progress.read(), StreamStatus::Sent);
    let conns = mock.finish();
    assert!(conns.len() >= 3);

    let receipt = std::fs::read_to_string(dir.0.join("Stream-check.json")).unwrap();
    assert!(!receipt.contains(dir.0.to_str().unwrap()));
    let json: serde_json::Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["audio_bitrate_bps"], 192_000);
    assert_eq!(json["expired_units"], 0);
    assert_eq!(json["stream_video"]["preset"], "Pub / 4G");
    assert_eq!(json["stream_video"]["lowest_bitrate_bps"], 400_000);
    assert_eq!(json["stream_video"]["lowest_width"], 640);
    assert_eq!(json["stream_video"]["lowest_height"], 360);
    assert_eq!(json["stream_video"]["lowest_fps"], 15);
    assert_eq!(json["local_master"]["capture_width"], 3840);
    assert_eq!(json["local_master"]["capture_height"], 2160);
    assert_eq!(json["local_master"]["archive_codec"], "HEVC (8-bit)");
    assert_eq!(
        json["local_master"]["video_parts"],
        serde_json::json!(["Video-001.mp4"])
    );
    assert_eq!(
        json["local_master"]["audio_parts"],
        serde_json::json!(["Audio-001.wav"])
    );
    assert_eq!(json["local_master"]["cues_file"], "Cues.jsonl");
    assert_eq!(json["local_master"]["swap_ready"], true);
    assert!(
        json["local_master"]["outage_spans"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["kind"] == "audio_only" && s["master_pcm_start_frame"].is_u64())
    );
}
