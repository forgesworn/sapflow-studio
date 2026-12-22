use std::sync::{
    Arc,
    atomic::{
        AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{AcqRel, Acquire, Relaxed, Release},
    },
};
use std::{
    sync::mpsc::{self, SyncSender},
    thread,
    time::{Duration, Instant},
};
use studio_stream::{
    AacBitrate, AacRate, Broadcast, Destination, OutageKind, Packet, Progress, StreamCodec,
    StreamPreset, VideoBudget,
};

#[cfg(target_os = "macos")]
use std::{ffi::c_void, slice};
pub use studio_stream::{Endpoint, LocalServer, RemoteServer, Status as StreamStatus};

mod recovery;

pub enum Stream {
    Rehearsal,
    Server(LocalServer),
    Remote(RemoteServer),
}

impl Stream {
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn destination(self, dir: &std::path::Path) -> Destination {
        match self {
            Stream::Rehearsal => Destination::Rehearsal(dir.join("Stream.mp4")),
            Stream::Server(server) => Destination::Local(server),
            Stream::Remote(server) => Destination::Remote(server),
        }
    }

    pub(crate) fn destination_with_config(
        self,
        dir: &std::path::Path,
        config: &crate::RecordConfig,
    ) -> Destination {
        let hevc = config.stream_codec_pref() == StreamCodec::Hevc;
        let audio = config.audio_bitrate_pref();
        match self {
            Stream::Rehearsal => Destination::Rehearsal(dir.join("Stream.mp4")),
            Stream::Server(mut server) => {
                if hevc {
                    server.video_codec = StreamCodec::Hevc;
                }
                if audio == AacBitrate::Kbps192 {
                    server.audio_bitrate = AacBitrate::Kbps192;
                }
                Destination::Local(server)
            }
            Stream::Remote(mut server) => {
                if hevc {
                    server.video_codec = StreamCodec::Hevc;
                }
                if audio == AacBitrate::Kbps192 {
                    server.audio_bitrate = AacBitrate::Kbps192;
                }
                Destination::Remote(server)
            }
        }
    }
}

enum Message {
    Sample(Instant, u64, usize, Packet),
    End,
}

// A full picture budget must still leave space for setup (2.5 s for
// transport and 3 s for RTMP), a congested drain (3 s), and encoder
// jitter. 448 AAC slots hold 9.55 s at 48 kHz. The byte limits still
// apply across both tracks. One additional slot is reserved for End.
const PICTURE_LIMIT: usize = 124;
const MEDIA_SLOTS: usize = PICTURE_LIMIT + 448;
const QUEUE_BYTES: usize = 4 << 20;
const PICTURE_BYTES: usize = 3 << 20;
// Ordered reserves the five FLV header bytes in every media packet.
const MAX_PACKET_BYTES: usize = (1 << 20) - 5;
const MAX_CONFIG_BYTES: usize = 65536;
const INVALID_PICTURE: &str = "Stream picture exceeds the encoder limits.";
#[cfg(target_os = "macos")]
const LOST_PICTURE: &str = "Stream encoder lost a picture. Check video input and computer load.";
const FULL: &str = "Stream fell behind. Check the receiver.";
#[cfg(target_os = "macos")]
const AUDIO_FULL: &str = "Stream audio queue filled. Check the computer load.";

// A lost reference both closes admission and requests sound-only delivery.
// The publisher can retire an entire GOP between the producer checking the
// gate and reporting a loss. A ticket from that GOP must not close the next.
#[derive(Default)]
struct PictureGate(AtomicU64);

impl PictureGate {
    const CLOSED: u64 = 1;
    const SHED: u64 = 2;

    fn ticket(&self) -> Option<u64> {
        let state = self.0.load(Acquire);
        (state & Self::CLOSED == 0).then_some(state)
    }

    fn shed(&self, ticket: Option<u64>) {
        if let Some(open) = ticket {
            let _ =
                self.0
                    .compare_exchange(open, open | Self::CLOSED | Self::SHED, AcqRel, Acquire);
        }
    }

    fn lost(&self) -> bool {
        self.0.load(Acquire) & Self::SHED != 0
    }

    fn take_loss(&self) -> bool {
        self.0.fetch_and(!Self::SHED, AcqRel) & Self::SHED != 0
    }

    // Only the network worker advances the generation. Reset both flags in
    // the same transition so a new loss cannot be cleared after reopening.
    fn reset(&self, closed: bool) {
        self.0
            .fetch_update(AcqRel, Acquire, |old| {
                let next = (old | Self::CLOSED | Self::SHED).wrapping_add(1);
                Some(next | u64::from(closed))
            })
            .unwrap();
    }
}

