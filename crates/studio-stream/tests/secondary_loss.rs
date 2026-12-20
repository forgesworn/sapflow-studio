//! Optional, real-time encrypted secondary tests, with generated media only.
//! Requires ffmpeg with lavfi and the native AAC encoder on PATH.
//! cargo test --release --locked -p studio-stream --test secondary_loss -- --ignored --nocapture --test-threads=1
//!
//! Each trial takes about 31 seconds. The loss schedule is seeded, but
//! ACK and retransmission timing depend on scheduling. An ACK can advance
//! across a receiver drop. Check the delivered bytes even on a clean stop.

use sapflow_srt::{
    CloseReason, Config, Event, Listener,
    crypto::{CryptoConfig, KeySize},
};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap, HashSet},
    fs,
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime},
};
use studio_stream::{AacRate, Packet, Progress, Secondary, Status};

const FRAMES: usize = 1408;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const POLL: Duration = Duration::from_micros(600);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("studio-secondary-{}-{stamp}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    // No hardware, streaming protocols, inherited stdin or unbounded log.
    fn ffmpeg(&self, args: &[&str], output: &str) -> Vec<Vec<u8>> {
        let mut job = Command::new("ffmpeg")
            .current_dir(&self.0)
            .args(["-v", "error", "-nostdin", "-y"])
            .args(args)
            .args(["-fs", &MAX_BYTES.to_string(), "-f", "adts", output])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("this optional test needs ffmpeg on PATH");
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            if let Some(exit) = job.try_wait().unwrap() {
                assert!(exit.success(), "ffmpeg {output}: {exit}");
                break;
            }
            if Instant::now() >= deadline {
                let _ = job.kill();
                let _ = job.wait();
                panic!("ffmpeg timeout for {output}");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let file = self.0.join(output);
        assert!(fs::metadata(&file).unwrap().len() <= MAX_BYTES as u64);
        let data = fs::read(file).unwrap();
        let mut bytes = data.as_slice();
        let mut frames = Vec::new();
        while !bytes.is_empty() {
            assert!(bytes.len() >= 7 && bytes[0] == 0xff && bytes[1] & 0xf7 == 0xf1);
            let size = (usize::from(bytes[3] & 3) << 11)
                | (usize::from(bytes[4]) << 3)
                | usize::from(bytes[5] >> 5);
            assert!(size > 7 && size <= bytes.len() && frames.len() < 1500);
            frames.push(bytes[7..size].to_vec());
            bytes = &bytes[size..];
        }
        frames
    }

    fn stereo(&self, dense: bool) -> Vec<Vec<u8>> {
        let (left, right) = if dense {
            (
                "0.22*sin(2*PI*(430*t+13.123*t*t))+0.15*sin(2*PI*(990*t+2.21*t*t))+0.07*(random(0)-0.5)",
                "0.25*sin(2*PI*(286*t+17.151*t*t))+0.22*sin(2*PI*(1330*t+2.03*t*t))+0.06*(random(1)-0.5)",
            )
        } else {
            (
                "0.26*sin(2*PI*(430*t+13.123*t*t))+0.15*sin(2*PI*(990*t+2.21*t*t))",
                "0.28*sin(2*PI*(286*t+17.151*t*t))+0.22*sin(2*PI*(1330*t+2.03*t*t))",
            )
        };
        let signal = format!("aevalsrc={left}|{right}:s=48000:d=31");
        let mut frames = self.ffmpeg(
            &[
                "-f", "lavfi", "-i", &signal, "-c:a", "aac", "-b:a", "320k", "-threads", "1",
                "-ar", "48000", "-ac", "2",
            ],
            "in.aac",
        );
        // Offer the same 1408 units irrespective of encoder priming and
        // flush behaviour. Never truncate the receiver output.
        frames.truncate(FRAMES);
        assert_eq!(frames.iter().collect::<HashSet<_>>().len(), FRAMES);
        frames
    }

    fn check(&self, ts: &[u8], expected: &[Vec<u8>]) {
        fs::write(self.0.join("out.ts"), ts).unwrap();
        let frames = self.ffmpeg(
            &[
                "-protocol_whitelist",
                "file",
                "-f",
                "mpegts",
                "-i",
                "out.ts",
                "-map",
                "0:a:0",
                "-c:a",
                "copy",
            ],
            "out.aac",
        );
        let first_difference = frames.iter().zip(expected).position(|(a, b)| a != b);
        eprintln!(
            "AAC received {}/{FRAMES}, first mismatch {first_difference:?}",
            frames.len()
        );
        assert_eq!(frames.len(), expected.len());
        assert_eq!(first_difference, None);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for name in ["in.aac", "out.ts", "out.aac"] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

// SplitMix64 finaliser. Use the original relative sequence number and
// retry index so the same media sees the same losses at different latencies.
fn draw(index: u64, seed: u64) -> u64 {
    let x = (index + seed * 74037 + 143).wrapping_mul(0x9e3779b97f4a7c15);
    let x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    let x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

type Delayed = Reverse<(Instant, u64, bool, SocketAddr, Vec<u8>)>;

#[derive(Default)]
struct Link {
    seed: u64,
    loss: u64,
    queue: BinaryHeap<Delayed>,
    initial: Option<u32>,
    attempts: HashMap<u32, u64>,
    serial: u64,
    controls: u64,
    erased: u64,
}

impl Link {
    fn enqueue(
        &mut self,
        now: Instant,
        inbound: bool,
        peer: SocketAddr,
        bytes: &[u8],
        connected: bool,
    ) {
        assert!(peer.ip().is_loopback() && (16..=1500).contains(&bytes.len()));
        self.serial += 1;
        let mut id = self.serial + if inbound { 2_000_000 } else { 4_000_000 };
        let drop = if inbound && bytes[0] & 0x80 == 0 {
            let seq = u32::from_be_bytes(bytes[..4].try_into().unwrap());
            let index = seq.wrapping_sub(*self.initial.get_or_insert(seq)) & 0x7fff_ffff;
            assert!(index < 10_000);
            let attempt = self.attempts.entry(index).or_default();
            id = u64::from(index) + *attempt * 10_000;
            *attempt += 1;
            draw(id, self.seed)
        } else if connected && bytes[1] != 0 && bytes[1] != 5 {
            // Exercise control loss in both directions, excluding setup
            // and shutdown. Never impair an actual interface.
            self.controls += 1;
            draw(self.controls, self.seed + 11)
        } else {
            u64::MAX
        };
        if drop != u64::MAX && drop % 10_000 < self.loss * 100 {
            self.erased += 1;
            return;
        }
        // 60 ms nominal RTT, ±10 ms jitter independently on each leg.
        let at = now + Duration::from_micros(20_000 + draw(id, self.seed + 2003) % 20_001);
        assert!(self.queue.len() < 512);
        self.queue
            .push(Reverse((at, self.serial, inbound, peer, bytes.to_vec())));
    }

    fn tick(&mut self, socket: &UdpSocket, listener: &mut Listener, now: Instant, connected: bool) {
        let mut data = [0; 2048];
        for _ in 0..128 {
            match socket.recv_from(&mut data) {
                Ok((size, peer)) => self.enqueue(now, true, peer, &data[..size], connected),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    break;
                }
                Err(e) => panic!("loopback: {e}"),
            }
        }
        while self
            .queue
            .peek()
            .is_some_and(|Reverse(packet)| packet.0 <= now)
        {
            let Reverse((_, _, inbound, peer, data)) = self.queue.pop().unwrap();
            if inbound {
                listener.handle_datagram(now, peer, &data);
            } else {
                socket.send_to(&data, peer).unwrap();
            }
        }
        listener.handle_timeout(now);
    }
}

fn trial(fixture: &Fixture, frames: &[Vec<u8>], seed: u64, loss: u64) {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    let phrase = "generated stereo rehearsal fixture";
    let target = Secondary::new(
        &socket.local_addr().unwrap().to_string(),
        "live/event-generated-stereo",
        phrase,
    )
    .unwrap();
    let config = Config {
        max_connections: 1,
        crypto: Some(CryptoConfig::new(phrase.as_bytes().to_vec(), KeySize::Aes128).unwrap()),
        require_encryption: true,
        ..Default::default()
    };
    let mut listener = Listener::new(config, Instant::now());
    let progress = Progress::default();
    let sender = target.start(AacRate::Hz48000, progress.clone()).unwrap();
    let mut link = Link {
        seed,
        loss,
        ..Default::default()
    };
    let mut ts = Vec::new();
    let mut offered = 0;
    let mut ack = None;
    let mut latency = None;
    let mut first = None;
    let mut final_stats = None;
    let start = Instant::now();
    while final_stats.is_none() || progress.secondary_active() {
        let now = Instant::now();
        let elapsed = now.duration_since(start);
        assert!(
            elapsed < Duration::from_secs(40),
            "secondary timeout at {loss}% loss"
        );
        match progress.secondary() {
            Some(Status::Failed(reason)) => panic!("secondary: {reason}"),
            Some(Status::AudioOnly) if ack.is_none() => ack = Some(elapsed),
            _ => {}
        }
        if offered < frames.len() {
            let us = offered as u64 * 1_024_000_000 / 48000;
            if elapsed >= Duration::from_micros(us) {
                sender.offer((us + 500) / 1000, &Packet::Sound(frames[offered].clone()));
                offered += 1;
                if offered == frames.len() {
                    sender.end();
                }
            }
        }
        link.tick(&socket, &mut listener, now, latency.is_some());
        while let Some(event) = listener.poll_event() {
            match event {
                Event::Connect { id, stream_id, .. } => {
                    assert_eq!(stream_id, b"publish:live/event-generated-stereo");
                    assert!(listener.accept(id, now));
                    latency = listener.latency(id);
                }
                Event::Data { payload, .. } => {
                    first.get_or_insert(elapsed);
                    assert!(ts.len() + payload.len() <= MAX_BYTES);
                    ts.extend(payload);
                }
                Event::Closed { reason, stats, .. } => {
                    assert_eq!(reason, Some(CloseReason::Shutdown));
                    final_stats = Some(stats);
                }
            }
        }
        while let Some((peer, bytes)) = listener.poll_transmit() {
            link.enqueue(now, false, peer, &bytes, latency.is_some());
        }
        thread::sleep(POLL);
    }
    sender.stop();
    let stats = final_stats.unwrap();
    let unique = link.attempts.len() as u64;
    let retries = link.attempts.values().sum::<u64>() - unique;
    eprintln!(
        "seed={seed} loss={loss}% latency={latency:?} ack={ack:?} first={first:?} erased={} retries={retries} decrypted={}/{} dropped={}",
        link.erased, stats.decrypted, unique, stats.dropped
    );
    assert_eq!(latency, Some(Duration::from_millis(1200)));
    assert!(ack.is_some() && first.is_some());
    assert_eq!(offered, FRAMES);
    assert_eq!(progress.read(), Status::Starting);
    assert_eq!(progress.secondary(), Some(Status::Stopped));
    assert_eq!(link.erased == 0, loss == 0);
    assert!(loss == 0 || retries > 0);
    fixture.check(&ts, frames);
    assert_eq!(stats.dropped, 0);
    assert_eq!(stats.decrypted, unique);
}

#[test]
#[ignore = "about two minutes of real-time loopback, needs ffmpeg"]
fn encrypted_secondary_preserves_stereo_under_jitter_and_loss() {
    let fixture = Fixture::new();
    let audio = fixture.stereo(true);
    for loss in [0, 2, 5, 10] {
        trial(&fixture, &audio, 2, loss);
    }
}

#[test]
#[ignore = "about one minute of real-time loopback, needs ffmpeg"]
fn encrypted_secondary_extreme_loss() {
    let fixture = Fixture::new();
    // The second schedule erases data datagram 598 eight consecutive
    // times. A clean stop is insufficient proof of delivery.
    trial(&fixture, &fixture.stereo(false), 1, 20);
    trial(&fixture, &fixture.stereo(true), 2, 20);
}
