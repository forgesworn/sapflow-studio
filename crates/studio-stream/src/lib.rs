//! Studio's bounded RTMP publisher and private Sapflow rehearsal receiver.
//! All socket, packaging and disk work runs off the input and GUI threads.
#![forbid(unsafe_code)]
mod ertmp;
mod listen;
pub use listen::{ListenState, Listener, Viewer};
mod quality;
mod receipt;
pub use receipt::Tail;
mod secondary;
pub use secondary::{Secondary, SecondarySender};
pub mod srt_hevc;
mod transport;
use transport::Transport;
pub use transport::{Endpoint, RemoteServer};
mod rehearsal;
pub use quality::{AacBitrate, LADDER, QualityRung, StreamCodec, StreamPreset, VideoBudget};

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
const FORMAT_CHANGED: &str = "Stream picture format changed. Check the camera.";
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
/// One budget for a release of the interleaver, including all its packets.
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(3);
/// Maximum time a new keyframe can cover while preserving the music clock.
pub const OPENING_HOLD: Duration = Duration::from_millis(750);

/// A private self-test creates its own matched sockets and received copy.
/// A separate server must be selected explicitly. Remote output requires TLS.
#[derive(Clone)]
pub enum Destination {
    Rehearsal(PathBuf),
    Local(LocalServer),
    Remote(RemoteServer),
}

impl Destination {
    pub fn rescue_audio(&self, audio: Option<AacRate>) -> bool {
        audio.is_some()
            && match self {
                Self::Rehearsal(_) => false,
                Self::Local(s) => s.audio_fallback,
                Self::Remote(s) => s.audio_fallback,
            }
    }

    pub fn prefers_hevc(&self) -> bool {
        match self {
            Self::Rehearsal(_) => false,
            Self::Local(s) => s.video_codec == StreamCodec::Hevc,
            Self::Remote(s) => s.video_codec == StreamCodec::Hevc,
        }
    }

    pub fn audio_bitrate(&self) -> AacBitrate {
        match self {
            Self::Rehearsal(_) => AacBitrate::Kbps320,
            Self::Local(s) => s.audio_bitrate,
            Self::Remote(s) => s.audio_bitrate,
        }
    }
}