#[test]
fn a_retired_gop_cannot_shed_the_new_opening_or_clear_its_loss() {
    let gate = PictureGate::default();
    let old = gate.ticket();
    assert!(old.is_some());
    gate.reset(true);
    let closed = gate.ticket();
    assert!(closed.is_none());
    gate.reset(false);
    let fresh = gate.ticket();
    assert_ne!(old, fresh);
    gate.shed(old);
    gate.shed(closed);
    assert_eq!(gate.ticket(), fresh);
    assert!(!gate.lost());
    gate.shed(fresh);
    gate.shed(old);
    assert!(gate.ticket().is_none() && gate.lost());
    assert!(gate.take_loss());
    assert!(gate.ticket().is_none() && !gate.take_loss());
    gate.reset(false);
    gate.shed(fresh);
    assert!(gate.ticket().is_some() && !gate.lost());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StreamMeta {
    pub capture: crate::VideoProfile,
    pub archive_codec: crate::ArchiveCodec,
    pub stream_profile: crate::VideoProfile,
    pub stream_preset: StreamPreset,
    pub requested_codec: StreamCodec,
    pub audio_bitrate: AacBitrate,
    pub audio_channels: u16,
}

#[derive(Default)]
struct Queue {
    progress: Progress,
    samples: AtomicUsize,
    pictures: AtomicUsize,
    picture_bytes: AtomicUsize,
    gate: PictureGate,
    sent: AtomicU64,
    keyframe: AtomicBool,
    rescue_audio: bool,
    negotiated_codec: AtomicU32,
    force_h264: AtomicBool,
    lowest_bitrate_bps: AtomicU32,
    meta: Option<StreamMeta>,
    encoded: std::sync::OnceLock<EncodedAudio>,
    sealed: std::sync::OnceLock<()>,
    ended: AtomicBool,
    ended_at: std::sync::OnceLock<Instant>,
    abandoned: AtomicBool,
    bytes: AtomicUsize,
}
impl Queue {
    fn consumed(&self, bytes: usize, packet: &Packet) {
        if packet.is_video() {
            self.pictures.fetch_sub(1, Relaxed);
            self.picture_bytes.fetch_sub(bytes, Relaxed);
        }
        self.bytes.fetch_sub(bytes, Relaxed);
        self.samples.fetch_sub(1, Relaxed);
    }
}
pub(crate) struct Owner {
    secondary: Option<studio_stream::SecondarySender>,
    tx: SyncSender<Message>,
    queue: Arc<Queue>,
    video: VideoBudget,
    newest: u64,
    rate: Arc<AtomicU32>,
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn publisher(
    dest: Destination,
    dir: &std::path::Path,
    audio: Option<AacRate>,
) -> (Progress, Arc<AtomicU32>, Option<Owner>) {
    publisher_with_meta(dest, dir, audio, None)
}

pub(crate) fn publisher_with_meta(
    mut dest: Destination,
    dir: &std::path::Path,
    audio: Option<AacRate>,
    meta: Option<StreamMeta>,
) -> (Progress, Arc<AtomicU32>, Option<Owner>) {
    let (tx, rx) = mpsc::sync_channel(MEDIA_SLOTS + 1);
    let external = !matches!(dest, Destination::Rehearsal(_));
    let video = match meta {
        Some(m) if external => VideoBudget::for_preset(
            m.stream_preset,
            m.stream_profile.width,
            m.stream_profile.height,
            m.stream_profile.fps().round().max(1.0) as u32,
        ),
        _ => VideoBudget::default(),
    };
    let initial_target = video.target();
    let queue = Arc::new(Queue {
        rescue_audio: dest.rescue_audio(audio),
        lowest_bitrate_bps: AtomicU32::new(initial_target),
        meta,
        ..Queue::default()
    });
    let rate = Arc::new(AtomicU32::new(initial_target));
    let progress = queue.progress.clone();
    let secondary = match &mut dest {
        Destination::Rehearsal(_) => None,
        Destination::Local(server) => server.secondary.take(),
        Destination::Remote(server) => server.secondary.take(),
    }
    .zip(audio)
    .and_then(|(config, rate)| config.start(rate, progress.clone()).ok());
    let owner = Owner {
        secondary,
        tx,
        video,
        newest: 0,
        queue: queue.clone(),
        rate: rate.clone(),
    };
    let report = audio
        .filter(|_| owner.reports_audio() || (external && meta.is_some()))
        .map(|rate| (dir.to_owned(), rate, progress.begin_report()));
    let indicator = progress.clone();
    let work = thread::Builder::new()
        .name("Studio publisher".into())
        .spawn(move || {
            let run = || recovery::publish(dest, audio, &indicator, &queue, rx);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
                Ok(Ok(())) => (),
                Ok(Err(reason)) => indicator.fail(reason),
                Err(_) => indicator.fail("Stream worker stopped unexpectedly."),
            }
            if let Some((dir, rate, pending)) = report {
                // The primary may have failed long before the backup
                // stopped. Only the encoder owner can seal the digest.
                // No sockets, receiver or progress lock are held here.
                queue.sealed.wait();
                let needed = queue.encoded.get().is_some()
                    || (external && queue.meta.is_some())
                    || indicator.recoveries() > 0
                    || indicator.delivery() != Default::default()
                    || matches!(indicator.read(), StreamStatus::Failed(_));
                if !needed || save_delivery(&dir, rate, &indicator, &queue).is_ok() {
                    pending.complete();
                }
            }
        });
    if work.is_err() {
        progress.fail("Cannot start the stream worker.");
        return (progress, rate, None);
    }
    (progress, rate, Some(owner))
}

// No PCM or per-packet trace is retained. A private editor can compare
// ordered receiver access units with the encoder independently of RTMP.
struct EncodedAudio {
    digest: [u8; 32],
    units: u64,
    first: u64,
    frames: u64,
    leading: u64,
    trailing: u64,
}

impl EncodedAudio {
    #[cfg(any(test, target_os = "macos"))]
    fn checked(
        digest: [u8; 32],
        units: u64,
        first: i64,
        frames: i64,
        leading: i64,
        trailing: i64,
    ) -> Option<Self> {
        if first < 0
            || frames <= 0
            || !(0..2048).contains(&leading)
            || !(0..1024).contains(&trailing)
            || units.checked_mul(1024)? != (frames as u64) + leading as u64 + trailing as u64
        {
            return None;
        }
        Some(Self {
            digest,
            units,
            first: first as u64,
            frames: frames as u64,
            leading: leading as u64,
            trailing: trailing as u64,
        })
    }
}

fn scan_take_parts(
    dir: &std::path::Path,
) -> (Vec<String>, Vec<String>, Option<String>, Option<String>) {
    let mut video_parts = Vec::new();
    let mut audio_parts = Vec::new();
    let mut cues_file = None;
    let mut clock_check_file = None;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("Video-")
                && (name.ends_with(".mp4") || name.ends_with(".mov") || name.ends_with(".mkv"))
            {
                video_parts.push(name);
            } else if name.starts_with("Audio-") && name.ends_with(".wav") {
                audio_parts.push(name);
            } else if name == "Cues.jsonl" {
                cues_file = Some(name);
            } else if name == "Clock-check.jsonl" {
                clock_check_file = Some(name);
            }
        }
    }
    video_parts.sort();
    audio_parts.sort();
    (video_parts, audio_parts, cues_file, clock_check_file)
}

