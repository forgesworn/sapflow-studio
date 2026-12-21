//! Local RTMP ingest into real Sapflow LL-HLS fragments. Save a second MP4
//! from completed segments, never by copying the source recording.
use super::*;
use sapflow_hls::{
    FlvIngest, MuxerConfig,
    muxer::{Entry, LEADING_GAPS},
};
use sapflow_rtmp::{Connection, Event};
use std::{fs::File, net::TcpListener, time::SystemTime};

const DISK: &str = "Cannot write the stream copy. Check free space.";
const SHORT: &str = "No complete stream segment. Record for at least five seconds.";
pub(super) type Receiver = thread::JoinHandle<Result<u64>>;

// A receiver stuck in the filesystem owns only its private copy and
// socket. Never claim it was saved, or keep the desk waiting on sync_all.
pub(super) fn saved(handle: Receiver, deadline: Instant) -> Result<u64> {
    while !handle.is_finished() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("Timed out saving the rehearsal stream. Check the local master.");
        }
        thread::sleep(remaining.min(Duration::from_millis(5)));
    }
    handle.join().map_err(|_| CONNECTION)?
}

#[test]
fn blocked_receiver_cannot_claim_a_saved_copy() {
    let (release, blocked) = std::sync::mpsc::channel::<()>();
    let writer = thread::spawn(move || {
        let _ = blocked.recv_timeout(Duration::from_secs(2));
        Ok(5)
    });
    assert!(
        saved(writer, Instant::now())
            .unwrap_err()
            .contains("Timed out")
    );
    drop(release);
    assert_eq!(
        saved(thread::spawn(|| Ok(7)), Instant::now() + DRAIN_TIMEOUT),
        Ok(7)
    );
}

fn pair() -> io::Result<(TcpStream, TcpStream)> {
    // Bind before connecting. Only our own socket pair ever exchanges bytes.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let client = TcpStream::connect_timeout(&listener.local_addr()?, TIMEOUT)?;
    listener.set_nonblocking(true)?;
    // connect_timeout can return just before the peer becomes acceptable,
    // even on loopback. Never block forever or accept a different client.
    let deadline = Instant::now() + TIMEOUT;
    let (server, peer) = loop {
        match listener.accept() {
            Ok(pair) => break pair,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(2));
            }
            Err(e) => return Err(e),
        }
    };
    if peer != client.local_addr()? {
        return Err(io::ErrorKind::ConnectionRefused.into());
    }
    // Accepted sockets can inherit the listener’s non-blocking flag on macOS.
    server.set_nonblocking(false)?;
    server.set_read_timeout(Some(Duration::from_secs(5)))?;
    server.set_write_timeout(Some(TIMEOUT))?;
    server.set_nodelay(true)?;
    Ok((client, server))
}

// A timed-out filesystem syscall may outlive its UI session. Bound
// the number of workers even if an operator retries on a wedged disk.
static WRITERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
struct WriterPermit;
impl WriterPermit {
    fn acquire() -> Result<Self> {
        use std::sync::atomic::Ordering::Relaxed;
        WRITERS
            .fetch_update(Relaxed, Relaxed, |n| (n < 8).then_some(n + 1))
            .map(|_| Self)
            .map_err(|_| "Private stream copies are still closing. Check storage.")
    }
}
impl Drop for WriterPermit {
    fn drop(&mut self) {
        WRITERS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(super) fn start(
    path: PathBuf,
    progress: Progress,
    audio: bool,
) -> Result<(TcpStream, Receiver)> {
    let permit = WriterPermit::acquire()?;
    let (client, server) =
        pair().map_err(|_| "Could not start the private receiver. Try another take.")?;
    let receiver = thread::Builder::new()
        .name("Sapflow receiver".into())
        .spawn(move || {
            let _permit = permit;
            let result = receive(server, path, &progress, audio);
            if let Err(reason) = result {
                progress.fail(reason);
            }
            result
        })
        .map_err(|_| CONNECTION)?;
    Ok((client, receiver))
}

fn receive(mut socket: TcpStream, path: PathBuf, progress: &Progress, audio: bool) -> Result<u64> {
    let mut conn = Connection::new(2);
    let mut ingest = FlvIngest::new(MuxerConfig {
        segment_count: 7,
        ..Default::default()
    });
    let mut file = File::create_new(path).map_err(|_| DISK)?;
    let mut count = 0;
    let mut buf = [0; 16384];
    loop {
        let n = socket.read(&mut buf).map_err(|_| CONNECTION)?;
        if n == 0 {
            return Err(CONNECTION);
        }
        conn.feed(&buf[..n]).map_err(|_| CONNECTION)?;
        while let Some(event) = conn.poll().map_err(|_| CONNECTION)? {
            let now = SystemTime::now();
            let finished = matches!(event, Event::Finished);
            let update = match event {
                Event::Publish { app, key } if app == "live" && key == "studio-check" => {
                    conn.accept_publish();
                    continue;
                }
                Event::Metadata { audio } => {
                    ingest.expect_audio(audio);
                    continue;
                }
                Event::Tracks { tracks } => {
                    ingest.declare_tracks(tracks, now).map_err(|_| MEDIA)?
                }
                Event::Video { timestamp, data } => {
                    ingest.video(timestamp, &data, now).map_err(|_| MEDIA)?
                }
                Event::Audio { timestamp, data } => {
                    ingest.audio_at(timestamp, &data, now).map_err(|_| MEDIA)?
                }
                Event::Finished => ingest.muxer_mut().ok_or(SHORT)?.interrupt(now),
                _ => return Err(CONNECTION),
            };
            if update.media_loss || update.restarted {
                return Err(MEDIA);
            }
            if update.segment {
                let muxer = ingest.muxer().ok_or(MEDIA)?;
                if muxer.late_audio_dropped() > 0
                    || muxer.tracks().has_audio() != audio
                    || !muxer.tracks().has_video()
                {
                    return Err(MEDIA);
                }
                for entry in muxer.entries() {
                    let Entry::Segment(seg) = entry else { continue };
                    if seg.id < LEADING_GAPS + count {
                        continue;
                    }
                    if seg.id != LEADING_GAPS + count
                        || seg.discontinuity
                        || seg.initialization.id != 0
                    {
                        return Err(MEDIA);
                    }
                    if count == 0 {
                        file.write_all(&seg.initialization.data).map_err(|_| DISK)?;
                    }
                    for chunk in seg.data.chunks() {
                        file.write_all(chunk).map_err(|_| DISK)?;
                    }
                    count += 1;
                    progress.set(Status::Receiving(count));
                }
            }
            if finished {
                if count == 0 {
                    return Err(SHORT);
                }
                file.sync_all().map_err(|_| DISK)?;
                return Ok(count);
            }
        }
        socket
            .write_all(&conn.take_output())
            .map_err(|_| CONNECTION)?;
    }
}

#[test]
fn repeated_private_connections_can_exchange_bytes() {
    for _ in 0..128 {
        let (mut client, mut server) = pair().unwrap();
        assert!(client.peer_addr().unwrap().ip().is_loopback());
        assert_eq!(server.peer_addr().unwrap(), client.local_addr().unwrap());
        client.write_all(b"studio").unwrap();
        let mut buf = [0u8; 6];
        server.read_exact(&mut buf).unwrap();
        assert_eq!(&buf, b"studio");
    }
}
