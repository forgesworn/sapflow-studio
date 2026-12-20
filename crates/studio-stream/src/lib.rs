//! Studio's bounded RTMP publisher and private Sapflow rehearsal receiver.
//! All socket, packaging and disk work runs off the input and GUI threads.
#![forbid(unsafe_code)]
mod listen;
pub use listen::{ListenState, Listener, Viewer};
mod quality;
mod secondary;
pub use secondary::{Secondary, SecondarySender};
mod transport;
use transport::Transport;
pub use transport::{Endpoint, RemoteServer};
mod rehearsal;
pub use quality::VideoBudget;

use sapflow_rtmp::{
    TrackSet,
    client::{ClientError, Publisher, PublisherConfig, PublisherState},
};
use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

pub type Result<T> = std::result::Result<T, &'static str>;
const CONNECTION: &str = "Stream disconnected. Check the receiver.";
const SLOW: &str = "Stream fell behind. Check the receiver and disk.";
const MEDIA: &str = "Stream picture or sound was interrupted.";
const REFUSED: &str = "Stream refused. Check the server and stream key.";
const EXPIRED: &str = "Stream timed out. Check the server and connection.";
pub fn congested(reason: &str) -> bool {
    reason == SLOW
}
/// Only retry transport interruptions after a successful publication. A
/// refusal, failed TLS verification or bad codec must stop the publisher.
pub fn retryable(reason: &str) -> bool {
    matches!(
        reason,
        CONNECTION | SLOW | EXPIRED | transport::REACH | transport::LOOKUP
    )
}

const TIMEOUT: Duration = Duration::from_secs(2);

/// A private self-test creates its own matched sockets and received copy.
/// A separate server must be selected explicitly. Remote output requires TLS.
#[derive(Clone)]
pub enum Destination {
    Rehearsal(PathBuf),
    Local(LocalServer),
    Remote(RemoteServer),
}

#[derive(Clone)]
pub struct LocalServer {
    port: u16,
    key: String,
    pub audio_fallback: bool,
    pub secondary: Option<Secondary>,
}

impl LocalServer {
    pub fn new(port: u16, key: &str) -> Result<Self> {
        if port == 0 {
            return Err("Enter a valid port.");
        }
        validate_key(key)?;
        Ok(Self {
            port,
            key: key.to_owned(),
            audio_fallback: false,
            secondary: None,
        })
    }
}

fn validate_key(key: &str) -> Result<()> {
    if key.is_empty()
        || key.len() > 2048
        || !key
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"/\\#".contains(&b))
        || matches!(key.split('?').next(), None | Some("" | "." | ".."))
    {
        return Err("Enter the stream key only, without the server address.");
    }
    Ok(())
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    #[default]
    Starting,
    Receiving(u64),
    Sending,
    Reconnecting {
        attempt: u8,
        limit: u8,
        audio_only: bool,
    },
    AudioOnly,
    Stopping,
    Stopped,
    Saved(u64),
    Sent,
    Failed(&'static str),
}

impl Status {
    pub fn finished(self) -> bool {
        matches!(
            self,
            Self::Saved(_) | Self::Sent | Self::Stopped | Self::Failed(_)
        )
    }
}

#[derive(Default)]
struct Activity {
    secondary: Option<Status>,
    status: Status,
    sent: Option<Instant>,
    ending: bool,
    restore: bool,
    budget: RestoreBudget,
    recoveries: u32,
}

// A restore followed by another rescue costs two recorder rolls. Reserve
// headroom for genuine outages within the receiver's default burst of eight.
// This is local pacing, not an assertion that the remote recorder is running.
#[derive(Default)]
struct RestoreBudget {
    spent: u8,
    refill: Option<Instant>,
}
impl RestoreBudget {
    fn wait(&mut self, now: Instant) -> Duration {
        let interval = Duration::from_secs(120);
        while let Some(due) = self.refill {
            if now < due {
                return if self.spent >= 3 {
                    due - now
                } else {
                    Duration::ZERO
                };
            }
            self.spent -= 1;
            self.refill = (self.spent > 0).then_some(due + interval);
        }
        Duration::ZERO
    }
    fn spend(&mut self, now: Instant) -> bool {
        if !self.wait(now).is_zero() {
            return false;
        }
        self.spent += 1;
        self.refill.get_or_insert(now + Duration::from_secs(120));
        true
    }
}