// Keep operational endpoints and credentials out of the take. Report
// encoded units separately from microphone samples or measured playout.
// This runs on the publisher thread only after its network work is over.
fn save_delivery(
    dir: &std::path::Path,
    rate: AacRate,
    progress: &Progress,
    queue: &Queue,
) -> std::io::Result<()> {
    use std::io::Write;
    let d = progress.delivery();
    let encoded = queue.encoded.get();
    let sample_rate = match rate {
        AacRate::Hz44100 => 44100u32,
        AacRate::Hz48000 => 48000u32,
    };
    let audio_bitrate_bps = queue
        .meta
        .map_or(AacBitrate::Kbps320.bps(), |m| m.audio_bitrate.bps());
    let mut file = crate::create_file(&dir.join("Stream-check.json"))?;
    let mut note = serde_json::json!({
        "version": 1,
        "scope": "primary-aac-reconnect",
        "sample_rate": sample_rate,
        "audio_bitrate_bps": audio_bitrate_bps,
        "frames_per_unit": 1024,
        "reconnections": progress.recoveries(),
        "reconciled_handoffs": d.reconciled,
        "unverified_handoffs": d.unverified,
        "requeued_units": d.requeued,
        "expired_units": d.expired,
        "earliest_expiry_ms": d.earliest_expiry_ms,
        "latest_expiry_ms": d.latest_expiry_ms,
        "outside_tail_units": d.outside_tail,
        "sender_finished_normally": matches!(progress.read(), StreamStatus::Sent),
    });
    if let Some(a) = encoded {
        use std::fmt::Write as _;
        let mut digest = String::with_capacity(64);
        for byte in a.digest {
            write!(digest, "{byte:02x}").unwrap();
        }
        note["encoded_audio"] = serde_json::json!({
            "units": a.units, "first_pcm_frame": a.first, "pcm_frames": a.frames,
            "leading_frames": a.leading, "trailing_frames": a.trailing, "channels": 2,
            "sha256_of_unit_sha256": digest,
        });
    }
    if let Some(m) = queue.meta {
        let ceiling_bps = VideoBudget::for_preset(
            m.stream_preset,
            m.stream_profile.width,
            m.stream_profile.height,
            m.stream_profile.fps().round().max(1.0) as u32,
        )
        .target();
        let lowest_bps = match queue.lowest_bitrate_bps.load(Relaxed) {
            0 => ceiling_bps,
            v => v.min(ceiling_bps),
        };
        let lowest_rung = VideoBudget::rung_for_bitrate(lowest_bps);
        let negotiated = StreamCodec::from_u32(queue.negotiated_codec.load(Relaxed))
            .unwrap_or(StreamCodec::H264);
        note["stream_video"] = serde_json::json!({
            "preset": m.stream_preset.name(),
            "requested_codec": m.requested_codec.wire_name(),
            "negotiated_codec": negotiated.wire_name(),
            "width": m.stream_profile.width,
            "height": m.stream_profile.height,
            "fps_num": m.stream_profile.fps_num,
            "fps_den": m.stream_profile.fps_den,
            "ceiling_bitrate_bps": ceiling_bps,
            "lowest_bitrate_bps": lowest_bps,
            "lowest_width": lowest_rung.width,
            "lowest_height": lowest_rung.height,
            "lowest_fps": lowest_rung.fps,
        });
    }
    let first_pcm = encoded.map_or(0, |a| a.first);
    let (video_parts, audio_parts, cues_file, clock_check_file) = scan_take_parts(dir);
    let mut outages = progress.outage_spans();
    if d.expired > 0
        && let Some(start_ms) = d.earliest_expiry_ms
    {
        outages.push(studio_stream::OutageSpan {
            kind: OutageKind::ExpiredAudio,
            stream_start_ms: start_ms,
            stream_end_ms: d.latest_expiry_ms,
        });
    }
    let outage_json: Vec<_> = outages
        .into_iter()
        .map(|o| {
            serde_json::json!({
                "kind": o.kind.as_str(),
                "stream_start_ms": o.stream_start_ms,
                "stream_end_ms": o.stream_end_ms,
                "master_pcm_start_frame": first_pcm + (o.stream_start_ms * u64::from(sample_rate)) / 1000,
                "master_pcm_end_frame": o.stream_end_ms.map(|e| first_pcm + (e * u64::from(sample_rate)) / 1000),
            })
        })
        .collect();
    let capture_w = queue
        .meta
        .map_or(crate::VideoProfile::HD720P30.width, |m| m.capture.width);
    let capture_h = queue
        .meta
        .map_or(crate::VideoProfile::HD720P30.height, |m| m.capture.height);
    let capture_fps_num = queue.meta.map_or(30, |m| m.capture.fps_num);
    let capture_fps_den = queue.meta.map_or(1, |m| m.capture.fps_den);
    let archive_codec = queue
        .meta
        .map_or(crate::ArchiveCodec::H264.name(), |m| m.archive_codec.name());
    let colour_space = queue.meta.map_or(crate::ColourSpace::Rec709.name(), |m| {
        m.capture.colour.name()
    });
    let audio_channels = queue.meta.map_or(2u16, |m| m.audio_channels);
    note["local_master"] = serde_json::json!({
        "capture_width": capture_w,
        "capture_height": capture_h,
        "capture_fps_num": capture_fps_num,
        "capture_fps_den": capture_fps_den,
        "archive_codec": archive_codec,
        "colour_space": colour_space,
        "audio_sample_rate": sample_rate,
        "audio_channels": audio_channels,
        "audio_bit_depth": 24,
        "video_parts": video_parts,
        "audio_parts": audio_parts,
        "cues_file": cues_file,
        "clock_check_file": clock_check_file,
        "outage_spans": outage_json,
        "swap_ready": !video_parts.is_empty() || !audio_parts.is_empty(),
    });
    writeln!(file, "{note}")?;
    file.sync_all()
}

