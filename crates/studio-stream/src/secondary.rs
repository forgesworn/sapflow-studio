//! An independent audio-only SRT publication. The capture owner only copies
//! an AAC access unit into a bounded queue. No socket work or waiting for
//! the receiver, and no effect on the primary publisher's state or clock.
use crate::{AacRate, Packet, Progress, Result, Status};
use sapflow_client::{
    AacConfig, CodecConfig, EncodedSample, SampleTiming, SharedSample,
    mpegts::MpegTsConfig,
    srt::{PublisherConfig, PublisherEvent, SrtPublisher},
};
use sapflow_core::StreamPath;
use sapflow_srt::{
    CallerConfig, CallerEvent, SendConfig,
    crypto::{CryptoConfig, KeySize},
};
use std::{
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering::Relaxed},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

const ADDRESS: &str = "Enter the SRT receiver's IP address and port.";
const MEDIA: &str = "Secondary audio was interrupted. Check the mixer.";
const CONNECTION: &str = "Secondary SRT connection failed. Check the receiver and passphrase.";
const SLOW: &str = "Secondary audio fell behind. Check the SRT connection.";
const WORKER: &str = "Secondary audio worker could not run.";
const MAX_AAC: usize = 8191 - 7; // ADTS length includes the seven-byte header.
const QUEUE: usize = 96; // About two seconds at 48 kHz, at most 786 KiB.
const MAX_AGE: Duration = Duration::from_secs(2);
const DRAIN: Duration = Duration::from_secs(3);
const ACTIVE: u8 = 0;
const ENDING: u8 = 1;
const OVERFLOW: u8 = 2;
const INVALID: u8 = 3;
const CLOSED: u8 = 4;

/// The stream ID is public. Only a validated stage path goes in it.
/// CryptoConfig shares a zeroising allocation across clones.
#[derive(Clone)]
pub struct Secondary {
    peer: SocketAddr,
    stream_id: String,
    crypto: Option<CryptoConfig>,
}

impl Secondary {
    pub fn new(address: &str, path: &str, passphrase: &str) -> Result<Self> {
        let peer = address.parse::<SocketAddr>().map_err(|_| ADDRESS)?;
        let ip = peer.ip().to_canonical();
        if peer.port() == 0 || ip.is_unspecified() || ip.is_multicast() || ip == Ipv4Addr::BROADCAST
        {
            return Err(ADDRESS);
        }
        let path = StreamPath::parse(path)
            .ok_or("Use a separate live/event-… path without a stream key.")?;
        let stream_id = format!("publish:{}", path.as_path());
        let crypto = if passphrase.is_empty() && ip.is_loopback() {
            None
        } else {
            if !(10..=79).contains(&passphrase.len()) || passphrase.as_bytes().contains(&0) {
                return Err("Use an SRT passphrase of 10 to 79 bytes. Only loopback may omit it.");
            }
            if stream_id.contains(passphrase) {
                return Err("Keep the SRT passphrase out of the public path.");
            }
            Some(
                CryptoConfig::new(passphrase.as_bytes().to_vec(), KeySize::Aes128)
                    .map_err(|_| "Check the SRT passphrase.")?,
            )
        };
        Ok(Self {
            peer,
            stream_id,
            crypto,
        })
    }

    /// Starts the worker. No peer is contacted until audio arrives.
    pub fn start(self, rate: AacRate, progress: Progress) -> Result<SecondarySender> {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let (done, finished) = mpsc::sync_channel(1);
        let state = Arc::new(AtomicU8::new(ACTIVE));
        let worker = state.clone();
        let indicator = progress.clone();
        progress.set_secondary(Status::Starting);
        thread::Builder::new()
            .name("Studio secondary audio".into())
            .spawn(move || {
                let run = || self.publish(rate, &indicator, rx, &worker);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
                    .unwrap_or(Err(WORKER));
                worker.store(CLOSED, Relaxed);
                indicator.set_secondary(match result {
                    Err(reason) if indicator.secondary() != Some(Status::Stopping) => {
                        Status::Failed(reason)
                    }
                    _ => Status::Stopped,
                });
                let _ = done.try_send(());
            })
            .map_err(|_| {
                progress.set_secondary(Status::Failed(WORKER));
                WORKER
            })?;
        Ok(SecondarySender {
            tx,
            state,
            finished,
        })
    }