#[derive(Clone)]
pub struct LocalServer {
    port: u16,
    key: String,
    pub audio_fallback: bool,
    pub video_codec: StreamCodec,
    pub audio_bitrate: AacBitrate,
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
            video_codec: StreamCodec::H264,
            audio_bitrate: AacBitrate::Kbps320,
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

/// AAC access units on the primary connection only. Requeued units can
/// still expire before transmission. Never use these as a playout receipt.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Delivery {
    pub reconciled: u32,
    pub unverified: u32,
    pub requeued: u64,
    pub expired: u64,
    pub outside_tail: u64,
    pub earliest_expiry_ms: Option<u64>,
    pub latest_expiry_ms: Option<u64>,
    pub report_failed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutageKind {
    AudioOnly,
    Reconnecting,
    ExpiredAudio,
}

impl OutageKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AudioOnly => "audio_only",
            Self::Reconnecting => "reconnecting",
            Self::ExpiredAudio => "expired_audio",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutageSpan {
    pub kind: OutageKind,
    pub stream_start_ms: u64,
    pub stream_end_ms: Option<u64>,
}

#[derive(Default)]
struct Activity {
    delivery: Delivery,
    reporting: usize,
    secondary: Option<Status>,
    status: Status,
    authorised_fallback: bool,
    sent: Option<Instant>,
    ending: bool,
    restore: bool,
    budget: RestoreBudget,
    recoveries: u32,
    outages: Vec<OutageSpan>,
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

/// Keep take completion separate from primary network status. A failed
/// publisher can leave the encoder running for an independent backup.
#[must_use]
pub struct DeliveryReport {
    progress: Progress,
    complete: bool,
}

impl DeliveryReport {
    pub fn complete(mut self) {
        self.complete = true;
    }
}

impl Drop for DeliveryReport {
    fn drop(&mut self) {
        let mut state = self.progress.activity();
        state.delivery.report_failed |= !self.complete;
        state.reporting -= 1;
    }
}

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
    pub fn delivery(&self) -> Delivery {
        self.activity().delivery
    }
    pub fn report_failed(&self) {
        self.activity().delivery.report_failed = true;
    }
    /// Reserve completion before spawning the sole receipt writer. A failed
    /// spawn or unwind releases the reservation with the warning set.
    pub fn begin_report(&self) -> DeliveryReport {
        self.activity().reporting += 1;
        DeliveryReport {
            progress: self.clone(),
            complete: false,
        }
    }
    pub fn report_pending(&self) -> bool {
        self.activity().reporting != 0
    }
    pub fn expire_audio(&self, ms: u64) {
        let mut state = self.activity();
        let report = &mut state.delivery;
        report.expired = report.expired.saturating_add(1);
        report.earliest_expiry_ms = Some(report.earliest_expiry_ms.map_or(ms, |old| old.min(ms)));
        report.latest_expiry_ms = Some(report.latest_expiry_ms.map_or(ms, |old| old.max(ms)));
    }
    pub fn record_outage_start(&self, kind: OutageKind, ms: u64) {
        let mut state = self.activity();
        if state
            .outages
            .last()
            .is_some_and(|o| o.stream_end_ms.is_none() && o.kind == kind)
        {
            return;
        }
        if state.outages.len() < 256 {
            state.outages.push(OutageSpan {
                kind,
                stream_start_ms: ms,
                stream_end_ms: None,
            });
        }
    }
    pub fn record_outage_end(&self, ms: u64) {
        let mut state = self.activity();
        if let Some(last) = state.outages.last_mut()
            && last.stream_end_ms.is_none()
        {
            last.stream_end_ms = Some(ms.max(last.stream_start_ms));
        }
    }
    pub fn outage_spans(&self) -> Vec<OutageSpan> {
        self.activity().outages.clone()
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
    pub fn ending(&self) -> bool {
        self.activity().ending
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
        let rescue = audio_only && state.authorised_fallback && state.status == Status::Starting;
        if state.ending
            || !(rescue
                || matches!(
                    state.status,
                    Status::Sending | Status::AudioOnly | Status::Reconnecting { .. }
                ))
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
    opening: Option<receipt::Opening>,
    tail: Tail,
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
        Self::new(
            Transport::plain(socket)?,
            config,
            audio,
            false,
            progress,
            None,
        )
    }
    fn new(
        socket: Transport,
        mut config: PublisherConfig,
        audio: Option<AacRate>,
        audio_only: bool,
        progress: Progress,
        closing: Option<Instant>,
    ) -> Result<Self> {
        if audio_only {
            socket.audio_buffer()?;
        }
        config.startup_timeout_ms = 2500;
        // A large picture can span several socket writes. Keep its remaining
        // chunks on the same deadline as the socket while video adapts.
        config.max_output_age_ms = DRAIN_TIMEOUT.as_millis() as u64;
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
            opening: audio.map(|_| receipt::Opening::new()),
            tail: Tail::default(),
            progress,
        };
        let deadline = Instant::now() + DRAIN_TIMEOUT;
        wire.pump_until(true, closing.unwrap_or(deadline).min(deadline))?;
        if let Some(opening) = &wire.opening {
            wire.tail = opening.finish();
        }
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

    fn drain_reads(&mut self, buf: &mut [u8], deadline: Instant) -> Result<bool> {
        let mut drained = false;
        for _ in 0..16 {
            match self.socket.read(buf) {
                Ok(0) => return Err(CONNECTION),
                Ok(n) => {
                    drained = true;
                    // A matched final status deliberately ends this wire.
                    // Inspect it before passing other messages to older RTMP
                    // publishers which reject notifications during media.
                    if let Some(parser) = &mut self.opening {
                        let ok = parser.feed(&buf[..n]).is_some();
                        if parser.closing(&mut self.tail) {
                            return Err(CONNECTION);
                        }
                        if !ok {
                            self.opening = None;
                        }
                    }
                    self.publisher
                        .feed(&buf[..n], self.now())
                        .map_err(protocol)?;
                    if Instant::now() >= deadline {
                        return Err(SLOW);
                    }
                    self.progress.check()?;
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    break;
                }
                Err(_) => return Err(CONNECTION),
            }
        }
        Ok(drained)
    }

    // deleteStream being accepted locally does not release the remote
    // publication. Wait for FIN or its terminal receipt, including any
    // already decrypted bytes. A timeout is a transport failure and pays
    // the usual retry delay. Only a receipt can attest media delivery.
    fn wait_for_release(&mut self, deadline: Instant) -> Result<()> {
        loop {
            if self.drain_release()? {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(SLOW);
            }
            thread::sleep(remaining.min(Duration::from_millis(2)));
        }
    }

    // An expired write deadline forbids another send or sleep. It does
    // not invalidate a receipt already queued behind TLS control records.
    // Decode only immediately available input, independently of a failed
    // RTMP publisher. Limit both work and bytes even on a busy peer.
    fn drain_release(&mut self) -> Result<bool> {
        let mut buf = [0; 16384];
        let mut remaining = 65536;
        for _ in 0..32 {
            self.progress.check()?;
            self.socket.receive_only()?;
            let limit = buf.len().min(remaining);
            match self.socket.read(&mut buf[..limit]) {
                Ok(0) => return Ok(true),
                Ok(n) => {
                    if let Some(parser) = &mut self.opening {
                        let ok = parser.feed(&buf[..n]).is_some();
                        if parser.closing(&mut self.tail) {
                            return Ok(true);
                        }
                        if !ok {
                            self.opening = None;
                        }
                    }
                    remaining -= n;
                    if remaining == 0 {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if !self.socket.read_pending() {
                        return Ok(false);
                    }
                }
                Err(_) => return Err(CONNECTION),
            }
        }
        Err(SLOW)
    }

    #[cfg(test)]
    fn pump(&mut self, opening: bool) -> Result<()> {
        self.pump_until(opening, Instant::now() + DRAIN_TIMEOUT)
    }

    fn pump_until(&mut self, opening: bool, deadline: Instant) -> Result<()> {
        let result = self.drive(opening, deadline);
        if !opening && let Err(reason) = result {
            self.harvest_failure(reason);
        }
        result
    }

    fn harvest_failure(&mut self, reason: &'static str) {
        if retryable(reason) && self.opening.is_some() && !self.tail.stopped() {
            // Harvest proof even if the final TLS write failed or never
            // flushed. Only verify_close may resolve a delivery verdict.
            let _ = self.drain_release();
        }
    }

    fn finish_publisher(&mut self) -> Result<()> {
        let result = self.publisher.finish().map_err(protocol);
        if let Err(reason) = result {
            self.harvest_failure(reason);
        }
        result
    }

    // Service acknowledgement windows and deadlines even when the peer stops
    // reading. Bound both retained wire bytes and time outside the publisher.
    fn drive(&mut self, opening: bool, deadline: Instant) -> Result<()> {
        let mut buf = [0; 16384];
        let closing = self.publisher.state() == PublisherState::Finishing;
        let mut bytes = Vec::new();
        let mut offset = 0;
        loop {
            if Instant::now() >= deadline {
                return Err(SLOW);
            }
            self.progress.check()?;
            // Keep the final buffer and its completion marker across
            // partial TLS flushes. Only the terminal reader may consume
            // the reply, even if an earlier acknowledgement is pending.
            let sealing = closing
                && offset > 0
                && offset == bytes.len()
                && self.publisher.queued_output_bytes() == 0;
            let service = if sealing {
                self.socket.service_close()
            } else {
                self.socket.service()
            };
            service?;
            // During opening, let a queued refusal explain a failed
            // write. Once admitted, give the final receipt priority over
            // any unrelated publisher control traffic.
            if !opening && self.socket.failed_write() {
                return Err(CONNECTION);
            }
            if sealing {
                if !self.socket.flushed() {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                self.publisher.recycle_output(bytes);
                return Ok(());
            }
            self.publisher.tick(self.now()).map_err(protocol)?;
            let drained_read = self.drain_reads(&mut buf, deadline)?;
            let more_read = drained_read || self.socket.read_pending();
            if offset == bytes.len() {
                self.publisher.recycle_output(bytes);
                bytes = self.publisher.take_output();
                offset = 0;
            }
            if bytes.is_empty() {
                if !more_read
                    && self.socket.flushed()
                    && self.publisher.queued_output_bytes() == 0
                    && (!opening || self.publisher.state() == PublisherState::Publishing)
                {
                    return Ok(());
                }
            } else {
                match self.socket.write(&bytes[offset..]) {
                    Ok(0) => {
                        return Err(CONNECTION);
                    }
                    Ok(n) => {
                        offset += n;
                        if (closing || !more_read)
                            && offset == bytes.len()
                            && self.socket.flushed()
                            && !opening
                            && self.publisher.queued_output_bytes() == 0
                        {
                            self.publisher.recycle_output(bytes);
                            return Ok(());
                        }
                        continue;
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => {
                        return Err(CONNECTION);
                    }
                }
            }
            if more_read {
                continue;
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
    /// Enhanced RTMP HEVC (`hvc1`) picture. A keyframe carries its hvcC.
    HevcPicture {
        hvcc: Option<Vec<u8>>,
        data: Vec<u8>,
    },
    /// One raw AAC-LC packet, with no ADTS header.
    Sound(Vec<u8>),
}

impl Packet {
    pub fn is_video(&self) -> bool {
        matches!(self, Self::Picture { .. } | Self::HevcPicture { .. })
    }

    pub fn is_hevc(&self) -> bool {
        matches!(self, Self::HevcPicture { .. })
    }

    pub fn video_config(&self) -> Option<&[u8]> {
        match self {
            Self::Picture { avcc, .. } => avcc.as_deref(),
            Self::HevcPicture { hvcc, .. } => hvcc.as_deref(),
            Self::Sound(_) => None,
        }
    }

    pub fn video_data(&self) -> Option<&[u8]> {
        match self {
            Self::Picture { data, .. } | Self::HevcPicture { data, .. } => Some(data.as_slice()),
            Self::Sound(_) => None,
        }
    }

    pub fn is_keyframe(&self) -> bool {
        self.video_config().is_some()
    }
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum WireKind {
    Standard(Wire),
    Enhanced(Box<ertmp::ErtmpWire>),
}

#[cfg(test)]
impl std::ops::Deref for WireKind {
    type Target = Wire;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Standard(w) => w,
            Self::Enhanced(_) => panic!("expected standard wire in legacy unit test"),
        }
    }
}

#[cfg(test)]
impl std::ops::DerefMut for WireKind {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Standard(w) => w,
            Self::Enhanced(_) => panic!("expected standard wire in legacy unit test"),
        }
    }
}

impl WireKind {
    fn codec(&self) -> StreamCodec {
        match self {
            Self::Standard(_) => StreamCodec::H264,
            Self::Enhanced(_) => StreamCodec::Hevc,
        }
    }
    fn socket_writes(&self) -> u64 {
        match self {
            Self::Standard(w) => w.socket.writes,
            Self::Enhanced(w) => w.socket_writes(),
        }
    }
    fn pump_until(&mut self, opening: bool, deadline: Instant) -> Result<()> {
        match self {
            Self::Standard(w) => w.pump_until(opening, deadline),
            Self::Enhanced(w) => w.pump_until(deadline),
        }
    }
    fn harvest_failure(&mut self, reason: &'static str) {
        if let Self::Standard(w) = self {
            w.harvest_failure(reason);
        }
    }
    fn finish_publisher(&mut self) -> Result<()> {
        match self {
            Self::Standard(w) => w.finish_publisher(),
            Self::Enhanced(w) => w.finish(),
        }
    }
    fn wait_for_release(&mut self, deadline: Instant) -> Result<()> {
        match self {
            Self::Standard(w) => w.wait_for_release(deadline),
            Self::Enhanced(w) => w.wait_for_release(deadline),
        }
    }
    fn verify_close(&mut self, close: Result<()>, deadline: Instant) -> Result<()> {
        match self {
            Self::Standard(w) => w.verify_close(close, deadline),
            Self::Enhanced(w) => w.verify_close(close, deadline),
        }
    }
    fn cancel_and_close(&mut self) {
        match self {
            Self::Standard(w) => {
                w.publisher.cancel();
                w.socket.close();
            }
            Self::Enhanced(w) => w.socket_close(),
        }
    }
    fn socket_close(&mut self) {
        match self {
            Self::Standard(w) => w.socket.close(),
            Self::Enhanced(w) => w.socket_close(),
        }
    }
    fn tail(&self) -> &Tail {
        match self {
            Self::Standard(w) => &w.tail,
            Self::Enhanced(w) => &w.tail,
        }
    }
    fn take_tail(&mut self) -> Tail {
        match self {
            Self::Standard(w) => std::mem::take(&mut w.tail),
            Self::Enhanced(w) => std::mem::take(&mut w.tail),
        }
    }
    fn remember_sound(&mut self, ms: u64, data: Vec<u8>) {
        match self {
            Self::Standard(w) => w.tail.remember(ms, data),
            Self::Enhanced(w) => w.tail.remember(ms, data),
        }
    }
}

struct Ordered {
    initial_pictures: u8,
    opening_backlog: usize,
    queues: [VecDeque<(u64, Packet)>; 2],
    latest: [Option<u64>; 2],
    audio: bool,
}

const TRACK_LIMIT: usize = 48;

impl Ordered {
    // SFMovie can release two seconds of AAC before the first pair of
    // encoder callbacks. Keep that allowance only until the pictures
    // catch up. Neither a stalled camera nor later bursts can renew it.
    fn opening_audio(&self) -> bool {
        self.initial_pictures as usize + self.queues[0].len() < 2 || self.opening_backlog > 0
    }

    fn retain_unwritten(&mut self, ms: u64, packet: Packet, accepted: bool) {
        if !accepted && matches!(packet, Packet::Sound(_)) {
            self.queues[1].push_front((ms, packet));
        }
    }

    // The first IDR is decoded at zero to admit leading music. Use the
    // same absolute clock as picture_clock, even if AAC starts after zero.
    // Also bound the gap to the second picture on the actual wire clock.
    fn late_opening(&self, ms: u64, packet: &Packet) -> bool {
        if !self.audio || !packet.is_video() {
            return false;
        }
        match self.initial_pictures as usize + self.queues[0].len() {
            0 => Duration::from_millis(ms) > OPENING_HOLD,
            1 => ms >= 1000,
            _ => false,
        }
    }

    // Decide before mutating the queue so that handover still owns the
    // incoming packet as well as every unoffered AAC frame.
    fn picture_starved(&self, ms: u64, packet: &Packet) -> bool {
        if !self.audio {
            return false;
        }
        if self.late_opening(ms, packet) {
            return true;
        }
        match packet {
            Packet::Sound(_) if self.opening_audio() => {
                self.queues[1].len() >= 104
                    || self.queues[1]
                        .front()
                        .is_some_and(|(first, _)| ms.saturating_sub(*first) >= 2300)
            }
            Packet::Sound(_) => {
                self.queues[1].len() >= 40
                    || self.latest[0].is_some_and(|last| ms.saturating_sub(last) >= 900)
            }
            Packet::Picture { .. } | Packet::HevcPicture { .. } => {
                // A delayed first AAC can release just two pictures.
                // Switch to the sound path before a fast camera fills
                // the remaining queue and aborts the whole stream.
                self.queues[0].len() >= TRACK_LIMIT
                    || self.latest[0].is_some_and(|last| ms <= last || ms - last >= 1000)
            }
        }
    }

    #[cfg(test)]
    fn push(&mut self, ms: u64, packet: Packet) -> Result<()> {
        self.enqueue(ms, packet, false)
    }
    fn enqueue(&mut self, ms: u64, packet: Packet, flushing: bool) -> Result<()> {
        let track = usize::from(matches!(packet, Packet::Sound(_)));
        let size = match &packet {
            Packet::Picture { avcc: cfg, data } | Packet::HevcPicture { hvcc: cfg, data } => {
                if self.latest[0].is_none() && cfg.is_none()
                    || cfg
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
        if self.late_opening(ms, &packet) {
            return Err("Opening picture too late for the sound. Check the local master.");
        }
        if self.latest[track].is_some_and(|last| ms <= last || ms - last >= 1000) {
            return Err(if track == 0 {
                "Stream picture stalled. Check the camera and computer load."
            } else {
                "Stream sound stalled. Check the mixer."
            });
        }
        // The extra slots are for the native encoder's bounded AAC
        // packets only. Leave eight slots between handover and refusal.
        let limit = if track == 1 && size <= 8192 && (self.opening_audio() || flushing) {
            // With fallback disabled the full allowance can still be
            // occupied at Stop. Reserve exactly one final drain trigger.
            112 + usize::from(flushing)
        } else {
            TRACK_LIMIT
        };
        if self.queues[track].len() >= limit {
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
            if self.initial_pictures == 2 && self.queues[1].len() >= 40 {
                self.opening_backlog = self.queues[1].len();
            }
        }
        let item = self.queues[index].pop_front();
        // Even at 44.1 kHz the next sound is then within the usual
        // 900 ms skew budget (38 * 1024 / 44100 seconds).
        // At the latest, restore the normal limit when the last
        // opening packet leaves, even if new music replaced it.
        if index == 1 && self.opening_backlog > 0 {
            if self.queues[1].len() < 38 {
                self.opening_backlog = 0;
            } else {
                self.opening_backlog -= 1;
            }
        }
        item
    }
}

// A late opening IDR must admit all earlier sound without showing a
// future scene too soon. Anchor its decode time at zero, then use FLV's
// composition offset to retain the actual presentation time. Never
// re-anchor a subsequent keyframe or a wrapped 32-bit timestamp.
fn picture_clock(ms: u32, first: bool, audio: bool) -> (u32, i32) {
    if first && audio && Duration::from_millis(ms.into()) <= OPENING_HOLD {
        (0, ms as i32)
    } else {
        (ms, 0)
    }
}

pub struct Broadcast {
    wire: WireKind,
    receiver: Option<rehearsal::Receiver>,
    progress: Progress,
    pending: Ordered,
    audio_only: bool,
    config: Option<Vec<u8>>,
    picture_ended: bool,
}

impl Broadcast {
    pub fn negotiated_codec(&self) -> StreamCodec {
        self.wire.codec()
    }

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
        Self::open_tracks_until(destination, audio, audio_only, progress, None)
    }

    /// Carry the original EOF deadline through DNS, TLS and RTMP admission.
    pub fn open_tracks_until(
        destination: Destination,
        audio: Option<AacRate>,
        audio_only: bool,
        progress: Progress,
        closing: Option<Instant>,
    ) -> Result<Self> {
        progress.check()?;
        if closing.is_some_and(|d| Instant::now() >= d) {
            return Err(SLOW);
        }
        progress.activity().authorised_fallback = false;
        if audio_only && (audio.is_none() || matches!(destination, Destination::Rehearsal(_))) {
            return Err(MEDIA);
        }
        let fallback = destination.rescue_audio(audio);
        let (wire, receiver) = match destination {
            Destination::Rehearsal(path) => {
                let (socket, receiver) = rehearsal::start(path, progress.clone(), audio.is_some())?;
                (
                    WireKind::Standard(Wire::local(
                        socket,
                        "studio-check".into(),
                        audio,
                        progress.clone(),
                    )?),
                    Some(receiver),
                )
            }
            Destination::Local(target) => {
                let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, target.port));
                let tcp = || {
                    TcpStream::connect_timeout(
                        &addr,
                        closing.map_or(TIMEOUT, |d| {
                            TIMEOUT.min(d.saturating_duration_since(Instant::now()))
                        }),
                    )
                    .map_err(|_| transport::REACH)
                };
                let url = format!("rtmp://{addr}/live");
                let hevc = if !audio_only && target.video_codec == StreamCodec::Hevc {
                    let socket = Transport::plain(tcp()?)?;
                    match ertmp::open(
                        socket,
                        "live".into(),
                        target.key.clone(),
                        url.clone(),
                        audio,
                        progress.clone(),
                        closing,
                    )? {
                        ertmp::ErtmpOpen::Ready(w) => Some(w),
                        ertmp::ErtmpOpen::FallbackH264 => None,
                    }
                } else {
                    None
                };
                let wire = match hevc {
                    Some(w) => WireKind::Enhanced(w),
                    None => {
                        let config = PublisherConfig::new("live".into(), target.key, url);
                        WireKind::Standard(Wire::new(
                            Transport::plain(tcp()?)?,
                            config,
                            audio,
                            audio_only,
                            progress.clone(),
                            closing,
                        )?)
                    }
                };
                (wire, None)
            }
            Destination::Remote(target) => {
                let hevc = if !audio_only && target.video_codec == StreamCodec::Hevc {
                    let socket = target.endpoint.connect(&progress, closing)?;
                    match ertmp::open(
                        socket,
                        target.endpoint.app.clone(),
                        target.key.clone(),
                        target.endpoint.url.clone(),
                        audio,
                        progress.clone(),
                        closing,
                    )? {
                        ertmp::ErtmpOpen::Ready(w) => Some(w),
                        ertmp::ErtmpOpen::FallbackH264 => None,
                    }
                } else {
                    None
                };
                let wire = match hevc {
                    Some(w) => WireKind::Enhanced(w),
                    None => {
                        let socket = target.endpoint.connect(&progress, closing)?;
                        let config = PublisherConfig::new(
                            target.endpoint.app,
                            target.key,
                            target.endpoint.url,
                        );
                        WireKind::Standard(Wire::new(
                            socket,
                            config,
                            audio,
                            audio_only,
                            progress.clone(),
                            closing,
                        )?)
                    }
                };
                (wire, None)
            }
        };
        // Wire has received Publish.Start, but we only advertise Sending
        // after a media write. Opted-in sound may escape a stalled encoder
        // or retry a direct audio-only opener's first failed AAC write.
        // A refused or unfinished open never reaches this point.
        progress.activity().authorised_fallback = fallback;
        Ok(Self {
            wire,
            receiver,
            progress,
            audio_only,
            pending: Ordered {
                initial_pictures: 0,
                opening_backlog: 0,
                queues: Default::default(),
                latest: [None; 2],
                audio: audio.is_some(),
            },
            config: None,
            picture_ended: false,
        })
    }

    /// The receiver cannot seal an opening picture without a second
    /// timestamp. Short takes can end before either camera frame arrives.
    pub fn unstarted_music(&self) -> bool {
        !self.audio_only
            && !self.pending.queues[1].is_empty()
            && self.pending.initial_pictures as usize + self.pending.queues[0].len() < 2
    }

    pub fn picture_starved(&self, ms: u64, packet: &Packet) -> bool {
        !self.audio_only && self.pending.picture_starved(ms, packet)
    }

    fn active_config(&self) -> Option<&[u8]> {
        self.config.as_deref().or_else(|| {
            self.pending.queues[0]
                .iter()
                .find_map(|(_, packet)| packet.video_config())
        })
    }

    /// True when a valid keyframe carries an AVCDecoderConfigurationRecord
    /// or HEVCDecoderConfigurationRecord differing from the active config.
    pub fn picture_config_changed(&self, packet: &Packet) -> bool {
        !self.audio_only
            && match (packet.video_config(), packet.video_data()) {
                (Some(new), Some(data)) => {
                    !new.is_empty()
                        && new.len() <= 65536
                        && !data.is_empty()
                        && data.len() <= (1 << 20) - 5
                        && self.active_config().is_some_and(|old| old != new)
                }
                _ => false,
            }
    }

    /// Normal Stop can coincide with a format change, a frozen camera or
    /// the final AAC encoder burst. Once the picture is unusable, never let
    /// a late reference frame back in. Keep the authorised socket and flush
    /// all sound on its original timestamps, then report the picture fault.
    pub fn push_closing(&mut self, ms: u64, packet: Packet, deadline: Instant) -> Result<()> {
        if !self.picture_ended
            && !self.audio_only
            && self.pending.audio
            && (self.picture_starved(ms, &packet) || self.picture_config_changed(&packet))
        {
            self.picture_ended = true;
            self.pending.queues[0].clear();
            // For an AAC-triggered drain, push_until must first take
            // ownership. A failed wire must leave it in take_sound().
            if packet.is_video() {
                return self.drain(true, deadline.min(Instant::now() + DRAIN_TIMEOUT));
            }
        }
        if self.picture_ended && packet.is_video() {
            return Ok(());
        }
        self.push_until(ms, packet, deadline)
    }

    pub fn push(&mut self, ms: u64, packet: Packet) -> Result<()> {
        self.push_until(ms, packet, Instant::now() + DRAIN_TIMEOUT)
    }

    /// A reconnect can release several held samples without going back to
    /// the producer queue. Share their deadline, keeping every unwritten
    /// access unit available to take_sound on timeout.
    pub fn push_until(&mut self, ms: u64, packet: Packet, deadline: Instant) -> Result<()> {
        if self.audio_only && packet.is_video() {
            return Err(MEDIA);
        }
        if self.picture_config_changed(&packet) {
            return Err(FORMAT_CHANGED);
        }
        // The opening allowance may have expired with up to 103
        // replacement units still held. Admit the last bounded AAC
        // before flushing so a failed write leaves it recoverable.
        self.pending.enqueue(ms, packet, self.picture_ended)?;
        self.drain(
            self.audio_only || self.picture_ended,
            deadline.min(Instant::now() + DRAIN_TIMEOUT),
        )
    }

    fn drain(&mut self, flush: bool, deadline: Instant) -> Result<()> {
        while let Some((ms, packet)) = self.pending.pop(flush) {
            // A rustls buffer accepting plaintext is not a TCP write.
            let before = self.wire.socket_writes();
            let result = match self.queue_packet(ms as u32, &packet, deadline) {
                Ok(()) => self.wire.pump_until(false, deadline),
                Err(reason) => {
                    // The batch deadline can expire between two packets.
                    // No pump ran, but the peer can already have replied.
                    self.wire.harvest_failure(reason);
                    Err(reason)
                }
            };
            let accepted = self.wire.socket_writes() != before;
            if result.is_err() && !accepted {
                self.pending.retain_unwritten(ms, packet, accepted);
            } else if let Packet::Sound(data) = packet {
                self.wire.remember_sound(ms, data);
            }
            result?;
            if self.receiver.is_none()
                && (self.audio_only || !self.pending.audio || self.pending.initial_pictures >= 2)
            {
                self.progress.set(if self.audio_only {
                    Status::AudioOnly
                } else {
                    Status::Sending
                });
            }
        }
        Ok(())
    }

    // A read or service error can precede the first write. Keep ownership
    // until then. Even a partial successful write makes delivery ambiguous.
    fn queue_packet(&mut self, ms: u32, packet: &Packet, deadline: Instant) -> Result<()> {
        if Instant::now() >= deadline {
            return Err(SLOW);
        }
        let need_cfg = self.config.is_none();
        let audio = self.pending.audio;
        match (&mut self.wire, packet) {
            (WireKind::Standard(w), Packet::Picture { avcc, data }) => {
                let now = w.now();
                w.publisher.tick(now).map_err(protocol)?;
                let (dts, composition) = picture_clock(ms, need_cfg, audio);
                if let Some(new) = avcc {
                    if self.config.as_ref().is_some_and(|old| old != new) {
                        return Err(FORMAT_CHANGED);
                    }
                    if self.config.is_none() {
                        w.publisher.send_avc_config_at(dts, new).map_err(protocol)?;
                        self.config = Some(new.clone());
                    }
                }
                w.publisher
                    .send_avc(dts, composition, avcc.is_some(), data)
                    .map_err(protocol)?;
            }
            (WireKind::Enhanced(w), Packet::HevcPicture { hvcc, data }) => {
                let (dts, composition) = picture_clock(ms, need_cfg, audio);
                if let Some(new) = hvcc {
                    if self.config.as_ref().is_some_and(|old| old != new) {
                        return Err(FORMAT_CHANGED);
                    }
                    if self.config.is_none() {
                        w.send_hevc_config_at(dts, new)?;
                        self.config = Some(new.clone());
                    }
                }
                w.send_hevc(dts, composition, hvcc.is_some(), data)?;
            }
            (WireKind::Standard(w), Packet::Sound(data)) => {
                let now = w.now();
                w.publisher.tick(now).map_err(protocol)?;
                w.publisher.send_aac(ms, data).map_err(protocol)?;
            }
            (WireKind::Enhanced(w), Packet::Sound(data)) => {
                w.send_aac(ms, data)?;
            }
            _ => return Err(MEDIA),
        }
        Ok(())
    }

    pub fn take_tail(&mut self) -> Tail {
        self.wire.take_tail()
    }

    /// Empty recovery data can mean either delivery or no evidence.
    /// A clean release from a legacy peer remains valid unless a
    /// receiver receipt explicitly contradicts it.
    pub fn previous_delivered(&self, previous: &Tail, released: bool) -> bool {
        previous.attempted
            && previous
                .missing(self.wire.tail())
                .map_or_else(|| previous.terminal().unwrap_or(released), |n| n == 0)
    }

    pub fn missing_sound(&self, previous: Tail) -> VecDeque<(u64, Packet)> {
        previous.reconcile(self.wire.tail(), &self.progress)
    }

    /// Last AAC timestamp on the current connection's media clock.
    pub fn latest_sound(&self) -> Option<u64> {
        self.pending.latest[1]
    }

    /// Retain AAC held for the next picture when deliberately shedding video.
    pub fn take_sound(&mut self) -> VecDeque<(u64, Packet)> {
        std::mem::take(&mut self.pending.queues[1])
    }

    /// End a deliberate track change. The caller already holds the
    /// pending music. Never let queued pictures delay its next connection.
    pub fn handover(&mut self) -> Result<()> {
        self.handover_until(None)
    }

    pub fn handover_until(&mut self, closing: Option<Instant>) -> Result<()> {
        if self.receiver.is_some() || !self.pending.queues[1].is_empty() {
            return Err(MEDIA);
        }
        // Writing deleteStream competes with the closing receipt for
        // one budget. A full send buffer must not cost a media timeout.
        let deadline = Instant::now() + Duration::from_millis(450);
        let deadline = deadline.min(closing.unwrap_or(deadline));
        self.wire.finish_publisher()?;
        let release = self
            .wire
            .pump_until(false, deadline)
            .and_then(|()| self.wire.wait_for_release(deadline));
        self.wire.socket_close();
        release
    }

    pub fn stop_sending(mut self) -> Result<()> {
        if self.receiver.is_some() {
            return Err(MEDIA);
        }
        self.wire.cancel_and_close();
        drop(self.wire);
        self.progress.set(Status::Stopped);
        Ok(())
    }

    /// A restore can complete its handshake after the very last AAC
    /// unit was sent on the previous connection. Close that unused
    /// publication, requiring the peer to release it before reporting Sent.
    pub fn finish_unused_restore(
        mut self,
        delivered: bool,
        closing: Option<Instant>,
    ) -> Result<()> {
        if self.receiver.is_some()
            || self.pending.latest != [None, None]
            || !matches!(self.progress.read(), Status::Reconnecting { .. })
        {
            return Err(MEDIA);
        }
        self.handover_until(closing)?;
        if !delivered {
            return Err("Last sound delivery unconfirmed. Check the local take.");
        }
        self.progress.set(Status::Sent);
        Ok(())
    }

    pub fn finish(self) -> Result<()> {
        self.finish_until(Instant::now() + DRAIN_TIMEOUT * 2)
    }

    pub fn finish_until(mut self, until: Instant) -> Result<()> {
        let sync = self.close_media(until)?;
        drop(self.wire);
        let done = match self.receiver {
            Some(handle) => Status::Saved(rehearsal::saved(
                handle,
                until.min(Instant::now() + DRAIN_TIMEOUT),
            )?),
            None => Status::Sent,
        };
        Self::verify_sync(sync)?;
        self.progress.set(done);
        Ok(())
    }

    /// A failed write at EOF still owns the interleaver and receiver
    /// evidence. The caller may recover those once, then drop this wire.
    pub fn finish_live(&mut self, until: Instant) -> Result<()> {
        if self.receiver.is_some() {
            return Err(MEDIA);
        }
        Self::verify_sync(self.close_media(until)?)?;
        self.progress.set(Status::Sent);
        Ok(())
    }

    fn close_media(&mut self, until: Instant) -> Result<bool> {
        // The camera can stop before the microphone. Finish the accepted
        // AAC tail and the RTMP stream before reporting the sync fault.
        if self.unstarted_music() {
            return Err(MEDIA);
        }
        let out_of_sync = match self.pending.latest {
            [None, Some(_)] if self.audio_only => false,
            [Some(v), a] if !self.audio_only => {
                self.pending.audio && a.is_none_or(|a| a.abs_diff(v) > 250)
            }
            _ => return Err(MEDIA),
        };
        let deadline = until.min(Instant::now() + DRAIN_TIMEOUT);
        self.drain(true, deadline)?;
        self.wire.finish_publisher()?;
        let close = self.wire.pump_until(false, deadline);
        self.wire.verify_close(close, deadline)?;
        self.wire.socket_close();
        Ok(!out_of_sync && !self.picture_ended)
    }

    fn verify_sync(in_sync: bool) -> Result<()> {
        if !in_sync {
            return Err("Stream picture and sound ended out of sync. Check the local take.");
        }
        Ok(())
    }
}

impl Wire {
    fn verify_close(&mut self, close: Result<()>, deadline: Instant) -> Result<()> {
        if close.is_ok() && self.tail.terminal().is_none() && self.opening.is_some() {
            self.drain_release()?;
        }
        if self.tail.terminal().is_some() {
            // A final socket write can succeed even when the receiver
            // loses the last AAC packet. Preserve the original deadline
            // and any early terminal notice read while finishing.
            if close.is_ok() && self.tail.waiting_for_close() {
                self.wait_for_release(deadline)?;
            }
            if self.tail.terminal() != Some(true) {
                return Err(close.err().unwrap_or(CONNECTION));
            }
            if let Err(error) = close
                && !retryable(error)
            {
                return Err(error);
            }
        } else {
            close?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