#[test]
fn encoded_receipt_accounts_for_every_pcm_frame_and_both_codec_edges() {
    let check = |units, first, frames, leading, trailing| {
        EncodedAudio::checked([0xa6; 32], units, first, frames, leading, trailing)
    };
    let encoded = check(3, 0, 1600, 1088, 384).unwrap();
    assert!(check(3, 0, 1599, 1088, 384).is_none());
    assert!(check(3, -1, 1600, 1088, 384).is_none());
    assert!(check(3, 0, 1600, 448, 1024).is_none());
    assert!(check(u64::MAX, 0, i64::MAX, 1088, 0).is_none());
    let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
    let queue = Queue::default();
    assert!(queue.encoded.set(encoded).is_ok());
    save_delivery(&take.dir, AacRate::Hz48000, &Progress::default(), &queue).unwrap();
    let bytes = std::fs::read(take.dir.join("Stream-check.json")).unwrap();
    let note: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        note["encoded_audio"]["sha256_of_unit_sha256"],
        "a6".repeat(32)
    );
    assert_eq!(note["encoded_audio"]["pcm_frames"], 1600);
    let dir = take.dir.clone();
    drop(take);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn report_keeps_units_and_stream_clock_independent_of_the_wav() {
    let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
    let progress = Progress::default();
    progress.expire_audio(202);
    progress.expire_audio(178);
    let queue = Queue::default();
    save_delivery(&take.dir, AacRate::Hz44100, &progress, &queue).unwrap();
    assert!(save_delivery(&take.dir, AacRate::Hz48000, &progress, &queue).is_err());
    let bytes = std::fs::read(take.dir.join("Stream-check.json")).unwrap();
    let note: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(note["expired_units"], 2);
    assert_eq!(note["earliest_expiry_ms"], 178);
    assert_eq!(note["latest_expiry_ms"], 202);
    assert_eq!(note["sample_rate"], 44100);
    assert_eq!(note["frames_per_unit"], 1024);
    assert_eq!(note["sender_finished_normally"], false);
    assert_eq!(
        note["local_master"]["outage_spans"][0]["kind"],
        "expired_audio"
    );
    let dir = take.dir.clone();
    drop(take);
    std::fs::remove_dir_all(dir).unwrap();
}

impl Owner {
    fn reports_audio(&self) -> bool {
        self.queue.rescue_audio || self.secondary.is_some()
    }

    pub(crate) fn take_keyframe_request(&self) -> bool {
        self.queue.keyframe.swap(false, Relaxed)
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) fn wants_h264(&self) -> bool {
        self.queue.force_h264.load(Acquire)
    }

