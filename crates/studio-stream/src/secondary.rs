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
        atomic::{
            AtomicU8,
            Ordering::{Acquire, Relaxed, Release},
        },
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
// The oldest frame must survive a full connection attempt plus scheduling
// and catch-up. The channel still holds less than 1.6 MiB of raw AAC.
const CONNECT: Duration = Duration::from_secs(2);
// The secondary is prebuffered. Reserve time for repeated NAKs and
// retransmits on a lossy uplink without slowing the primary or WAV.
// In a 60 ms RTT trial the ninth copy took 1.4 s to arrive after
// losses on both the forward and feedback paths.
const RECOVERY_WINDOW: Duration = Duration::from_secs(2);
const QUEUE: usize = 192;
const MAX_AGE: Duration = Duration::from_secs(4);
const MAX_DRAIN: Duration = Duration::from_secs(14);
const SEND_DEADLINE: Duration = Duration::from_secs(1);
const TRANSMIT_BURST: usize = 16;
const ACTIVE: u8 = 0;
const ENDING: u8 = 1;
const OVERFLOW: u8 = 2;
const INVALID: u8 = 3;
const CLOSED: u8 = 4;
const SOURCE_LOST: u8 = 5;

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
            if state.load(Acquire) != ACTIVE {
                ending(state)?;
                // The capture thread may queue a whole short take and
                // close before this worker has had its first time slice.
                match rx.try_recv() {
                    Ok(frame) => break frame,
                    Err(_) => return Ok(()),
                }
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
                connect_timeout: CONNECT,
                latency: RECOVERY_WINDOW,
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
        let peer = socket.peer_addr().map_err(|_| CONNECTION)?;
        let mut publisher =
            SrtPublisher::new(config, self.peer, Instant::now()).map_err(|_| CONNECTION)?;
        let mut link = DatagramLink {
            socket,
            peer,
            outbox: Outbox::new(SEND_DEADLINE),
        };
        let result = pump(
            &mut link,
            &mut publisher,
            first,
            audio,
            &rx,
            state,
            progress,
        );
        publisher.stop(Instant::now());
        // Caller clears its sender at stop and prioritises one shutdown.
        // Keep any earlier media error if the notification also fails.
        if let Some((_, bytes)) = publisher.poll_transmit(Instant::now()) {
            return result.and(send_shutdown(&mut link.socket, &bytes));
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

    /// The upstream encoder stopped without its normal drain. Preserve any
    /// more specific failure and do not override an intentional shutdown.
    pub fn source_lost(&self) {
        let _ = self
            .state
            .compare_exchange(ACTIVE, SOURCE_LOST, Relaxed, Relaxed);
    }

    /// Nonblocking, including when no handshake completed.
    pub fn end(&self) {
        let _ = self
            .state
            .compare_exchange(ACTIVE, ENDING, Release, Relaxed);
    }

    /// Optional bounded drain for shutdown workers. Drop never waits.
    pub fn stop(self) {
        self.end();
        let _ = self
            .finished
            .recv_timeout(MAX_DRAIN + Duration::from_millis(250));
    }
}

impl Drop for SecondarySender {
    fn drop(&mut self) {
        self.end();
    }
}

// Until the handshake completes, allow for the requested latency.
// The receiver may require a longer one. Bound the total including
// setup, one send deadline, retransmission, timed delivery and guard.
fn drain_budget(latency: Duration) -> Duration {
    let window = latency.clamp(RECOVERY_WINDOW, MAX_DRAIN);
    MAX_DRAIN.min(CONNECT + SEND_DEADLINE + 2 * window + Duration::from_millis(50))
}

fn ending(state: &AtomicU8) -> Result<()> {
    match state.load(Relaxed) {
        OVERFLOW => Err(SLOW),
        INVALID => Err(MEDIA),
        SOURCE_LOST => Err("Backup audio ended early. Check the input and encoder."),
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

trait DatagramSocket {
    fn send_datagram(&mut self, bytes: &[u8]) -> std::io::Result<usize>;
    fn recv_datagram(&mut self, buf: &mut [u8]) -> std::io::Result<usize>;
}

impl DatagramSocket for UdpSocket {
    fn send_datagram(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.send(bytes)
    }

    fn recv_datagram(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.recv(buf)
    }
}

enum SendAttempt {
    Sent,
    WouldBlock,
    Interrupted,
}

fn send_once(socket: &mut impl DatagramSocket, bytes: &[u8]) -> Result<SendAttempt> {
    match socket.send_datagram(bytes) {
        Ok(n) if n == bytes.len() => Ok(SendAttempt::Sent),
        Ok(_) => Err(CONNECTION),
        Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(SendAttempt::WouldBlock),
        Err(e) if e.kind() == ErrorKind::Interrupted => Ok(SendAttempt::Interrupted),
        Err(_) => Err(CONNECTION),
    }
}

// Keep the final datagram across a temporarily full socket too. A
// bounded retry fits inside the worker join allowance. Success confirms
// local submission only, never receipt on the remote audio timeline.
fn send_shutdown(socket: &mut impl DatagramSocket, bytes: &[u8]) -> Result<()> {
    for _ in 0..TRANSMIT_BURST {
        match send_once(socket, bytes)? {
            SendAttempt::Sent => return Ok(()),
            SendAttempt::Interrupted => continue,
            SendAttempt::WouldBlock => thread::sleep(Duration::from_millis(1)),
        }
    }
    Err(SLOW)
}

struct PendingDatagram {
    bytes: Vec<u8>,
    since: Instant,
}

struct Outbox {
    pending: Option<PendingDatagram>,
    deadline: Duration,
}

impl Outbox {
    fn new(deadline: Duration) -> Self {
        Self {
            pending: None,
            deadline,
        }
    }

    fn is_empty(&self) -> bool {
        self.pending.is_none()
    }

    fn flush_pending(
        &mut self,
        socket: &mut impl DatagramSocket,
        mut now: impl FnMut() -> Instant,
    ) -> Result<bool> {
        for _ in 0..TRANSMIT_BURST {
            let Some(queued) = &self.pending else {
                return Ok(true);
            };
            let since = queued.since;
            match send_once(socket, &queued.bytes)? {
                SendAttempt::Sent => {
                    self.pending = None;
                    return Ok(true);
                }
                SendAttempt::WouldBlock => {
                    if now().saturating_duration_since(since) >= self.deadline {
                        return Err(SLOW);
                    }
                    return Ok(false);
                }
                SendAttempt::Interrupted => {
                    if now().saturating_duration_since(since) >= self.deadline {
                        return Err(SLOW);
                    }
                }
            }
        }
        Ok(false)
    }

    fn send_fresh(
        &mut self,
        socket: &mut impl DatagramSocket,
        bytes: &[u8],
        now: Instant,
    ) -> Result<SendAttempt> {
        debug_assert!(self.pending.is_none());
        let outcome = send_once(socket, bytes)?;
        if matches!(outcome, SendAttempt::WouldBlock | SendAttempt::Interrupted) {
            self.pending = Some(PendingDatagram {
                bytes: bytes.to_vec(),
                since: now,
            });
            if self.deadline.is_zero() {
                return Err(SLOW);
            }
        }
        Ok(outcome)
    }

    fn transmit(
        &mut self,
        socket: &mut impl DatagramSocket,
        publisher: &mut SrtPublisher,
        mut now: impl FnMut() -> Instant,
    ) -> Result<()> {
        for _ in 0..TRANSMIT_BURST {
            if let Some(queued) = &self.pending {
                let since = queued.since;
                let outcome = send_once(socket, &queued.bytes)?;
                match outcome {
                    SendAttempt::Sent => self.pending = None,
                    SendAttempt::WouldBlock => {
                        if now().saturating_duration_since(since) >= self.deadline {
                            return Err(SLOW);
                        }
                        break;
                    }
                    SendAttempt::Interrupted => {
                        if now().saturating_duration_since(since) >= self.deadline {
                            return Err(SLOW);
                        }
                    }
                }
                continue;
            }
            let at = now();
            if let Some((_, bytes)) = publisher.poll_transmit(at) {
                if matches!(
                    self.send_fresh(socket, &bytes, at)?,
                    SendAttempt::WouldBlock
                ) {
                    break;
                }
            } else if !publisher.has_immediate_work() {
                break;
            }
        }
        Ok(())
    }
}

struct DatagramLink<S> {
    socket: S,
    peer: SocketAddr,
    outbox: Outbox,
}

fn pump(
    link: &mut DatagramLink<impl DatagramSocket>,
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
    loop {
        // The operator can stop this feed even after the primary fails.
        // Only a normal end of take drains the remaining audio.
        if progress.secondary() == Some(Status::Stopping) {
            return Ok(());
        }
        let now = Instant::now();
        if state.load(Acquire) != ACTIVE {
            ending(state)?;
            // An accepted first frame owns its bounded handshake even
            // after normal close. Cancellation above still wins at once.
            if now.duration_since(*stopping.get_or_insert(now)) >= drain_budget(latency) {
                return Err(SLOW);
            }
        }
        publisher.handle_timeout(now);
        // Neither a busy peer nor a large audio packet can starve cancellation.
        for _ in 0..16 {
            match link.socket.recv_datagram(&mut packet) {
                Ok(n) => publisher.handle_datagram(Instant::now(), link.peer, &packet[..n]),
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
        let can_send = link.outbox.flush_pending(&mut link.socket, Instant::now)?;
        let mut submitted = false;
        if publisher.is_ready() && can_send {
            if let Some(frame) = pending.take().or_else(|| rx.try_recv().ok()) {
                last_offer = frame.offered;
                let sample = frame.sample(origin, audio.sample_rate(), &codec)?;
                publisher.push(Instant::now(), sample).map_err(|_| MEDIA)?;
                submitted = true;
            } else if stopping.is_none() && now.saturating_duration_since(last_offer) > MAX_AGE {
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
        if can_send {
            link.outbox
                .transmit(&mut link.socket, publisher, Instant::now)?;
        }
        if publisher.stats().transport.send.expired_packets > 0 {
            return Err(SLOW);
        }
        // Do not charge every queued AAC unit a poll sleep after the
        // handshake. Check cancellation, timers and receiver traffic
        // between submissions. Resume normal pacing at a quarter of
        // the transport packet limit, well before its buffer fills.
        if submitted
            && link.outbox.is_empty()
            && publisher.stats().transport.send.buffered_packets < 64
        {
            continue;
        }
        let max_wait = if link.outbox.is_empty() {
            Duration::from_millis(4)
        } else {
            Duration::from_millis(1)
        };
        let wait = publisher
            .poll_timeout()
            .map_or(max_wait, |at| at.saturating_duration_since(Instant::now()))
            .clamp(Duration::from_micros(100), max_wait);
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
    fn backup_accepts_a_full_handshake_then_rejects_stale_sound() {
        let codec = Arc::new(CodecConfig::Aac(
            AacConfig::new(&AacRate::Hz48000.config()).unwrap(),
        ));
        let frame = |age| {
            Frame {
                offered: Instant::now() - age,
                ms: 0,
                bytes: Arc::from(SILENCE),
            }
            .sample(0, 48000, &codec)
        };
        assert!(frame(CONNECT + Duration::from_millis(500)).is_ok());
        assert!(frame(MAX_AGE + Duration::from_millis(1)).is_err());
        assert!(QUEUE as u128 * 1_024_000 >= MAX_AGE.as_millis() * 48_000);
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
        encrypted_drain(false, false);
    }

    #[test]
    fn accepted_music_drains_if_end_precedes_the_handshake() {
        encrypted_drain(true, false);
    }

    #[test]
    fn lost_final_encrypted_packet_needs_no_later_music_for_retransmission() {
        encrypted_drain(false, true);
    }

    #[test]
    fn accepted_music_cannot_report_a_normal_stop_after_a_failed_handshake() {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let target =
            Secondary::new(&socket.local_addr().unwrap().to_string(), PATH, PASSPHRASE).unwrap();
        let progress = Progress::default();
        let sender = target.start(AacRate::Hz48000, progress.clone()).unwrap();
        sender.offer(0, &Packet::Sound(SILENCE.to_vec()));
        sender.stop();
        assert_eq!(progress.secondary(), Some(Status::Failed(CONNECTION)));
    }

    #[test]
    fn drain_budget_is_bounded_even_for_an_unreasonable_receiver() {
        assert_eq!(drain_budget(Duration::ZERO), Duration::from_millis(7050));
        assert_eq!(
            drain_budget(Duration::from_secs(4)),
            Duration::from_millis(11050)
        );
        assert_eq!(drain_budget(Duration::MAX), Duration::from_secs(14));
    }

    #[test]
    fn longer_negotiated_delivery_survives_normal_stop() {
        // An ACK can precede timed delivery by more than five seconds.
        encrypted_drain_with_window(true, false, Duration::from_millis(5100), 8);
    }

    fn encrypted_drain(early: bool, lose_tail: bool) {
        encrypted_drain_with_window(early, lose_tail, Duration::from_millis(120), 5);
    }

    fn encrypted_drain_with_window(early: bool, lose_tail: bool, latency: Duration, timeout: u64) {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        let target =
            Secondary::new(&socket.local_addr().unwrap().to_string(), PATH, PASSPHRASE).unwrap();
        let mut listener = Listener::new(
            Config {
                latency,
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
        let deadline = Instant::now() + Duration::from_secs(timeout);
        let mut received = Vec::new();
        let mut datagram = [0; 2048];
        let mut connected = false;
        let mut ended = early;
        if early {
            sender.end();
        }
        let mut lost = None;
        let mut retransmitted = false;
        while sender.state.load(Relaxed) != CLOSED {
            assert!(Instant::now() < deadline, "SRT loopback timeout");
            match socket.recv_from(&mut datagram) {
                Ok((n, peer)) => {
                    // The fourth AAC access unit is offered only after
                    // the first three are already on the wire. Drop its
                    // original data datagram but keep every control packet.
                    if lose_tail && ended && n >= 16 && datagram[0] & 0x80 == 0 {
                        let sequence = u32::from_be_bytes(datagram[..4].try_into().unwrap());
                        if lost.is_none() {
                            lost = Some(sequence);
                            continue;
                        }
                        assert_eq!(lost, Some(sequence));
                        retransmitted = true;
                    }
                    listener.handle_datagram(Instant::now(), peer, &datagram[..n])
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => panic!("listener: {e}"),
            }
            listener.handle_timeout(Instant::now());
            while let Some(event) = listener.poll_event() {
                match event {
                    Event::Connect { id, stream_id, .. } => {
                        assert_eq!(stream_id.as_slice(), b"publish:live/event-secondary");
                        assert!(listener.accept(id, Instant::now()));
                        assert_eq!(
                            listener.latency(id),
                            Some(latency.max(Duration::from_secs(2)))
                        );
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
        assert_eq!(retransmitted, lose_tail);
        assert_eq!(received.len() % 188, 0);
        assert!(received.chunks_exact(188).all(|packet| packet[0] == 0x47));
        let mut frame = vec![0xff, 0xf1, 0x4c, 0x80, 1, 0xbf, 0xfc];
        frame.extend_from_slice(SILENCE);
        assert_eq!(
            received
                .windows(frame.len())
                .filter(|&bytes| bytes == frame)
                .count(),
            if early { 3 } else { 4 }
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

    struct MockSocket {
        outcomes: std::collections::VecDeque<std::io::Result<usize>>,
        sent: Vec<Vec<u8>>,
    }

    impl DatagramSocket for MockSocket {
        fn send_datagram(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.sent.push(bytes.to_vec());
            self.outcomes.pop_front().unwrap_or(Ok(bytes.len()))
        }

        fn recv_datagram(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(ErrorKind::WouldBlock.into())
        }
    }

    #[test]
    fn shutdown_retries_the_same_datagram_and_reports_a_persistent_stall() {
        let mut socket = MockSocket {
            outcomes: [ErrorKind::Interrupted, ErrorKind::WouldBlock]
                .map(|kind| Err(kind.into()))
                .into(),
            sent: Vec::new(),
        };
        assert_eq!(send_shutdown(&mut socket, b"stop"), Ok(()));
        assert_eq!(socket.sent, vec![b"stop".to_vec(); 3]);
        socket.sent.clear();
        socket.outcomes = (0..TRANSMIT_BURST)
            .map(|_| Err(ErrorKind::WouldBlock.into()))
            .collect();
        assert_eq!(send_shutdown(&mut socket, b"stop"), Err(SLOW));
        assert_eq!(socket.sent.len(), TRANSMIT_BURST);
        socket.outcomes.push_back(Ok(3));
        assert_eq!(send_shutdown(&mut socket, b"stop"), Err(CONNECTION));
    }

    #[test]
    fn outbox_retries_would_block_and_interrupted_without_discarding_until_deadline() {
        use std::collections::VecDeque;
        let t0 = Instant::now();
        let mut outbox = Outbox::new(Duration::from_millis(500));
        let mut socket = MockSocket {
            outcomes: VecDeque::from([
                Err(ErrorKind::WouldBlock.into()),
                Err(ErrorKind::WouldBlock.into()),
                Ok(5),
                Err(ErrorKind::Interrupted.into()),
                Err(ErrorKind::Interrupted.into()),
                Ok(5),
            ]),
            sent: Vec::new(),
        };
        assert!(matches!(
            outbox.send_fresh(&mut socket, b"pkt-1", t0),
            Ok(SendAttempt::WouldBlock)
        ));
        assert!(!outbox.is_empty());
        assert_eq!(
            outbox.flush_pending(&mut socket, || t0 + Duration::from_millis(499)),
            Ok(false)
        );
        assert!(!outbox.is_empty());
        assert_eq!(
            outbox.flush_pending(&mut socket, || t0 + Duration::from_millis(499)),
            Ok(true)
        );
        assert!(outbox.is_empty());
        assert!(matches!(
            outbox.send_fresh(&mut socket, b"pkt-2", t0),
            Ok(SendAttempt::Interrupted)
        ));
        assert_eq!(
            outbox.flush_pending(&mut socket, || t0 + Duration::from_millis(10)),
            Ok(true)
        );
        assert!(outbox.is_empty());
        assert_eq!(socket.sent.len(), 6);
        assert!(
            socket.sent[0..3]
                .iter()
                .all(|p| p.as_slice() == &b"pkt-1"[..])
        );
        assert!(
            socket.sent[3..6]
                .iter()
                .all(|p| p.as_slice() == &b"pkt-2"[..])
        );

        for kind in [ErrorKind::WouldBlock, ErrorKind::Interrupted] {
            let mut stalled = Outbox::new(Duration::from_millis(500));
            let mut socket = MockSocket {
                outcomes: VecDeque::from([Err(kind.into()), Err(kind.into())]),
                sent: Vec::new(),
            };
            assert!(stalled.send_fresh(&mut socket, b"pkt-3", t0).is_ok());
            assert_eq!(
                stalled.flush_pending(&mut socket, || t0 + Duration::from_millis(500)),
                Err(SLOW)
            );
        }

        let mut failing = Outbox::new(Duration::from_millis(500));
        let mut socket = MockSocket {
            outcomes: VecDeque::from([Ok(2), Err(ErrorKind::ConnectionReset.into())]),
            sent: Vec::new(),
        };
        assert_eq!(
            failing.send_fresh(&mut socket, b"pkt-4", t0).err(),
            Some(CONNECTION)
        );
        assert_eq!(
            failing.send_fresh(&mut socket, b"pkt-5", t0).err(),
            Some(CONNECTION)
        );
    }

    struct FaultySocket {
        inner: UdpSocket,
        faults: std::collections::VecDeque<Option<ErrorKind>>,
        injected: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl DatagramSocket for FaultySocket {
        fn send_datagram(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if let Some(Some(kind)) = self.faults.pop_front() {
                self.injected.fetch_add(1, Relaxed);
                return Err(kind.into());
            }
            self.inner.send(bytes)
        }

        fn recv_datagram(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.inner.recv(buf)
        }
    }

    #[test]
    fn transient_would_block_and_interrupted_on_srt_send_deliver_complete_audio() {
        use std::{collections::VecDeque, sync::atomic::AtomicUsize};
        let listener_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener_socket
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        let peer = listener_socket.local_addr().unwrap();
        let target = Secondary::new(&peer.to_string(), PATH, PASSPHRASE).unwrap();
        let mut listener = Listener::new(
            Config {
                crypto: target.crypto.clone(),
                ..Default::default()
            },
            Instant::now(),
        );
        let client_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        client_socket.connect(peer).unwrap();
        client_socket.set_nonblocking(true).unwrap();
        let injected = Arc::new(AtomicUsize::new(0));
        let faults = VecDeque::from([
            Some(ErrorKind::WouldBlock),
            Some(ErrorKind::Interrupted),
            None,
            None,
            Some(ErrorKind::WouldBlock),
            Some(ErrorKind::WouldBlock),
            Some(ErrorKind::Interrupted),
        ]);
        let mut link = DatagramLink {
            socket: FaultySocket {
                inner: client_socket,
                faults,
                injected: injected.clone(),
            },
            peer,
            outbox: Outbox::new(SEND_DEADLINE),
        };
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let state = Arc::new(AtomicU8::new(ACTIVE));
        let progress = Progress::default();
        progress.set_secondary(Status::Starting);
        let first = Frame {
            offered: Instant::now(),
            ms: 0,
            bytes: Arc::from(SILENCE),
        };
        for ms in [21, 43] {
            tx.try_send(Frame {
                offered: Instant::now(),
                ms,
                bytes: Arc::from(SILENCE),
            })
            .unwrap();
        }
        let worker_state = state.clone();
        let worker_progress = progress.clone();
        let worker = thread::spawn(move || {
            let audio = AacConfig::new(&AacRate::Hz48000.config()).unwrap();
            let config = PublisherConfig {
                mux: MpegTsConfig {
                    audio: Some(audio),
                    max_sample_bytes: MAX_AAC,
                    ..Default::default()
                },
                caller: CallerConfig {
                    stream_id: target.stream_id,
                    crypto: target.crypto,
                    connect_timeout: CONNECT,
                    latency: RECOVERY_WINDOW,
                    send: SendConfig {
                        max_packets: 256,
                        max_bytes: 384 * 1024,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut publisher = SrtPublisher::new(config, peer, Instant::now()).unwrap();
            let result = pump(
                &mut link,
                &mut publisher,
                first,
                audio,
                &rx,
                &worker_state,
                &worker_progress,
            );
            publisher.stop(Instant::now());
            worker_state.store(CLOSED, Relaxed);
            result
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut received = Vec::new();
        let mut datagram = [0; 2048];
        let mut connected = false;
        let mut ended = false;
        while state.load(Relaxed) != CLOSED {
            assert!(Instant::now() < deadline, "SRT loopback timeout");
            match listener_socket.recv_from(&mut datagram) {
                Ok((n, from)) => listener.handle_datagram(Instant::now(), from, &datagram[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => panic!("listener: {e}"),
            }
            listener.handle_timeout(Instant::now());
            while let Some(event) = listener.poll_event() {
                match event {
                    Event::Connect { id, .. } => {
                        assert!(listener.accept(id, Instant::now()));
                        connected = true;
                    }
                    Event::Data { payload, .. } => {
                        received.extend(payload);
                        if !ended {
                            assert_eq!(progress.secondary(), Some(Status::AudioOnly));
                            tx.try_send(Frame {
                                offered: Instant::now(),
                                ms: 64,
                                bytes: Arc::from(SILENCE),
                            })
                            .unwrap();
                            let _ = state.compare_exchange(ACTIVE, ENDING, Relaxed, Relaxed);
                            ended = true;
                        }
                    }
                    Event::Closed { .. } => {}
                }
            }
            while let Some((from, bytes)) = listener.poll_transmit() {
                listener_socket.send_to(&bytes, from).unwrap();
            }
        }
        worker.join().unwrap().unwrap();
        assert!(connected && ended);
        assert_eq!(injected.load(Relaxed), 5);
        let mut frame = vec![0xff, 0xf1, 0x4c, 0x80, 1, 0xbf, 0xfc];
        frame.extend_from_slice(SILENCE);
        assert_eq!(
            received
                .windows(frame.len())
                .filter(|&bytes| bytes == frame)
                .count(),
            4
        );
        let mut ingest = sapflow_hls::TsIngest::new(sapflow_hls::MuxerConfig::default());
        let now = std::time::SystemTime::UNIX_EPOCH;
        for chunk in received.chunks(1316) {
            ingest.push(chunk, now).expect("Sapflow accepts MPEG-TS");
        }
        ingest.finish(now).expect("complete AAC tail");
        let muxer = ingest.muxer().expect("audio programme");
        assert!(muxer.has_content() && muxer.video().is_none());
    }

    struct BlockingSendSocket {
        attempts: Arc<std::sync::atomic::AtomicUsize>,
        first: Option<Vec<u8>>,
    }

    impl DatagramSocket for BlockingSendSocket {
        fn send_datagram(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.attempts.fetch_add(1, Relaxed);
            match &self.first {
                Some(expected) => assert_eq!(bytes, expected.as_slice()),
                None => self.first = Some(bytes.to_vec()),
            }
            Err(ErrorKind::WouldBlock.into())
        }

        fn recv_datagram(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(ErrorKind::WouldBlock.into())
        }
    }

    #[test]
    fn sustained_would_block_keeps_one_datagram_fails_at_deadline_and_allows_stop() {
        use std::sync::atomic::AtomicUsize;
        let audio = AacConfig::new(&AacRate::Hz48000.config()).unwrap();
        let peer = SocketAddr::from((Ipv4Addr::LOCALHOST, 9000));
        let make_publisher = || {
            let config = PublisherConfig {
                mux: MpegTsConfig {
                    audio: Some(audio),
                    max_sample_bytes: MAX_AAC,
                    ..Default::default()
                },
                caller: CallerConfig {
                    stream_id: "publish:live/event-secondary".into(),
                    crypto: None,
                    connect_timeout: CONNECT,
                    latency: RECOVERY_WINDOW,
                    ..Default::default()
                },
                ..Default::default()
            };
            SrtPublisher::new(config, peer, Instant::now()).unwrap()
        };

        let attempts = Arc::new(AtomicUsize::new(0));
        let mut link = DatagramLink {
            socket: BlockingSendSocket {
                attempts: attempts.clone(),
                first: None,
            },
            peer,
            outbox: Outbox::new(Duration::from_millis(60)),
        };
        let mut publisher = make_publisher();
        let (_tx, rx) = mpsc::sync_channel(QUEUE);
        let state = AtomicU8::new(ACTIVE);
        let progress = Progress::default();
        progress.set_secondary(Status::Starting);
        let first = Frame {
            offered: Instant::now(),
            ms: 0,
            bytes: Arc::from(SILENCE),
        };
        let result = pump(
            &mut link,
            &mut publisher,
            first,
            audio,
            &rx,
            &state,
            &progress,
        );
        assert_eq!(result, Err(SLOW));
        assert!(attempts.load(Relaxed) >= 2);
        assert!(!link.outbox.is_empty());

        let attempts = Arc::new(AtomicUsize::new(0));
        let mut link = DatagramLink {
            socket: BlockingSendSocket {
                attempts: attempts.clone(),
                first: None,
            },
            peer,
            outbox: Outbox::new(Duration::from_secs(5)),
        };
        let (_tx, rx) = mpsc::sync_channel(QUEUE);
        let state = Arc::new(AtomicU8::new(ACTIVE));
        let progress = Progress::default();
        progress.set_secondary(Status::Starting);
        let first = Frame {
            offered: Instant::now(),
            ms: 0,
            bytes: Arc::from(SILENCE),
        };
        let worker_state = state.clone();
        let worker_progress = progress.clone();
        let worker = thread::spawn(move || {
            let audio = AacConfig::new(&AacRate::Hz48000.config()).unwrap();
            let config = PublisherConfig {
                mux: MpegTsConfig {
                    audio: Some(audio),
                    max_sample_bytes: MAX_AAC,
                    ..Default::default()
                },
                caller: CallerConfig {
                    stream_id: "publish:live/event-secondary".into(),
                    crypto: None,
                    connect_timeout: CONNECT,
                    latency: RECOVERY_WINDOW,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut publisher = SrtPublisher::new(config, peer, Instant::now()).unwrap();
            pump(
                &mut link,
                &mut publisher,
                first,
                audio,
                &rx,
                &worker_state,
                &worker_progress,
            )
        });
        let start = Instant::now();
        while attempts.load(Relaxed) < 2 {
            assert!(start.elapsed() < Duration::from_secs(2));
            thread::sleep(Duration::from_millis(1));
        }
        let cancelled = Instant::now();
        progress.stop_sending();
        assert_eq!(worker.join().unwrap(), Ok(()));
        assert!(cancelled.elapsed() < Duration::from_secs(1));
    }
}