#[derive(Default, Clone)]
pub struct Progress(Arc<Mutex<Activity>>);
impl Progress {
    fn activity(&self) -> std::sync::MutexGuard<'_, Activity> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn set_secondary(&self, next: Status) {
        let mut state = self.activity();
        if state
            .secondary
            .is_none_or(|s| !s.finished() && (s != Status::Stopping || next.finished()))
        {
            state.secondary = Some(next);
        }
    }
    pub fn secondary(&self) -> Option<Status> {
        self.activity().secondary
    }
    pub fn secondary_active(&self) -> bool {
        self.secondary().is_some_and(|s| !s.finished())
    }
    pub fn read(&self) -> Status {
        self.activity().status
    }
    /// Last successful media write to the connection, independent of the
    /// capture and disk clocks. This says nothing about audience playback.
    pub fn last_sent(&self) -> Option<Instant> {
        self.activity().sent
    }
    fn set(&self, next: Status) {
        let mut state = self.activity();
        if !state.status.finished() && (state.status != Status::Stopping || next.finished()) {
            let reconnecting = matches!(state.status, Status::Reconnecting { .. });
            state.status = next;
            if matches!(next, Status::Sending | Status::AudioOnly) {
                if reconnecting {
                    state.recoveries = state.recoveries.saturating_add(1);
                }
                state.sent = Some(Instant::now());
            }
        }
    }
    fn check(&self) -> Result<()> {
        let status = self.read();
        if status == Status::Stopping || status.finished() {
            Err("Sending cancelled.")
        } else {
            Ok(())
        }
    }
    pub fn recoveries(&self) -> u32 {
        self.activity().recoveries
    }
    pub fn restore_wait(&self) -> Duration {
        self.activity().budget.wait(Instant::now())
    }
    pub fn restore_video(&self) {
        let mut state = self.activity();
        if state.status == Status::AudioOnly
            && !state.ending
            && state.budget.wait(Instant::now()).is_zero()
        {
            state.restore = true;
        }
    }
    pub fn take_restore_request(&self) -> bool {
        std::mem::take(&mut self.activity().restore)
    }
    /// A normal stop can flush an established connection, never start a new one.
    pub fn end_take(&self) {
        let mut state = self.activity();
        state.ending = true;
        if matches!(state.status, Status::Starting | Status::Reconnecting { .. }) {
            state.status = Status::Stopping;
        }
    }
    pub fn reconnect(&self, attempt: u8, limit: u8, audio_only: bool) -> Result<()> {
        let mut state = self.activity();
        if state.ending
            || !matches!(
                state.status,
                Status::Sending | Status::AudioOnly | Status::Reconnecting { .. }
            )
        {
            return Err("Stream ended before it could reconnect.");
        }
        if !audio_only && state.status == Status::AudioOnly && !state.budget.spend(Instant::now()) {
            return Err("Video restore is cooling down.");
        }
        state.status = Status::Reconnecting {
            attempt,
            limit,
            audio_only,
        };
        state.restore = false;
        Ok(())
    }
    pub fn stop_sending(&self) {
        let mut state = self.activity();
        if state.secondary.is_some_and(|s| !s.finished()) {
            state.secondary = Some(Status::Stopping);
        }
        let status = &mut state.status;
        if matches!(
            *status,
            Status::Starting | Status::Sending | Status::Reconnecting { .. } | Status::AudioOnly
        ) {
            *status = Status::Stopping;
        }
    }
    pub fn fail(&self, reason: &'static str) {
        let status = &mut self.activity().status;
        if !status.finished() {
            *status = if *status == Status::Stopping {
                Status::Stopped
            } else {
                Status::Failed(reason)
            };
        }
    }
}

fn protocol(error: ClientError) -> &'static str {
    match error {
        ClientError::Refused(_) => REFUSED,
        ClientError::Timeout => EXPIRED,
        ClientError::Backpressure => SLOW,
        ClientError::InvalidMedia | ClientError::MediaTooLarge => MEDIA,
        _ => "Stream protocol error. Check the receiver.",
    }
}