    pub(crate) fn offer(&mut self, ms: u64, packet: Packet) -> Result<u32, &'static str> {
        // An independent copy of encoded music leaves before any primary
        // admission or shedding. A broken primary must not stop that copy.
        if let Some(sender) = &self.secondary {
            sender.offer(ms, &packet);
            let progress = &self.queue.progress;
            if progress.read().finished() {
                return if progress.secondary_active() {
                    Ok(self.video.target())
                } else {
                    Err("Both stream connections ended.")
                };
            }
        }
        let result = self.offer_primary(ms, packet);
        if result.is_err() && self.secondary.is_some() && self.queue.progress.secondary_active() {
            return Ok(self.video.target());
        }
        result
    }

    fn offer_primary(&mut self, ms: u64, packet: Packet) -> Result<u32, &'static str> {
        let ticket = self.queue.gate.ticket();
        if ticket.is_none() && !(self.queue.rescue_audio && matches!(packet, Packet::Sound(_))) {
            self.queue.sent.fetch_max(ms, Relaxed);
            return Ok(self.video.target());
        }
        let bytes = match &packet {
            Packet::Sound(data) => data.len(),
            Packet::Picture { avcc: cfg, data } | Packet::HevcPicture { hvcc: cfg, data } => {
                // Portable encoders feed this queue directly. Reject the
                // entire GOP here, before the interleaver owns any AAC
                // that an unpublishable picture would otherwise strand.
                if data.is_empty()
                    || data.len() > MAX_PACKET_BYTES
                    || cfg
                        .as_ref()
                        .is_some_and(|v| v.is_empty() || v.len() > MAX_CONFIG_BYTES)
                {
                    return self.invalid_picture(ticket);
                }
                // Measure only work already offered to the publisher. Counting
                // this picture too would mistake a slow camera, skipped frame
                // or AAC encoder delay for congestion even on an empty queue.
                let target = self
                    .video
                    .update(self.newest, self.queue.sent.load(Relaxed));
                self.rate.store(target, Relaxed);
                self.queue.lowest_bitrate_bps.fetch_min(target, Relaxed);
                data.len() + cfg.as_ref().map_or(0, Vec::len)
            }
        };
        self.newest = self.newest.max(ms);
        if self.queue.rescue_audio
            && packet.is_video()
            && (self.queue.pictures.load(Relaxed) >= PICTURE_LIMIT
                || self.queue.picture_bytes.load(Relaxed).saturating_add(bytes) > PICTURE_BYTES
                || self.queue.samples.load(Relaxed) >= MEDIA_SLOTS
                || self.queue.bytes.load(Relaxed).saturating_add(bytes) > QUEUE_BYTES)
        {
            self.queue.gate.shed(ticket);
            return Ok(self.video.target());
        }
        // There is a single producer. The other thread only releases space.
        if self.queue.samples.load(Relaxed) >= MEDIA_SLOTS
            || self.queue.bytes.load(Relaxed).saturating_add(bytes) > QUEUE_BYTES
        {
            self.queue.progress.fail(FULL);
            return Err(FULL);
        }
        // Music has its own reserve. During RTMPS setup its 47
        // packets/s must not spend a single picture slot.
        if packet.is_video() {
            self.queue.pictures.fetch_add(1, Relaxed);
            self.queue.picture_bytes.fetch_add(bytes, Relaxed);
        }
        self.queue.samples.fetch_add(1, Relaxed);
        self.queue.bytes.fetch_add(bytes, Relaxed);
        if let Err(error) = self
            .tx
            .try_send(Message::Sample(Instant::now(), ms, bytes, packet))
        {
            let (mpsc::TrySendError::Disconnected(Message::Sample(_, _, _, ref packet))
            | mpsc::TrySendError::Full(Message::Sample(_, _, _, ref packet))) = error
            else {
                unreachable!()
            };
            self.queue.consumed(bytes, packet);
            if matches!(error, mpsc::TrySendError::Disconnected(_)) {
                // The worker owns its diagnostic, including a refused publish.
                return Err("Stream connection ended.");
            }
            self.queue.progress.fail(FULL);
            return Err(FULL);
        }
        Ok(self.video.target())
    }

    fn invalid_picture(&self, ticket: Option<u64>) -> Result<u32, &'static str> {
        if !self.queue.rescue_audio {
            self.queue.progress.fail(INVALID_PICTURE);
            return Err(INVALID_PICTURE);
        }
        self.queue.gate.shed(ticket);
        Ok(self.video.target())
    }

    pub(crate) fn end(&self) {
        if let Some(sender) = &self.secondary {
            sender.end();
        }
        let _ = self.queue.ended_at.set(Instant::now());
        let _ = self.queue.sealed.set(());
        let _ = self.tx.try_send(Message::End);
        self.queue.ended.store(true, Release);
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.queue.sealed.set(());
        if !self.queue.ended.load(Acquire) {
            self.queue.abandoned.store(true, Relaxed);
            if let Some(sender) = &self.secondary {
                sender.source_lost();
            }
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
#[allow(dead_code)]
pub(crate) fn start(
    dest: Destination,
    dir: &std::path::Path,
    audio: bool,
) -> (Progress, Arc<AtomicU32>, *mut c_void) {
    start_with_meta(dest, dir, audio, None)
}

#[cfg(target_os = "macos")]
pub(crate) fn start_with_meta(
    dest: Destination,
    dir: &std::path::Path,
    audio: bool,
    meta: Option<StreamMeta>,
) -> (Progress, Arc<AtomicU32>, *mut c_void) {
    let (progress, target_rate, owner) =
        publisher_with_meta(dest, dir, audio.then_some(AacRate::Hz48000), meta);
    (
        progress,
        target_rate,
        owner.map_or(std::ptr::null_mut(), |o| Box::into_raw(Box::new(o)).cast()),
    )
}

// SAFETY: the only caller is SFRelay on its serial queue. It retains each
// sample and configuration until this function returns. Lost pictures use
// an empty offer, oversize pictures only lengths. Never access those buffers.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_offer_ex(
    owner: *mut Owner,
    audio: bool,
    is_hevc: bool,
    ms: i64,
    data: *const u8,
    size: usize,
    config: *const u8,
    config_size: usize,
) -> u32 {
    if owner.is_null() {
        return 0;
    }
    if !audio && size == 0 && data.is_null() && config_size == 0 && config.is_null() {
        // A native encoder interruption, including a lost callback. Keep
        // the independent secondary alive and respect the operator's opt-in.
        let sender = unsafe { &*owner };
        let gate = &sender.queue.gate;
        // A suppressed picture cannot break an active reference chain.
        // Without fallback, stop the primary now, before an AAC queue
        // timeout can mask the encoder failure or start an unusable stream.
        if let Some(ticket) = gate.ticket() {
            if sender.queue.rescue_audio {
                gate.shed(Some(ticket));
            } else {
                sender.queue.progress.fail(LOST_PICTURE);
            }
        }
        return 0;
    }
    if size > MAX_PACKET_BYTES || config_size > MAX_CONFIG_BYTES {
        // Reject the reference in the native encoder too. Its AAC path
        // stays alive for fallback or the independent secondary sender.
        if !audio {
            let sender = unsafe { &*owner };
            let _ = sender.invalid_picture(sender.queue.gate.ticket());
        }
        return 0;
    }
    if data.is_null() || ms < 0 || size == 0 || (config_size > 0 && config.is_null()) {
        return 0;
    }
    let sender = unsafe { &mut *owner };
    let data = unsafe { slice::from_raw_parts(data, size) }.to_vec();
    let packet = if audio {
        Packet::Sound(data)
    } else {
        let cfg = (config_size > 0)
            .then(|| unsafe { slice::from_raw_parts(config, config_size) }.to_vec());
        if is_hevc {
            Packet::HevcPicture { hvcc: cfg, data }
        } else {
            Packet::Picture { avcc: cfg, data }
        }
    };
    sender.offer(ms as u64, packet).unwrap_or(0)
}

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
    unsafe { studio_offer_ex(owner, audio, false, ms, data, size, config, config_size) }
}

