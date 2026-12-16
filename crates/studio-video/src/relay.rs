use std::sync::{
    Arc,
    atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed},
};
use std::{
    sync::mpsc::{self, SyncSender},
    thread,
    time::{Duration, Instant},
};
use studio_stream::{AacRate, Broadcast, Destination, Packet, Progress, VideoBudget};

#[cfg(target_os = "macos")]
use std::{ffi::c_void, slice};
pub use studio_stream::{Endpoint, LocalServer, RemoteServer, Status as StreamStatus};

pub enum Stream {
    Rehearsal,
    Server(LocalServer),
    Remote(RemoteServer),
}

impl Stream {
    pub(crate) fn destination(self, dir: &std::path::Path) -> Destination {
        match self {
            Stream::Rehearsal => Destination::Rehearsal(dir.join("Stream.mp4")),
            Stream::Server(server) => Destination::Local(server),
            Stream::Remote(server) => Destination::Remote(server),
        }
    }
}

enum Message {
    Sample(Instant, u64, usize, Packet),
    End,
}

#[derive(Default)]
struct Queue {
    sent: AtomicU64,
    bytes: AtomicUsize,
}
pub(crate) struct Owner {
    tx: SyncSender<Message>,
    queue: Arc<Queue>,
    video: VideoBudget,
    newest: u64,
    rate: Arc<AtomicU32>,
}

pub(crate) fn publisher(
    dest: Destination,
    audio: Option<AacRate>,
) -> (Progress, Arc<AtomicU32>, Option<Owner>) {
    let (tx, rx) = mpsc::sync_channel(320);
    let queue = Arc::new(Queue::default());
    let video = VideoBudget::default();
    let rate = Arc::new(AtomicU32::new(video.target()));
    let owner = Owner {
        tx,
        video,
        newest: 0,
        queue: queue.clone(),
        rate: rate.clone(),
    };
    let progress = Progress::default();
    let indicator = progress.clone();
    let work = thread::Builder::new()
        .name("Studio publisher".into())
        .spawn(move || {
            let run = || {
                // Do not contact a destination if camera setup produced no media.
                let next = || rx.recv_timeout(Duration::from_secs(5)).ok();
                let Some(first @ Message::Sample(..)) = next() else {
                    return Err("No media to send. Check your inputs.");
                };
                let mut stream = Broadcast::open(dest, audio, indicator.clone())?;
                for message in std::iter::once(first).chain(std::iter::from_fn(next)) {
                    if indicator.read() == StreamStatus::Stopping {
                        return stream.stop_sending();
                    }
                    match message {
                        Message::Sample(at, ms, size, packet) => {
                            queue.bytes.fetch_sub(size, Relaxed);
                            if at.elapsed() > Duration::from_secs(3) {
                                return Err("Stream fell behind. Check the receiver.");
                            }
                            stream.push(ms, packet)?;
                            queue.sent.fetch_max(ms, Relaxed);
                        }
                        Message::End => return stream.finish(),
                    }
                }
                Err("Stream interrupted. Check the inputs and receiver.")
            };
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
                Ok(Ok(())) => (),
                Ok(Err(reason)) => indicator.fail(reason),
                Err(_) => indicator.fail("Stream worker stopped unexpectedly."),
            }
        });
    if work.is_err() {
        progress.fail("Cannot start the stream worker.");
        return (progress, rate, None);
    }
    (progress, rate, Some(owner))
}

impl Owner {
    pub(crate) fn offer(&mut self, ms: u64, packet: Packet) -> Result<u32, &'static str> {
        const FULL: &str = "Stream fell behind. Check the receiver.";
        let bytes = match &packet {
            Packet::Sound(data) => data.len(),
            Packet::Picture { avcc, data } => {
                // Measure only work already offered to the publisher. Counting
                // this picture too would mistake a slow camera, skipped frame
                // or AAC encoder delay for congestion even on an empty queue.
                let target = self
                    .video
                    .update(self.newest, self.queue.sent.load(Relaxed));
                self.rate.store(target, Relaxed);
                data.len() + avcc.as_ref().map_or(0, Vec::len)
            }
        };
        self.newest = self.newest.max(ms);
        if self.queue.bytes.fetch_add(bytes, Relaxed) + bytes > 4 << 20 {
            return Err(FULL);
        }
        self.tx
            .try_send(Message::Sample(Instant::now(), ms, bytes, packet))
            .map_err(|_| FULL)?;
        Ok(self.video.target())
    }

    pub(crate) fn end(&self) {
        let _ = self.tx.try_send(Message::End);
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn start(dest: Destination, audio: bool) -> (Progress, Arc<AtomicU32>, *mut c_void) {
    let (progress, rate, owner) = publisher(dest, audio.then_some(AacRate::Hz48000));
    (
        progress,
        rate,
        owner.map_or(std::ptr::null_mut(), |o| Box::into_raw(Box::new(o)).cast()),
    )
}

// SAFETY: the only caller is SFRelay on its serial queue. It retains each
// sample and configuration until this function returns. All slices are copied.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_offer(
    owner: *mut Owner,
    audio: bool,
    ms: i64,
    data: *const u8,
    size: usize,
    config: *const u8,
    config_size: usize,
) -> u32 {
    if owner.is_null()
        || data.is_null()
        || ms < 0
        || size == 0
        || size > 1 << 20
        || config_size > 65536
        || (config_size > 0 && config.is_null())
    {
        return 0;
    }
    let sender = unsafe { &mut *owner };
    let data = unsafe { slice::from_raw_parts(data, size) }.to_vec();
    let packet = if audio {
        Packet::Sound(data)
    } else {
        let avcc = (config_size > 0)
            .then(|| unsafe { slice::from_raw_parts(config, config_size) }.to_vec());
        Packet::Picture { avcc, data }
    };
    sender.offer(ms as u64, packet).unwrap_or(0)
}

// SAFETY: SFRelay terminates the unique Box from start exactly once, after
// the last offer. A missing End (including queue overflow) means incomplete.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_end(owner: *mut Owner, complete: bool) {
    let owner = unsafe { Box::from_raw(owner) };
    if complete {
        owner.end();
    }
}

#[test]
fn no_media_cannot_open_a_server_connection() {
    use std::net::{Ipv4Addr, TcpListener};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let target = LocalServer::new(listener.local_addr().unwrap().port(), "unused").unwrap();
    let (progress, _, owner) = publisher(Destination::Local(target), Some(AacRate::Hz48000));
    drop(owner.unwrap());
    let start = Instant::now();
    while !progress.read().finished() {
        assert!(start.elapsed() < Duration::from_secs(2));
        thread::sleep(Duration::from_millis(10));
    }
    assert!(matches!(progress.read(), StreamStatus::Failed(_)));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn sparse_pictures_do_not_hold_a_drained_connection_at_low_quality() {
    let (tx, rx) = mpsc::sync_channel(1);
    let mut owner = Owner {
        tx,
        queue: Arc::default(),
        video: VideoBudget::default(),
        newest: 0,
        rate: Arc::default(),
    };
    let picture = || Packet::Picture {
        avcc: None,
        data: vec![1],
    };
    for ms in (0..=10000).step_by(250) {
        let target = owner.offer(ms, picture()).unwrap();
        assert_eq!(target, 4_000_000);
        let Message::Sample(_, sent, _, _) = rx.try_recv().unwrap() else {
            unreachable!()
        };
        owner.queue.sent.store(sent, Relaxed);
    }
}