    fn publish(
        self,
        rate: AacRate,
        progress: &Progress,
        rx: Receiver<Frame>,
        state: &AtomicU8,
    ) -> Result<()> {
        let first = loop {
            if progress.secondary() == Some(Status::Stopping) {
                return Ok(());
            }
            if state.load(Relaxed) != ACTIVE {
                return ending(state);
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(frame) => break frame,
                Err(mpsc::RecvTimeoutError::Disconnected) => return ending(state),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        };
        let audio = AacConfig::new(&rate.config()).map_err(|_| MEDIA)?;
        let config = PublisherConfig {
            mux: MpegTsConfig {
                audio: Some(audio),
                max_sample_bytes: MAX_AAC,
                ..Default::default()
            },
            caller: CallerConfig {
                stream_id: self.stream_id,
                crypto: self.crypto,
                connect_timeout: MAX_AGE,
                latency: Duration::from_millis(300),
                send: SendConfig {
                    max_packets: 256,
                    max_bytes: 384 * 1024,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let bind = if self.peer.is_ipv4() {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        } else {
            IpAddr::V6(Ipv6Addr::UNSPECIFIED)
        };
        let socket = UdpSocket::bind((bind, 0)).map_err(|_| CONNECTION)?;
        socket.connect(self.peer).map_err(|_| CONNECTION)?;
        socket.set_nonblocking(true).map_err(|_| CONNECTION)?;
        let mut publisher =
            SrtPublisher::new(config, self.peer, Instant::now()).map_err(|_| CONNECTION)?;
        let result = pump(&socket, &mut publisher, first, audio, &rx, state, progress);
        publisher.stop(Instant::now());
        if let Some((_, bytes)) = publisher.poll_transmit(Instant::now()) {
            let _ = socket.send(&bytes);
        }
        result
    }
}

pub struct SecondarySender {
    tx: SyncSender<Frame>,
    state: Arc<AtomicU8>,
    finished: Receiver<()>,
}

impl SecondarySender {
    /// Called before primary queue admission. Any loss ends only this feed
    /// and is reported by its worker instead of silently shortening the take.
    pub fn offer(&self, ms: u64, packet: &Packet) {
        let Packet::Sound(bytes) = packet else { return };
        if self.state.load(Relaxed) != ACTIVE {
            return;
        }
        let failure = if bytes.is_empty() || bytes.len() > MAX_AAC {
            INVALID
        } else if self
            .tx
            .try_send(Frame {
                offered: Instant::now(),
                ms,
                bytes: Arc::from(bytes.as_slice()),
            })
            .is_err()
        {
            OVERFLOW
        } else {
            return;
        };
        let _ = self
            .state
            .compare_exchange(ACTIVE, failure, Relaxed, Relaxed);
    }

    /// Nonblocking, including when no handshake completed.
    pub fn end(&self) {
        let _ = self
            .state
            .compare_exchange(ACTIVE, ENDING, Relaxed, Relaxed);
    }

    /// Optional bounded drain for shutdown workers. Drop never waits.
    pub fn stop(self) {
        self.end();
        let _ = self
            .finished
            .recv_timeout(DRAIN + Duration::from_millis(250));
    }
}

impl Drop for SecondarySender {
    fn drop(&mut self) {
        self.end();
    }
}

fn ending(state: &AtomicU8) -> Result<()> {
    match state.load(Relaxed) {
        OVERFLOW => Err(SLOW),
        INVALID => Err(MEDIA),
        _ => Ok(()),
    }
}

struct Frame {
    offered: Instant,
    ms: u64,
    bytes: Arc<[u8]>,
}

impl Frame {
    fn sample(self, origin: u64, rate: u32, config: &Arc<CodecConfig>) -> Result<SharedSample> {
        if self.offered.elapsed() > MAX_AGE {
            return Err(SLOW);
        }
        // Studio rounds the AAC clock to milliseconds for RTMP. Recover
        // the nearest 1024-sample boundary relative to the first packet.
        let elapsed = self.ms.checked_sub(origin).ok_or(MEDIA)?;
        let frames = (u128::from(elapsed) * u128::from(rate) + 512_000) / 1_024_000;
        let pts = i64::try_from(frames * 1024).map_err(|_| MEDIA)?;
        let timing = SampleTiming::new(pts, pts, 1024, rate).map_err(|_| MEDIA)?;
        EncodedSample::new(config.clone(), timing, false, self.bytes)
            .map(Arc::new)
            .map_err(|_| MEDIA)
    }
}

fn pump(
    socket: &UdpSocket,
    publisher: &mut SrtPublisher,
    first: Frame,
    audio: AacConfig,
    rx: &Receiver<Frame>,
    state: &AtomicU8,
    progress: &Progress,
) -> Result<()> {
    let mut packet = [0; 2048];
    let codec = Arc::new(CodecConfig::Aac(audio));
    let origin = first.ms;
    let mut last_offer = first.offered;
    let mut pending = Some(first);
    let mut stopping = None;
    let mut drained = None;
    let mut latency = Duration::ZERO;
    let peer = socket.peer_addr().map_err(|_| CONNECTION)?;
    loop {
        // The operator can stop this feed even after the primary fails.
        // Only a normal end of take drains the remaining audio.
        if progress.secondary() == Some(Status::Stopping) {
            return Ok(());
        }
        let now = Instant::now();
        if state.load(Relaxed) != ACTIVE {
            ending(state)?;
            if !publisher.is_connected() && !publisher.is_closed() {
                return Ok(());
            }
            if now.duration_since(*stopping.get_or_insert(now)) >= DRAIN {
                return Err(SLOW);
            }
        }
        publisher.handle_timeout(now);
        // Neither a busy peer nor a large audio packet can starve cancellation.
        for _ in 0..16 {
            match socket.recv(&mut packet) {
                Ok(n) => publisher.handle_datagram(Instant::now(), peer, &packet[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    break;
                }
                Err(_) => return Err(CONNECTION),
            }
        }
        while let Some(event) = publisher.poll_event() {
            match event {
                PublisherEvent::Transport(CallerEvent::Connected { latency: delay, .. }) => {
                    latency = delay
                }
                PublisherEvent::Transport(CallerEvent::Closed { .. }) => return Err(CONNECTION),
                PublisherEvent::Failed(_) => return Err(SLOW),
                PublisherEvent::PeerMediaProgress => progress.set_secondary(Status::AudioOnly),
                PublisherEvent::Sending => {}
            }
        }
        if publisher.is_ready() {
            if let Some(frame) = pending.take().or_else(|| rx.try_recv().ok()) {
                last_offer = frame.offered;
                let sample = frame.sample(origin, audio.sample_rate(), &codec)?;
                publisher.push(Instant::now(), sample).map_err(|_| MEDIA)?;
            } else if stopping.is_none() && now.duration_since(last_offer) > MAX_AGE {
                return Err(MEDIA);
            } else if stopping.is_some() && publisher.stats().transport.send.buffered_packets == 0 {
                // Acknowledgement precedes timed delivery at the listener.
                if now.duration_since(*drained.get_or_insert(now))
                    >= latency + Duration::from_millis(50)
                {
                    return Ok(());
                }
            }
        }
        for _ in 0..16 {
            if let Some((_, bytes)) = publisher.poll_transmit(Instant::now()) {
                if socket.send(&bytes).map_err(|_| CONNECTION)? != bytes.len() {
                    return Err(CONNECTION);
                }
            } else if !publisher.has_immediate_work() {
                break;
            }
        }
        if publisher.stats().transport.send.expired_packets > 0 {
            return Err(SLOW);
        }
        let wait = publisher
            .poll_timeout()
            .map_or(Duration::from_millis(4), |at| {
                at.saturating_duration_since(Instant::now())
            })
            .clamp(Duration::from_micros(100), Duration::from_millis(4));
        thread::sleep(wait);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sapflow_srt::{Config, Event, Listener};

    // The generated stereo AAC-LC silence used by the rehearsal receiver.
    const SILENCE: &[u8] = &[0x21, 0x10, 4, 0x60, 0x8c, 0x1c];
    const PATH: &str = "live/event-secondary";
    const PASSPHRASE: &str = "generated lab passphrase";

    #[test]
    fn path_is_public_and_only_loopback_may_omit_transport_encryption() {
        let local = "127.0.0.1:9000";
        assert!(Secondary::new(local, PATH, "").unwrap().crypto.is_none());
        assert!(Secondary::new("[::1]:9000", PATH, "").is_ok());
        for wrong in [
            "host:9000",
            "127.0.0.1:0",
            "0.0.0.0:9000",
            "[ff02::1]:9000",
            "srt://127.0.0.1:9000",
        ] {
            assert!(Secondary::new(wrong, PATH, PASSPHRASE).is_err());
        }
        for wrong in [
            "event-secondary",
            "publish:live/event-a",
            "live/event-a?key=abc",
            "live/event-a:u:p",
        ] {
            assert!(Secondary::new(local, wrong, PASSPHRASE).is_err());
        }
        let remote = "192.0.2.1:9000";
        for wrong in [
            "",
            "too short",
            "passphrase\0",
            "event-secondary",
            &"a".repeat(80),
        ] {
            assert!(Secondary::new(remote, PATH, wrong).is_err());
        }
        let target = Secondary::new(remote, PATH, PASSPHRASE).unwrap();
        assert!(target.crypto.is_some());
        assert_eq!(target.stream_id, "publish:live/event-secondary");
    }

    #[test]
    fn only_sound_is_copied_and_overflow_never_waits_for_the_worker() {
        let (tx, rx) = mpsc::sync_channel(1);
        let sender = SecondarySender {
            tx,
            state: Arc::new(AtomicU8::new(ACTIVE)),
            finished: mpsc::sync_channel(1).1,
        };
        sender.offer(
            0,
            &Packet::Picture {
                avcc: None,
                data: vec![1; 200_000],
            },
        );
        assert!(rx.try_recv().is_err());
        let mut bytes = Packet::Sound(SILENCE.to_vec());
        sender.offer(23, &bytes);
        if let Packet::Sound(data) = &mut bytes {
            data.fill(0);
        }
        sender.offer(46, &bytes);
        sender.end();
        assert_eq!(ending(&sender.state), Err(SLOW));
        let copied = rx.try_recv().unwrap();
        assert_eq!(copied.ms, 23);
        assert_eq!(&*copied.bytes, SILENCE);
        assert!(rx.try_recv().is_err());
        sender.state.store(ACTIVE, Relaxed);
        sender.offer(69, &Packet::Sound(vec![1; MAX_AAC + 1]));
        assert_eq!(ending(&sender.state), Err(MEDIA));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn rounded_milliseconds_restore_the_aac_sample_clock_at_both_rates() {
        for hz in [44100, 48000] {
            let rate = AacRate::from_hz(hz).unwrap();
            let codec = Arc::new(CodecConfig::Aac(AacConfig::new(&rate.config()).unwrap()));
            let origin = 73;
            let sample = |ms| {
                Frame {
                    offered: Instant::now(),
                    ms,
                    bytes: Arc::from(SILENCE),
                }
                .sample(origin, hz, &codec)
            };
            for index in [0, 1, 2, 3, 9, 12345] {
                let ms = origin + (index * 1_024_000 + u64::from(hz) / 2) / u64::from(hz);
                let timing = sample(ms).unwrap().timing();
                assert_eq!(timing.pts(), (index * 1024) as i64);
                assert_eq!(timing.duration(), 1024);
                assert_eq!(timing.timescale(), hz);
            }
            assert!(sample(origin - 1).is_err());
            assert!(sample(u64::MAX).is_err());
        }
    }

    #[test]
    fn no_audio_means_no_srt_handshake_and_stop_leaves_the_primary_alone() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let target = Secondary::new(&socket.local_addr().unwrap().to_string(), PATH, "").unwrap();
        let progress = Progress::default();
        progress.set(Status::Sending);
        let sender = target.start(AacRate::Hz48000, progress.clone()).unwrap();
        sender.offer(
            0,
            &Packet::Picture {
                avcc: None,
                data: vec![1],
            },
        );
        sender.stop();
        socket.set_nonblocking(true).unwrap();
        assert_eq!(
            socket.recv_from(&mut [0; 2048]).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        assert_eq!(progress.read(), Status::Sending);
        assert_eq!(progress.secondary(), Some(Status::Stopped));
    }

    #[test]
    fn stop_sending_interrupts_an_idle_worker_or_a_handshake_after_primary_failure() {
        for started in [false, true] {
            let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let target =
                Secondary::new(&socket.local_addr().unwrap().to_string(), PATH, "").unwrap();
            let progress = Progress::default();
            let sender = target.start(AacRate::Hz44100, progress.clone()).unwrap();
            progress.fail("primary unavailable");
            if started {
                sender.offer(0, &Packet::Sound(SILENCE.to_vec()));
                socket
                    .recv_from(&mut [0; 2048])
                    .expect("independent handshake");
            }
            progress.stop_sending();
            sender
                .finished
                .recv_timeout(Duration::from_millis(500))
                .expect("prompt stop");
            assert_eq!(progress.secondary(), Some(Status::Stopped));
            assert_eq!(progress.read(), Status::Failed("primary unavailable"));
        }
    }

    #[test]
    fn encrypted_loopback_delivers_only_the_supplied_audio_then_drains() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        let target =
            Secondary::new(&socket.local_addr().unwrap().to_string(), PATH, PASSPHRASE).unwrap();
        let mut listener = Listener::new(
            Config {
                crypto: target.crypto.clone(),
                ..Default::default()
            },
            Instant::now(),
        );
        let progress = Progress::default();
        let sender = target.start(AacRate::Hz48000, progress.clone()).unwrap();
        for ms in [0, 21, 43] {
            sender.offer(ms, &Packet::Sound(SILENCE.to_vec()));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut received = Vec::new();
        let mut datagram = [0; 2048];
        let mut connected = false;
        let mut ended = false;
        while sender.state.load(Relaxed) != CLOSED {
            assert!(Instant::now() < deadline, "SRT loopback timeout");
            match socket.recv_from(&mut datagram) {
                Ok((n, peer)) => listener.handle_datagram(Instant::now(), peer, &datagram[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => panic!("listener: {e}"),
            }
            listener.handle_timeout(Instant::now());
            while let Some(event) = listener.poll_event() {
                match event {
                    Event::Connect { id, stream_id, .. } => {
                        assert_eq!(stream_id.as_slice(), b"publish:live/event-secondary");
                        assert!(listener.accept(id, Instant::now()));
                        connected = true;
                    }
                    Event::Data { payload, .. } => {
                        received.extend(payload);
                        if !ended {
                            assert_eq!(progress.secondary(), Some(Status::AudioOnly));
                            // Include one more frame already offered at shutdown.
                            sender.offer(64, &Packet::Sound(SILENCE.to_vec()));
                            sender.end();
                            ended = true;
                        }
                    }
                    Event::Closed { .. } => {}
                }
            }
            while let Some((peer, bytes)) = listener.poll_transmit() {
                socket.send_to(&bytes, peer).unwrap();
            }
        }
        sender.stop();
        assert!(connected && ended);
        assert_eq!(received.len() % 188, 0);
        assert!(received.chunks_exact(188).all(|packet| packet[0] == 0x47));
        let mut frame = vec![0xff, 0xf1, 0x4c, 0x80, 1, 0xbf, 0xfc];
        frame.extend_from_slice(SILENCE);
        assert_eq!(
            received
                .windows(frame.len())
                .filter(|&bytes| bytes == frame)
                .count(),
            4
        );
        // Exercise Sapflow's actual TS reader as well as the UDP transport.
        let mut ingest = sapflow_hls::TsIngest::new(sapflow_hls::MuxerConfig::default());
        let now = std::time::SystemTime::UNIX_EPOCH;
        for chunk in received.chunks(1316) {
            ingest.push(chunk, now).expect("Sapflow accepts MPEG-TS");
        }
        ingest.finish(now).expect("complete AAC tail");
        let muxer = ingest.muxer().expect("audio programme");
        assert!(muxer.has_content() && muxer.video().is_none());
        let audio = muxer.audio().expect("AAC-only stream");
        assert_eq!((audio.sample_rate, audio.channels), (48000, 2));
        assert_eq!(progress.read(), Status::Starting);
        assert_eq!(progress.secondary(), Some(Status::Stopped));
    }
}