// SAFETY: called by SFRelay on its serial queue while owner is live.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_stream_wants_h264(owner: *const Owner) -> bool {
    if owner.is_null() {
        return false;
    }
    unsafe { &*owner }.queue.force_h264.load(Acquire)
}

// SAFETY: called by SFRelay on the same serial queue as studio_offer,
// while it still owns the sender. The video encoder never borrows it.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_request_keyframe(owner: *const Owner) -> bool {
    unsafe { &*owner }.take_keyframe_request()
}

// SAFETY: the default SFRelay sink owns the sender until studio_end
// on this queue. CommonCrypto supplies exactly 32 bytes, copied here.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_encoded_audio(
    owner: *const Owner,
    digest: *const [u8; 32],
    units: u64,
    first: i64,
    frames: i64,
    leading: i64,
    trailing: i64,
) {
    let owner = unsafe { &*owner };
    if owner.reports_audio()
        && let Some(audio) =
            EncodedAudio::checked(unsafe { *digest }, units, first, frames, leading, trailing)
    {
        let _ = owner.queue.encoded.set(audio);
    }
}

// SAFETY: SFRelay terminates the unique Box from start exactly once, after
// the last offer. A missing End (including queue overflow) means incomplete.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
unsafe extern "C" fn studio_end(owner: *mut Owner, complete: bool, audio_overflow: bool) {
    let owner = unsafe { Box::from_raw(owner) };
    if audio_overflow {
        owner.queue.progress.fail(AUDIO_FULL);
    } else if complete {
        owner.end();
    }
}