/// Stereo AAC-LC. Use the same sample clock for the codec and the RTMP
/// AudioSpecificConfig, including when a music interface is set to 44.1 kHz.
#[derive(Clone, Copy)]
pub enum AacRate {
    Hz44100,
    Hz48000,
}

impl AacRate {
    pub fn from_hz(rate: u32) -> Result<Self> {
        match rate {
            44100 => Ok(Self::Hz44100),
            48000 => Ok(Self::Hz48000),
            _ => Err("For streaming, set the mixer to 44.1 or 48 kHz and reopen preview."),
        }
    }

    pub fn config(self) -> [u8; 2] {
        match self {
            Self::Hz44100 => [0x12, 0x10],
            Self::Hz48000 => [0x11, 0x90],
        }
    }
}

struct Wire {
    start: Instant,
    socket: Transport,
    progress: Progress,
    publisher: Publisher,
}

impl Wire {
    fn local(
        socket: TcpStream,
        key: String,
        audio: Option<AacRate>,
        progress: Progress,
    ) -> Result<Self> {
        let endpoint = socket.peer_addr().map_err(|_| CONNECTION)?;
        let config = PublisherConfig::new("live".into(), key, format!("rtmp://{endpoint}/live"));
        Self::new(Transport::plain(socket)?, config, audio, false, progress)
    }
    fn new(
        socket: Transport,
        mut config: PublisherConfig,
        audio: Option<AacRate>,
        audio_only: bool,
        progress: Progress,
    ) -> Result<Self> {
        config.startup_timeout_ms = 2500;
        // A large picture can span several socket writes. Keep its remaining
        // chunks on the same deadline as the socket while video adapts.
        config.max_output_age_ms = 3000;
        let mut publisher = Publisher::new(config, 1, 0).map_err(protocol)?;
        publisher
            .declare_tracks(if audio_only {
                TrackSet::AudioOnly
            } else if audio.is_some() {
                TrackSet::AudioVideo
            } else {
                TrackSet::VideoOnly
            })
            .map_err(protocol)?;
        let mut wire = Self {
            start: Instant::now(),
            socket,
            publisher,
            progress,
        };
        wire.pump(true)?;
        if let Some(rate) = audio {
            wire.publisher
                .send_aac_config(&rate.config())
                .map_err(protocol)?;
        }
        Ok(wire)
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    // Service acknowledgement windows and deadlines even when the peer stops
    // reading. Bound both retained wire bytes and time outside the publisher.
    fn pump(&mut self, opening: bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_millis(3000);
        let mut buf = [0; 16384];
        let mut bytes = Vec::new();
        let mut offset = 0;
        loop {
            if Instant::now() >= deadline {
                return Err(SLOW);
            }
            self.progress.check()?;
            self.socket.service()?;
            self.publisher.tick(self.now()).map_err(protocol)?;
            match self.socket.read(&mut buf) {
                Ok(0) => return Err(CONNECTION),
                Ok(n) => self
                    .publisher
                    .feed(&buf[..n], self.now())
                    .map_err(protocol)?,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(_) => return Err(CONNECTION),
            }
            if offset == bytes.len() {
                self.publisher.recycle_output(bytes);
                bytes = self.publisher.take_output();
                offset = 0;
            }
            if bytes.is_empty() {
                if self.socket.flushed()
                    && self.publisher.queued_output_bytes() == 0
                    && (!opening || self.publisher.state() == PublisherState::Publishing)
                {
                    return Ok(());
                }
            } else {
                match self.socket.write(&bytes[offset..]) {
                    Ok(0) => return Err(CONNECTION),
                    Ok(n) => {
                        offset += n;
                        if offset == bytes.len()
                            && self.socket.flushed()
                            && !opening
                            && self.publisher.queued_output_bytes() == 0
                        {
                            self.publisher.recycle_output(bytes);
                            return Ok(());
                        }
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                    Err(_) => return Err(CONNECTION),
                }
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}

pub enum Packet {
    /// No B-frames. A keyframe carries its AVCDecoderConfigurationRecord.
    Picture {
        avcc: Option<Vec<u8>>,
        data: Vec<u8>,
    },
    /// One raw AAC-LC packet, with no ADTS header.
    Sound(Vec<u8>),
}

struct Ordered {
    initial_pictures: u8,
    queues: [VecDeque<(u64, Packet)>; 2],
    latest: [Option<u64>; 2],
    audio: bool,
}

impl Ordered {
    // Decide before mutating the queue so that handover still owns the
    // incoming packet as well as every unoffered AAC frame. Keep room for
    // both supported sample clocks and a delayed video callback.
    fn picture_starved(&self, ms: u64, packet: &Packet) -> bool {
        self.audio
            && match packet {
                Packet::Sound(_) => {
                    self.queues[1].len() >= 40
                        || self.latest[0].is_some_and(|last| ms.saturating_sub(last) >= 900)
                }
                Packet::Picture { .. } => {
                    self.latest[0].is_some_and(|last| ms.saturating_sub(last) >= 1000)
                }
            }
    }

    fn push(&mut self, ms: u64, packet: Packet) -> Result<()> {
        let track = usize::from(matches!(packet, Packet::Sound(_)));
        let size = match &packet {
            Packet::Picture { avcc, data } => {
                if self.latest[0].is_none() && avcc.is_none()
                    || avcc
                        .as_ref()
                        .is_some_and(|v| v.is_empty() || v.len() > 65536)
                {
                    return Err(MEDIA);
                }
                data.len()
            }
            Packet::Sound(data) if self.audio => data.len(),
            _ => return Err(MEDIA),
        };
        if size == 0 || size > (1 << 20) - 5 {
            return Err(MEDIA);
        }
        if self.latest[track].is_some_and(|last| ms <= last || ms - last >= 1000) {
            return Err(if track == 0 {
                "Stream picture stalled. Check the camera and computer load."
            } else {
                "Stream sound stalled. Check the mixer."
            });
        }
        if self.queues[track].len() >= 48 {
            return Err(if track == 0 {
                "Stream sound fell behind the video."
            } else {
                "Stream picture fell behind the sound."
            });
        }
        self.latest[track] = Some(ms);
        self.queues[track].push_back((ms, packet));
        Ok(())
    }

    // Hold the quicker encoder until its counterpart catches up. Feeding
    // delayed AAC behind a sealed video part would silently shorten the audio.
    fn pop(&mut self, flush: bool) -> Option<(u64, Packet)> {
        let index = match (self.queues[0].front(), self.queues[1].front()) {
            // Sapflow opens the first part when the second picture supplies
            // the duration of the first. Sending two audio units before then
            // loses the opening sound. Keep each track on its own timestamps.
            (Some(_), Some(_)) if self.initial_pictures < 2 => 0,
            (Some((v, _)), Some((a, _))) => usize::from(a < v),
            (None, Some((a, _)))
                if self.initial_pictures == 2 && self.latest[0].is_some_and(|v| *a <= v) =>
            {
                1
            }
            (Some(_), None) if flush || !self.audio => 0,
            (None, Some(_)) if flush => 1,
            _ => return None,
        };
        if index == 0 && self.initial_pictures < 2 {
            self.initial_pictures += 1;
        }
        self.queues[index].pop_front()
    }
}

pub struct Broadcast {
    wire: Wire,
    receiver: Option<rehearsal::Receiver>,
    progress: Progress,
    pending: Ordered,
    audio_only: bool,
    config: Option<Vec<u8>>,
}

impl Broadcast {
    pub fn open(
        destination: Destination,
        audio: Option<AacRate>,
        progress: Progress,
    ) -> Result<Self> {
        Self::open_tracks(destination, audio, false, progress)
    }

    pub fn open_tracks(
        destination: Destination,
        audio: Option<AacRate>,
        audio_only: bool,
        progress: Progress,
    ) -> Result<Self> {
        progress.check()?;
        if audio_only && (audio.is_none() || matches!(destination, Destination::Rehearsal(_))) {
            return Err(MEDIA);
        }
        let (wire, receiver) = match destination {
            Destination::Rehearsal(path) => {
                let (socket, receiver) = rehearsal::start(path, progress.clone(), audio.is_some())?;
                (
                    Wire::local(socket, "studio-check".into(), audio, progress.clone())?,
                    Some(receiver),
                )
            }
            Destination::Local(target) => {
                let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, target.port));
                let socket =
                    TcpStream::connect_timeout(&addr, TIMEOUT).map_err(|_| transport::REACH)?;
                let config =
                    PublisherConfig::new("live".into(), target.key, format!("rtmp://{addr}/live"));
                (
                    Wire::new(
                        Transport::plain(socket)?,
                        config,
                        audio,
                        audio_only,
                        progress.clone(),
                    )?,
                    None,
                )
            }
            Destination::Remote(target) => {
                let socket = target.endpoint.connect(&progress)?;
                let config =
                    PublisherConfig::new(target.endpoint.app, target.key, target.endpoint.url);
                (
                    Wire::new(socket, config, audio, audio_only, progress.clone())?,
                    None,
                )
            }
        };
        Ok(Self {
            wire,
            receiver,
            progress,
            audio_only,
            pending: Ordered {
                initial_pictures: 0,
                queues: Default::default(),
                latest: [None; 2],
                audio: audio.is_some(),
            },
            config: None,
        })
    }

    pub fn picture_starved(&self, ms: u64, packet: &Packet) -> bool {
        !self.audio_only && self.pending.picture_starved(ms, packet)
    }

    pub fn push(&mut self, ms: u64, packet: Packet) -> Result<()> {
        if self.audio_only && !matches!(packet, Packet::Sound(_)) {
            return Err(MEDIA);
        }
        self.pending.push(ms, packet)?;
        self.drain(self.audio_only)
    }

    fn drain(&mut self, flush: bool) -> Result<()> {
        while let Some((ms, packet)) = self.pending.pop(flush) {
            // RTMP timestamps wrap at 2^32 milliseconds.
            let ms = ms as u32;
            let now = self.wire.now();
            let p = &mut self.wire.publisher;
            p.tick(now).map_err(protocol)?;
            match packet {
                Packet::Picture { avcc, data } => {
                    let keyframe = avcc.is_some();
                    if let Some(new) = avcc {
                        if self.config.as_ref().is_some_and(|old| *old != new) {
                            return Err("Stream picture format changed. Check the camera.");
                        }
                        if self.config.is_none() {
                            p.send_avc_config_at(ms, &new).map_err(protocol)?;
                            self.config = Some(new);
                        }
                    }
                    p.send_avc(ms, 0, keyframe, &data).map_err(protocol)?;
                }
                Packet::Sound(data) => p.send_aac(ms, &data).map_err(protocol)?,
            }
            self.wire.pump(false)?;
            if self.receiver.is_none() {
                self.progress.set(if self.audio_only {
                    Status::AudioOnly
                } else {
                    Status::Sending
                });
            }
        }
        Ok(())
    }

    /// Retain AAC held for the next picture when deliberately shedding video.
    pub fn take_sound(&mut self) -> VecDeque<(u64, Packet)> {
        std::mem::take(&mut self.pending.queues[1])
    }

    pub fn stop_sending(mut self) -> Result<()> {
        if self.receiver.is_some() {
            return Err(MEDIA);
        }
        self.wire.publisher.cancel();
        self.wire.socket.close();
        drop(self.wire);
        self.progress.set(Status::Stopped);
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        match self.pending.latest {
            [None, Some(_)] if self.audio_only => (),
            [Some(v), a] if !self.audio_only => {
                if self.pending.audio && a.is_none_or(|a| a.abs_diff(v) > 250) {
                    return Err(
                        "Stream picture and sound ended out of sync. Check the local take.",
                    );
                }
            }
            _ => return Err(MEDIA),
        }
        self.drain(true)?;
        self.wire.publisher.finish().map_err(protocol)?;
        self.wire.pump(false)?;
        self.wire.socket.close();
        drop(self.wire);
        let done = match self.receiver {
            Some(handle) => Status::Saved(handle.join().map_err(|_| CONNECTION)??),
            None => Status::Sent,
        };
        self.progress.set(done);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