#[test]
fn no_media_cannot_open_a_server_connection() {
    use std::net::{Ipv4Addr, TcpListener};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let target = LocalServer::new(listener.local_addr().unwrap().port(), "unused").unwrap();
    let (progress, _, owner) = publisher(
        Destination::Local(target),
        &std::env::temp_dir(),
        Some(AacRate::Hz48000),
    );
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
        secondary: None,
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

#[test]
fn failed_admission_releases_the_full_byte_reservation() {
    for size in [64, 4 << 20] {
        let (tx, _rx) = mpsc::sync_channel(1);
        let mut owner = Owner {
            secondary: None,
            tx,
            queue: Arc::default(),
            video: VideoBudget::default(),
            newest: 0,
            rate: Arc::default(),
        };
        owner.offer(0, Packet::Sound(vec![1; 16])).unwrap();
        assert_eq!(owner.offer(21, Packet::Sound(vec![2; size])), Err(FULL));
        assert_eq!(owner.queue.bytes.load(Relaxed), 16);
        assert_eq!(owner.queue.samples.load(Relaxed), 1);
        let state = owner.queue.progress.clone();
        assert_eq!(state.read(), StreamStatus::Failed(FULL));
        drop(owner);
        state.fail("Encoder stopped before finishing the stream.");
        assert_eq!(state.read(), StreamStatus::Failed(FULL));
    }
}

#[test]
fn a_full_video_only_queue_cannot_silently_drop_the_gop() {
    let (tx, _rx) = mpsc::sync_channel(MEDIA_SLOTS + 1);
    let mut owner = Owner {
        secondary: None,
        tx,
        queue: Arc::default(),
        video: VideoBudget::default(),
        newest: 0,
        rate: Arc::default(),
    };
    let frame = || Packet::Picture {
        avcc: None,
        data: vec![1],
    };
    for i in 0..MEDIA_SLOTS {
        owner.offer(i as u64 * 33, frame()).unwrap();
    }
    assert_eq!(owner.offer(MEDIA_SLOTS as u64 * 33, frame()), Err(FULL));
    assert_eq!(owner.queue.progress.read(), StreamStatus::Failed(FULL));
}

#[test]
fn picture_limit_reserves_the_flv_header_without_charging_the_config_twice() {
    for rescue_audio in [false, true] {
        let (tx, rx) = mpsc::sync_channel(4);
        let mut owner = Owner {
            secondary: None,
            tx,
            queue: Arc::new(Queue {
                rescue_audio,
                ..Queue::default()
            }),
            video: VideoBudget::default(),
            newest: 0,
            rate: Arc::default(),
        };
        let picture = |size| Packet::Picture {
            avcc: Some(vec![1; 65536]),
            data: vec![2; size],
        };
        owner.offer(0, picture((1 << 20) - 5)).unwrap();
        let result = owner.offer(33, picture((1 << 20) - 4));
        if rescue_audio {
            result.unwrap();
            assert!(owner.queue.gate.lost());
            owner
                .offer(
                    66,
                    Packet::Picture {
                        avcc: None,
                        data: vec![3],
                    },
                )
                .unwrap();
            owner.offer(70, Packet::Sound(vec![4])).unwrap();
        } else {
            assert_eq!(result, Err(INVALID_PICTURE));
            assert_eq!(
                owner.queue.progress.read(),
                StreamStatus::Failed(INVALID_PICTURE)
            );
        }
        assert!(matches!(
            rx.try_recv(),
            Ok(Message::Sample(_, 0, _, Packet::Picture { .. }))
        ));
        if rescue_audio {
            assert!(matches!(
                rx.try_recv(),
                Ok(Message::Sample(_, 70, _, Packet::Sound(_)))
            ));
        }
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn native_encoder_loss_gates_only_the_opted_in_picture_track() {
    for rescue_audio in [true, false] {
        let (tx, rx) = mpsc::sync_channel(2);
        let mut owner = Owner {
            secondary: None,
            tx,
            queue: Arc::new(Queue {
                rescue_audio,
                ..Queue::default()
            }),
            video: VideoBudget::default(),
            newest: 0,
            rate: Arc::default(),
        };
        // SAFETY: the exclusive owner receives the native no-payload marker.
        let loss = |owner: &mut Owner| unsafe {
            studio_offer(owner, false, 0, std::ptr::null(), 0, std::ptr::null(), 0)
        };
        owner.queue.gate.reset(true);
        assert_eq!(loss(&mut owner), 0);
        assert!(!owner.queue.gate.lost());
        assert_eq!(owner.queue.progress.read(), StreamStatus::Starting);
        owner.queue.gate.reset(false);
        assert_eq!(loss(&mut owner), 0);
        assert_eq!(owner.queue.gate.lost(), rescue_audio);
        assert_eq!(owner.queue.gate.ticket().is_none(), rescue_audio);
        assert_eq!(
            owner.queue.progress.read(),
            if rescue_audio {
                StreamStatus::Starting
            } else {
                StreamStatus::Failed(LOST_PICTURE)
            }
        );
        owner.offer(0, Packet::Sound(vec![7])).unwrap();
        assert!(
            matches!(rx.try_recv(), Ok(Message::Sample(_, 0, _, Packet::Sound(data))) if data == [7])
        );
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn oversized_native_picture_signals_the_owner_without_reading_any_bytes() {
    for rescue_audio in [true, false] {
        for (size, config_size) in [(MAX_PACKET_BYTES + 1, 0), (8, MAX_CONFIG_BYTES + 1)] {
            let (tx, rx) = mpsc::sync_channel(2);
            let mut owner = Owner {
                secondary: None,
                tx,
                queue: Arc::new(Queue {
                    rescue_audio,
                    ..Queue::default()
                }),
                video: VideoBudget::default(),
                newest: 0,
                rate: Arc::default(),
            };
            // SAFETY: the live owner is exclusive. Both payloads are
            // explicitly absent on these rejected lengths.
            let accepted = unsafe {
                studio_offer(
                    &mut owner,
                    false,
                    23,
                    std::ptr::null(),
                    size,
                    std::ptr::null(),
                    config_size,
                )
            };
            assert_eq!(accepted, 0);
            assert!(rx.try_recv().is_err());
            if rescue_audio {
                assert!(owner.queue.gate.lost());
                assert!(owner.queue.gate.ticket().is_none());
                owner.offer(0, Packet::Sound(vec![1])).unwrap();
                assert!(matches!(
                    rx.try_recv(),
                    Ok(Message::Sample(_, 0, _, Packet::Sound(_)))
                ));
            } else {
                assert_eq!(
                    owner.queue.progress.read(),
                    StreamStatus::Failed(INVALID_PICTURE)
                );
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn native_pcm_overflow_fails_before_pending_delivery_can_report_success() {
    let (tx, _rx) = mpsc::sync_channel(1);
    let owner = Box::new(Owner {
        secondary: None,
        tx,
        queue: Arc::default(),
        video: VideoBudget::default(),
        newest: 0,
        rate: Arc::default(),
    });
    let queue = owner.queue.clone();
    // SAFETY: pass the unique sender to its final callback exactly once.
    unsafe { studio_end(Box::into_raw(owner), false, true) };
    assert_eq!(queue.progress.read(), StreamStatus::Failed(AUDIO_FULL));
    assert!(queue.sealed.get().is_some());
}

#[test]
fn a_slow_open_does_not_charge_music_to_the_picture_budget() {
    let (tx, rx) = mpsc::sync_channel(MEDIA_SLOTS + 1);
    let mut owner = Owner {
        secondary: None,
        tx,
        queue: Arc::new(Queue {
            rescue_audio: true,
            ..Queue::default()
        }),
        video: VideoBudget::default(),
        newest: 0,
        rate: Arc::default(),
    };
    for i in 0..PICTURE_LIMIT as u64 {
        owner.offer(i * 21, Packet::Sound(vec![3; 768])).unwrap();
        owner
            .offer(
                i * 21,
                Packet::Picture {
                    avcc: None,
                    data: vec![2; PICTURE_BYTES / PICTURE_LIMIT],
                },
            )
            .unwrap();
    }
    assert!(!owner.queue.gate.lost());
    assert_eq!(owner.queue.pictures.load(Relaxed), PICTURE_LIMIT);
    assert_eq!(owner.queue.samples.load(Relaxed), PICTURE_LIMIT * 2);
    while let Ok(Message::Sample(_, _, size, packet)) = rx.try_recv() {
        owner.queue.consumed(size, &packet);
    }
    assert_eq!(owner.queue.pictures.load(Relaxed), 0);
    assert_eq!(owner.queue.picture_bytes.load(Relaxed), 0);
    assert_eq!(owner.queue.bytes.load(Relaxed), 0);
}

#[test]
fn a_stalled_publisher_sheds_the_gop_and_keeps_an_ordered_end_slot() {
    let (tx, rx) = mpsc::sync_channel(MEDIA_SLOTS + 1);
    let mut owner = Owner {
        secondary: None,
        tx,
        queue: Arc::new(Queue {
            rescue_audio: true,
            ..Queue::default()
        }),
        video: VideoBudget::default(),
        newest: 0,
        rate: Arc::default(),
    };
    for at in 0..PICTURE_LIMIT + 2 {
        owner
            .offer(
                at as u64,
                Packet::Picture {
                    avcc: None,
                    data: vec![2],
                },
            )
            .unwrap();
    }
    assert!(owner.queue.gate.lost());
    for at in PICTURE_LIMIT..MEDIA_SLOTS {
        owner.offer(at as u64, Packet::Sound(vec![3])).unwrap();
    }
    owner.end();
    for at in 0..MEDIA_SLOTS {
        let Message::Sample(_, ms, size, packet) = rx.try_recv().unwrap() else {
            panic!("early end")
        };
        owner.queue.consumed(size, &packet);
        assert_eq!(ms, at as u64);
        assert_eq!(matches!(packet, Packet::Sound(_)), at >= PICTURE_LIMIT);
    }
    assert!(matches!(rx.try_recv(), Ok(Message::End)));
    assert_eq!(owner.queue.bytes.load(Relaxed), 0);
    assert_eq!(owner.queue.samples.load(Relaxed), 0);
}

#[test]
fn abandoned_encoder_never_reports_a_clean_backup_stop() {
    use std::net::{Ipv4Addr, UdpSocket};
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    for clean in [true, false] {
        let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
        let mut server = LocalServer::new(1, "test").unwrap();
        server.secondary = Some(
            studio_stream::Secondary::new(
                &socket.local_addr().unwrap().to_string(),
                "live/event-secondary",
                "",
            )
            .unwrap(),
        );
        let (progress, _, owner) = publisher(
            Destination::Local(server),
            &take.dir,
            Some(AacRate::Hz48000),
        );
        let owner = owner.unwrap();
        if clean {
            owner.end();
        }
        drop(owner);
        let deadline = Instant::now() + Duration::from_secs(2);
        while progress.secondary_active() || progress.report_pending() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!progress.delivery().report_failed);
        let dir = take.dir.clone();
        drop(take);
        std::fs::remove_dir_all(dir).unwrap();
        if clean {
            assert_eq!(progress.secondary(), Some(StreamStatus::Stopped));
        } else {
            assert!(
                matches!(progress.secondary(), Some(StreamStatus::Failed(s)) if s.contains("ended early"))
            );
        }
    }
}

#[test]
fn failed_primary_waits_for_the_backup_encoder_seal_and_final_write() {
    use std::net::{Ipv4Addr, TcpListener, UdpSocket};
    for (collision, rescue) in [(false, true), (false, false), (true, true)] {
        let take = crate::Take::new(&std::env::temp_dir(), true).unwrap();
        let receipt = take.dir.join("Stream-check.json");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut server = LocalServer::new(listener.local_addr().unwrap().port(), "test").unwrap();
        server.audio_fallback = rescue;
        server.secondary = Some(
            studio_stream::Secondary::new(
                &socket.local_addr().unwrap().to_string(),
                "live/event-secondary",
                "",
            )
            .unwrap(),
        );
        let (progress, _, owner) = publisher(
            Destination::Local(server),
            &take.dir,
            Some(AacRate::Hz48000),
        );
        let mut owner = owner.unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        let wait = |ready: &dyn Fn() -> bool| {
            while !ready() {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(2));
            }
        };
        owner.offer(0, Packet::Sound(vec![1])).unwrap();
        listener.set_nonblocking(true).unwrap();
        wait(&|| listener.accept().is_ok());
        wait(&|| progress.read().finished());
        assert!(matches!(progress.read(), StreamStatus::Failed(_)));
        assert!(progress.secondary_active());
        owner.offer(21, Packet::Sound(vec![2])).unwrap();
        owner.offer(43, Packet::Sound(vec![3])).unwrap();
        assert!(progress.report_pending());
        assert!(!receipt.exists());
        if collision {
            std::fs::write(&receipt, b"original").unwrap();
            drop(owner); // an abandoned source still releases the worker
        } else {
            #[cfg(target_os = "macos")]
            // SAFETY: valid live owner and 32-byte digest, no concurrent offers.
            unsafe {
                studio_encoded_audio(&owner, &[0xa6; 32], 3, 0, 1600, 1088, 384);
            }
            #[cfg(not(target_os = "macos"))]
            {
                let seal = EncodedAudio::checked([0xa6; 32], 3, 0, 1600, 1088, 384).unwrap();
                assert!(owner.queue.encoded.set(seal).is_ok());
            }
            owner.end();
            drop(owner);
        }
        wait(&|| !progress.report_pending());
        assert!(matches!(progress.read(), StreamStatus::Failed(_)));
        assert_eq!(progress.delivery().report_failed, collision);
        let bytes = std::fs::read(&receipt).unwrap();
        if collision {
            assert_eq!(bytes, b"original");
        } else {
            let note: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(note["encoded_audio"]["units"], 3);
            assert_eq!(
                note["encoded_audio"]["sha256_of_unit_sha256"],
                "a6".repeat(32)
            );
            assert_eq!(note["sender_finished_normally"], false);
        }
        progress.stop_sending();
        wait(&|| !progress.secondary_active());
        let dir = take.dir.clone();
        drop(take);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
