//! Only the network worker changes connections. Both recording paths and
//! the AAC encoder keep their original clocks for the whole performance.
use super::*;
use std::collections::VecDeque;
use studio_stream::{Result, retryable};

const INTERRUPTED: &str = "Stream interrupted. Check the inputs and receiver.";
const EXHAUSTED: &str = "Couldn’t reconnect. Check the server and network.";
const STALE: &str = "Stream fell behind. Check the receiver.";
const MAX_AGE: Duration = Duration::from_secs(3);
const SHED_VIDEO: Duration = Duration::from_millis(1650);

// Retain unsent AAC and missing units confirmed by Sapflow. Bound media
// time, bytes and packet count independently. A long outage evicts the
// oldest music first, leaving one continuous tail on the encoder clock.
#[derive(Default)]
struct Backlog {
    progress: Option<Progress>,
    sound: VecDeque<(u64, Vec<u8>)>,
    bytes: usize,
}

impl Backlog {
    fn push(&mut self, ms: u64, packet: Packet) {
        let Packet::Sound(data) = packet else { return };
        self.bytes += data.len();
        self.sound.push_back((ms, data));
        while self.bytes > 1 << 20
            || self.sound.len() > 576
            || self
                .sound
                .front()
                .is_some_and(|(first, _)| ms.saturating_sub(*first) >= 12_000)
        {
            if let Some((at, _)) = self.pop()
                && let Some(progress) = &self.progress
            {
                progress.expire_audio(at);
            }
        }
    }

    // Pushing the first sound can fail while writing either opening
    // picture. Ordered still owns any AAC it hasn't tried to send.
    fn reclaim(&mut self, origin: u64, pending: VecDeque<(u64, Packet)>) {
        if pending.is_empty() {
            return;
        }
        let mut rest = std::mem::take(self);
        self.progress = rest.progress.take();
        for (time, packet) in pending {
            self.push(origin + time, packet);
        }
        while let Some((time, packet)) = rest.pop() {
            self.push(time, packet);
        }
    }

    fn has_break_after(&self, time: u64) -> bool {
        // Both permitted AAC rates have steps of at most 24 ms. Allow
        // quantisation jitter but never hide a skipped unit on this clock.
        self.sound
            .front()
            .is_some_and(|(next, _)| next.saturating_sub(time) > 32)
    }

    fn exceeds_hold(&self) -> bool {
        matches!(
            (self.sound.front(), self.sound.back()),
            (Some((first, _)), Some((last, _)))
                if Duration::from_millis(last.saturating_sub(*first)) > MAX_HOLD
        )
    }

    fn pop(&mut self) -> Option<(u64, Packet)> {
        let (ms, data) = self.sound.pop_front()?;
        self.bytes -= data.len();
        Some((ms, Packet::Sound(data)))
    }
}

// A first reconnect can keep both tracks. Wait for two pictures and one
// actual AAC unit. An EOF between them must leave the new socket unused.
// The first AAC can release just two pictures. Leave eight slots in
// Ordered's 48-picture queue for callbacks ahead of the next AAC. Longer
// bursts trigger the regular handover check once the stream is sending.
const MAX_HOLD: Duration = studio_stream::OPENING_HOLD;
const MAX_OPENING_PICTURES: usize = 48;
const PICTURE_HEADROOM: usize = 8;

struct Opening {
    origin: u64,
    pictures: Vec<(u64, Packet)>,
}

enum Restart {
    Pair(Opening),
    AudioOnly,
    End,
}

// Same overall patience (about 40 seconds of waits), with more chances
// to drain the 12-second AAC queue before the oldest music expires.
// Connection setup time is additional and can consume that budget too.
fn retry_delays(rescue_audio: bool) -> &'static [u64] {
    if rescue_audio {
        &[
            250, 500, 750, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 1000, 4000, 8000,
            8000, 8000,
        ]
    } else {
        &[250, 500, 1000, 2000, 4000, 8000, 8000, 8000, 8000]
    }
}

// An admitted connection may fail while draining nearly twelve seconds
// of music. Give its first retry the short delay without resetting the
// attempt limit. Repeated open-and-close peers still exhaust the budget.
fn retry_wait(delay: u64, rescue: bool, status: StreamStatus, released: bool) -> u64 {
    if released {
        0
    } else if rescue && matches!(status, StreamStatus::Sending | StreamStatus::AudioOnly) {
        retry_delays(true)[0]
    } else {
        delay
    }
}

struct Link<'a> {
    dest: Destination,
    audio: Option<AacRate>,
    progress: &'a Progress,
    queue: &'a Queue,
    rx: &'a mpsc::Receiver<Message>,
    audio_only: bool,
    // A server which accepts and immediately disconnects must not spin.
    attempts: u8,
    healthy: Option<Instant>,
}

impl Drop for Link<'_> {
    fn drop(&mut self) {
        // After cancellation or exhaustion, let the producer see the
        // disconnected channel and release its stream encoder.
        self.queue.gate.reset(false);
    }
}

fn collect_available(rx: &mpsc::Receiver<Message>, queue: &Queue, held: &mut Backlog) -> bool {
    while let Ok(message) = rx.try_recv() {
        let Message::Sample(_, ms, size, packet) = message else {
            return true;
        };
        queue.consumed(size, &packet);
        held.push(ms, packet);
    }
    false
}

impl Link<'_> {
    // Discarding video without music rescue must still cancel on End.
    // An authorised rescue consumes End separately to retain its tail.
    fn collect(&self, held: &mut Backlog) -> Result<()> {
        if self.queue.rescue_audio {
            if collect_available(self.rx, self.queue, held) {
                return Err(INTERRUPTED);
            }
        } else {
            while let Ok(message) = self.rx.try_recv() {
                let Message::Sample(_, ms, size, packet) = message else {
                    return Err(INTERRUPTED);
                };
                self.queue.consumed(size, &packet);
                self.queue.sent.fetch_max(ms, Relaxed);
            }
        }
        Ok(())
    }

    // Reserve capacity before attempting even the last write on the
    // old socket. Keep queued sound in order behind the interleaver.
    fn prepare_handover(&self, held: &mut Backlog) -> bool {
        self.queue.gate.reset(true);
        collect_available(self.rx, self.queue, held)
    }

    // Only the encoder's normal EOF may complete an authorised rescue.
    // A refused publish, cancellation or end_take never opens a new socket.
    fn finish_music(
        &mut self,
        mut stream: Broadcast,
        mut base: u64,
        budget: &mut StopBudget,
    ) -> Result<()> {
        budget.observe(self.queue);
        let deadline = budget.limit(true, Instant::now()).ok_or(INTERRUPTED)?;
        let mut held = Backlog {
            progress: Some(self.progress.clone()),
            ..Default::default()
        };
        let mut released = false;
        if stream.unstarted_music() {
            held.reclaim(base, stream.take_sound());
            released = stream.handover_until(Some(deadline)).is_ok();
        } else {
            match stream.finish_live(deadline) {
                Err(e) if retryable(e) => held.reclaim(base, stream.take_sound()),
                result => return result,
            }
        }
        self.audio_only = true;
        let mut ended = true;
        loop {
            let tail = stream.take_tail();
            drop(stream);
            stream = self.reconnect_inner(released, &mut held, budget, &mut ended)?;
            let confirmed = stream.previous_delivered(&tail, released);
            released = false;
            held.reclaim(base, stream.missing_sound(tail));
            let Some(&(first, _)) = held.sound.front() else {
                return stream.finish_unused_restore(confirmed, Some(deadline));
            };
            base = first;
            let result = loop {
                let Some((ms, packet)) = held.pop() else {
                    break stream.finish_live(deadline);
                };
                if let Err(e) =
                    stream.push_until(ms.checked_sub(first).ok_or(INTERRUPTED)?, packet, deadline)
                {
                    break Err(e);
                }
                self.queue.sent.fetch_max(ms, Relaxed);
            };
            match result {
                Err(e) if retryable(e) && Instant::now() < deadline => {
                    held.reclaim(base, stream.take_sound())
                }
                result => return result,
            }
        }
    }

    fn opening(&self, held: &mut Backlog, anchor: Option<u64>) -> Result<Restart> {
        let start = Instant::now();
        let mut pictures = Vec::new();
        let mut bytes = 0usize;
        let mut requested = false;
        loop {
            let status = self.progress.read();
            if status.finished() || status == StreamStatus::Stopping || self.progress.ending() {
                return Err(INTERRUPTED);
            }
            if self.queue.ended.load(Acquire) {
                return Ok(Restart::End);
            }
            // A dropped reference never enters rx. Abandon the GOP now,
            // including while waiting for an IDR or the first sound.
            if self.queue.gate.lost() || start.elapsed() >= MAX_HOLD || held.exceeds_hold() {
                return Ok(Restart::AudioOnly);
            }
            if !requested {
                self.queue.keyframe.store(true, Relaxed);
                requested = true;
            }
            let (ms, size, packet) = match self.rx.recv_timeout(Duration::from_millis(15)) {
                Ok(Message::Sample(_, ms, size, packet)) => (ms, size, packet),
                // The ordered marker can wake this thread before Owner::end
                // sets the atomic flag. We have consumed the only marker.
                Ok(Message::End) => return Ok(Restart::End),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(INTERRUPTED),
            };
            self.queue.consumed(size, &packet);
            if matches!(packet, Packet::Sound(_)) {
                held.push(ms, packet);
            } else {
                if pictures.is_empty() && !packet.is_keyframe() {
                    continue;
                }
                bytes = bytes.saturating_add(size);
                let cfg_changed = matches!(
                    (
                        pictures.first().and_then(|(_, p): &(_, Packet)| p.video_config()),
                        packet.video_config(),
                    ),
                    (Some(old), Some(new)) if old != new
                );
                if pictures.len() >= MAX_OPENING_PICTURES - PICTURE_HEADROOM
                    || bytes > PICTURE_BYTES
                    || pictures.last().is_some_and(|(at, _)| ms <= *at)
                    || cfg_changed
                {
                    return Ok(Restart::AudioOnly);
                }
                pictures.push((ms, packet));
            }
            if pictures.len() < 2 {
                continue;
            }
            // A discarded candidate keyframe is not part of the new clock.
            // Use the actual first AAC timestamp if known. Its 21/22 or
            // 23/24 ms step need not equal the lower bound in the anchor.
            let first_ms = pictures[0].0;
            let origin = held
                .sound
                .front()
                .map(|(t, _)| *t)
                .or(anchor)
                .map_or(first_ms, |lead| first_ms.min(lead));
            let last_ms = pictures.last().unwrap().0;
            let latest = held.sound.back().map_or(last_ms, |(t, _)| last_ms.max(*t));
            if Duration::from_millis(latest - origin) > MAX_HOLD {
                return Ok(Restart::AudioOnly);
            }
            if !held.sound.is_empty() {
                // The AAC waking recv_timeout can follow a rejected picture.
                // Keep that sound in held, never release the broken pair.
                if self.queue.gate.lost() {
                    return Ok(Restart::AudioOnly);
                }
                return Ok(Restart::Pair(Opening { origin, pictures }));
            }
        }
    }

    #[cfg(test)]
    fn reconnect(&mut self, preserve: bool, held: &mut Backlog) -> Result<Broadcast> {
        self.reconnect_inner(preserve, held, &mut StopBudget::default(), &mut false)
    }

    fn reconnect_inner(
        &mut self,
        mut preserve: bool,
        held: &mut Backlog,
        budget: &mut StopBudget,
        ended: &mut bool,
    ) -> Result<Broadcast> {
        self.healthy = None;
        let delays = retry_delays(self.queue.rescue_audio);
        loop {
            let &delay = delays.get(self.attempts as usize).ok_or(EXHAUSTED)?;
            self.attempts += 1;
            let released = std::mem::take(&mut preserve);
            // End on the encoder queue is ordered after the last sample.
            // A source disappearing without End never grants this retry.
            if self.queue.rescue_audio && !*ended && self.queue.ended.load(Acquire) {
                *ended = collect_available(self.rx, self.queue, held);
            }
            self.audio_only |= *ended && self.queue.rescue_audio;
            // A quick first reconnect can keep video. After a failed
            // attempt, use the opted-in AAC track to drain the outage.
            self.audio_only |= self.queue.rescue_audio && self.attempts > 1;
            let keep = released && self.attempts == 1;
            let wait = retry_wait(
                delay,
                self.queue.rescue_audio,
                self.progress.read(),
                released,
            );
            self.progress
                .reconnect(self.attempts, delays.len() as u8, self.audio_only)?;
            // During a video restoration even a slow TLS negotiation must
            // reserve the producer queue for AAC. Ask for a fresh IDR once
            // the link is ready, never send P-frames from a discarded GOP.
            let discard_picture = !keep || self.audio_only || self.queue.rescue_audio;
            self.queue.gate.reset(discard_picture);
            if self.audio_only {
                self.queue.keyframe.store(false, Relaxed);
            }
            let due = Instant::now() + Duration::from_millis(wait);
            loop {
                budget.observe(self.queue);
                if budget
                    .limit(*ended, Instant::now())
                    .is_some_and(|until| Instant::now() >= until)
                    || self.queue.abandoned.load(Relaxed)
                    || (!self.queue.rescue_audio && self.queue.ended.load(Acquire))
                    || self.progress.read().finished()
                    || self.progress.read() == StreamStatus::Stopping
                {
                    return Err(INTERRUPTED);
                }
                if discard_picture && !*ended {
                    if self.queue.rescue_audio {
                        *ended = collect_available(self.rx, self.queue, held);
                    } else {
                        self.collect(held)?;
                    }
                }
                if Instant::now() >= due {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            // A normal EOF can arrive during the retry delay.
            if *ended && self.queue.rescue_audio {
                self.audio_only = true;
            }
            match Broadcast::open_tracks_until(
                self.dest.clone(),
                self.audio,
                self.audio_only,
                self.progress.clone(),
                budget.limit(*ended, Instant::now()),
            ) {
                Ok(stream) => {
                    budget.observe(self.queue);
                    // On a successful rescue the drain owns End as well as
                    // the final queued samples. Do not consume it as a
                    // cancelled retry after the peer has accepted us.
                    if discard_picture && !self.queue.rescue_audio {
                        self.collect(held)?;
                    }
                    self.queue
                        .gate
                        .reset(self.audio_only || self.queue.rescue_audio);
                    return Ok(stream);
                }
                Err(e) if retryable(e) => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

#[derive(Default)]
struct Epoch {
    // Either anchored to the held music at handover, or established
    // by the first usable sample when there is nothing to carry over.
    origin: Option<u64>,
    after: Option<Instant>,
}

impl Epoch {
    // Video can arrive before the AAC encoder releases the sound leading
    // into this keyframe. Start the new connection at the earliest possible
    // next AAC unit. The first picture retains its own presentation time.
    fn next_sound(&self, last: Option<u64>, rate: Option<AacRate>) -> Option<u64> {
        let step = match rate? {
            AacRate::Hz44100 => 23,
            AacRate::Hz48000 => 21,
        };
        self.origin?.checked_add(last?)?.checked_add(step)
    }

    fn restore_origin(&self, key: u64, last: Option<u64>, rate: Option<AacRate>) -> Option<u64> {
        let next = self.next_sound(last, rate)?;
        (key >= self.origin? && key.abs_diff(next) <= MAX_HOLD.as_millis() as u64).then_some(next)
    }

    fn accounted_time(
        &mut self,
        audio_only: bool,
        at: Instant,
        ms: u64,
        packet: &Packet,
        progress: &Progress,
    ) -> Option<u64> {
        let time = self.time(audio_only, at, ms, packet);
        if time.is_none() && matches!(packet, Packet::Sound(_)) {
            progress.expire_audio(ms);
        }
        time
    }

    fn time(&mut self, audio_only: bool, at: Instant, ms: u64, packet: &Packet) -> Option<u64> {
        if self.after.is_some_and(|cut| at < cut) || audio_only && packet.is_video() {
            return None;
        }
        if self.origin.is_none() {
            if !audio_only && !packet.is_keyframe() {
                return None;
            }
            self.origin = Some(ms);
        }
        ms.checked_sub(self.origin?)
    }
}

fn media(rx: &mpsc::Receiver<Message>, wait: Duration) -> Result<Message> {
    rx.recv_timeout(wait).map_err(|error| match error {
        mpsc::RecvTimeoutError::Timeout => {
            "No encoded media for five seconds. Check capture and encoder."
        }
        mpsc::RecvTimeoutError::Disconnected => "Encoder stopped before finishing the stream.",
    })
}

// The initial transport and publish negotiation can outlast MAX_AGE.
// Direct audio switches from Starting to AudioOnly after just one unit.
// Its remaining opening backlog gets the same deadline as the first unit.
// 'opened' never moves on retry. Later arrivals keep their full queue age.
fn queue_age(
    at: Instant,
    opened: Instant,
    rescue: bool,
    status: StreamStatus,
    now: Instant,
) -> Duration {
    let start = if rescue && matches!(status, StreamStatus::Starting | StreamStatus::AudioOnly) {
        at.max(opened)
    } else {
        at
    };
    now.saturating_duration_since(start)
}

// Do not count authorisation time against the congestion threshold
// for packet two onwards. MAX_AGE still bounds genuinely stale media.
fn congested_since_open(at: Instant, opened: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at.max(opened)) >= SHED_VIDEO
}

// Once a normal stop is visible, allow the whole twelve-second rescue
// window plus one wire timeout. Each send still has its own shorter
// timeout. New arrivals and reconnect drains cannot reset this deadline.
#[derive(Default)]
struct StopBudget(Option<Instant>);

impl StopBudget {
    // A handshake already in progress can outlive the encoder. Charge
    // its remaining time to the same budget as all subsequent retries.
    fn observe(&mut self, queue: &Queue) {
        if let Some(at) = queue.ended_at.get() {
            let deadline = *at + Duration::from_secs(12) + studio_stream::DRAIN_TIMEOUT;
            self.0 = Some(self.0.unwrap_or(deadline).min(deadline));
        }
    }
    fn limit(&mut self, ending: bool, now: Instant) -> Option<Instant> {
        if ending {
            self.0
                .get_or_insert(now + Duration::from_secs(12) + studio_stream::DRAIN_TIMEOUT);
        }
        self.0
    }
    fn finish(&self, stream: Broadcast) -> Result<()> {
        match self.0 {
            Some(until) => stream.finish_until(until),
            None => stream.finish(),
        }
    }
}

#[test]
fn stop_budget_cannot_be_renewed_by_each_unit() {
    let mut budget = StopBudget::default();
    let now = Instant::now();
    assert_eq!(budget.limit(false, now), None);
    let until = now + Duration::from_secs(15);
    for i in 0..576u64 {
        assert_eq!(
            budget.limit(true, now + Duration::from_millis(i * 31)),
            Some(until)
        );
    }
}

pub(super) fn publish(
    dest: Destination,
    audio: Option<AacRate>,
    progress: &Progress,
    queue: &Queue,
    rx: mpsc::Receiver<Message>,
) -> Result<()> {
    let next = || media(&rx, Duration::from_secs(5));
    let first @ Message::Sample(..) = next()? else {
        return Err("No media to send. Check your inputs.");
    };
    let fallback = queue.rescue_audio;
    // An oversized first IDR can be rejected before even one AAC unit
    // reaches this thread. Open the requested audio fallback directly,
    // leaving pictures gated until an explicit restore.
    let audio_only = fallback && queue.gate.take_loss();
    let mut stream = Broadcast::open_tracks(dest.clone(), audio, audio_only, progress.clone())?;
    let negotiated = stream.negotiated_codec();
    queue.negotiated_codec.store(negotiated as u32, Relaxed);
    if dest.prefers_hevc() && negotiated == StreamCodec::H264 {
        queue.force_h264.store(true, Release);
        queue.keyframe.store(true, Relaxed);
    }
    if audio_only {
        progress.record_outage_start(OutageKind::AudioOnly, 0);
    }
    let opened = Instant::now();
    let mut link = Link {
        dest,
        audio,
        progress,
        queue,
        rx: &rx,
        audio_only,
        attempts: 0,
        healthy: None,
    };
    // The very first connection retains the original encoder priming.
    let mut epoch = Epoch {
        origin: Some(0),
        after: None,
    };
    let mut restoring: Option<Instant> = None;
    let mut first = Some(first);
    let mut empty_rescue = None;
    let mut budget = StopBudget::default();
    loop {
        let message = match first.take() {
            Some(message) => message,
            None => next()?,
        };
        budget.observe(queue);
        let status = progress.read();
        if status == StreamStatus::Stopping {
            return stream.stop_sending();
        }
        if status.finished() {
            return Err(INTERRUPTED);
        }
        let Message::Sample(at, ms, size, packet) = message else {
            progress.record_outage_end(queue.sent.load(Relaxed));
            if let Some(confirmed) = empty_rescue {
                return stream.finish_unused_restore(confirmed, budget.limit(true, Instant::now()));
            }
            if fallback && !progress.ending() {
                return link.finish_music(stream, epoch.origin.unwrap_or(0), &mut budget);
            }
            return budget.finish(stream);
        };
        queue.consumed(size, &packet);
        if packet.is_hevc() && stream.negotiated_codec() == StreamCodec::H264 {
            queue.sent.fetch_max(ms, Relaxed);
            continue;
        }
        let ending = progress.ending() || queue.ended.load(Acquire);
        if link.audio_only && progress.take_restore_request() && !ending {
            restoring = Some(Instant::now());
            queue.gate.reset(false);
            queue.keyframe.store(true, Relaxed);
        }
        if let Some(started) = restoring
            && (!link.audio_only || ending || queue.gate.lost() || started.elapsed() >= SHED_VIDEO)
        {
            restoring = None;
            if link.audio_only {
                queue.gate.reset(true);
                queue.keyframe.store(false, Relaxed);
            }
        }
        // Keep transmitting music until a picture can actually start a
        // decodable new stream. Do not spend a whole GOP waiting off air.
        let anchor = epoch.restore_origin(ms, stream.latest_sound(), audio);
        let candidate = restoring.is_some()
            && link.audio_only
            && anchor.is_some()
            && packet.is_keyframe()
            && at.elapsed() < Duration::from_millis(200);
        let Some(relative) =
            epoch.accounted_time(link.audio_only && !candidate, at, ms, &packet, progress)
        else {
            queue.sent.fetch_max(ms, Relaxed);
            continue;
        };
        // Discarded pictures do not start a new sound-only publication.
        empty_rescue = None;
        let restore = candidate
            // Reserve the recorder roll before closing a healthy audio
            // connection. A simultaneous stop or refusal must leave it open.
            && progress.reconnect(1, retry_delays(true).len() as u8, false).is_ok();
        if candidate && !restore {
            restoring = None;
            queue.gate.reset(true);
            queue.keyframe.store(false, Relaxed);
            queue.sent.fetch_max(ms, Relaxed);
            continue;
        };
        let now = Instant::now();
        let old = queue_age(at, opened, fallback, status, now);
        let established = matches!(status, StreamStatus::Sending | StreamStatus::AudioOnly);
        let reconnecting = matches!(status, StreamStatus::Reconnecting { .. });
        // Broadcast::open has already received an authorised Publish.Start.
        // A late first IDR must not exhaust the bounded opening AAC queue.
        let opening_rescue = fallback && status == StreamStatus::Starting;
        let can_switch =
            (established && !ending) || ((opening_rescue || reconnecting) && !progress.ending());
        let mut switch = can_switch
            && fallback
            && !link.audio_only
            && (queue.gate.lost()
                || congested_since_open(at, opened, now)
                || stream.picture_starved(relative, &packet)
                || stream.picture_config_changed(&packet));
        // Reserve a switch before taking any AAC from the active
        // interleaver. A concurrent normal Stop can win this race.
        if switch
            && progress
                .reconnect(1, retry_delays(true).len() as u8, true)
                .is_err()
        {
            if !progress.ending() {
                return Err(INTERRUPTED);
            }
            switch = false;
        }
        let deadline = budget.limit(ending || progress.ending(), now);
        let mut handover = None;
        let problem = if switch || restore {
            if matches!(packet, Packet::Sound(_)) {
                handover = Some(packet);
            }
            None
        } else if old > MAX_AGE && deadline.is_none() {
            if fallback && matches!(packet, Packet::Sound(_)) {
                handover = Some(packet);
            }
            Some(STALE)
        } else {
            let result = match deadline {
                Some(end) if established => stream.push_closing(relative, packet, end),
                Some(end) => stream.push_until(relative, packet, end),
                None => stream.push(relative, packet),
            };
            match result {
                Ok(()) => {
                    queue.sent.fetch_max(ms, Relaxed);
                    if established
                        && link.healthy.get_or_insert_with(Instant::now).elapsed()
                            >= Duration::from_secs(10)
                    {
                        link.attempts = 0;
                    }
                    continue;
                }
                Err(e) => Some(e),
            }
        };
        if let Some(reason) = problem
            && (!(established
                || opening_rescue
                || matches!(
                    progress.read(),
                    StreamStatus::Sending | StreamStatus::Reconnecting { .. }
                ))
                || !(retryable(reason) || reason == STALE))
        {
            return Err(reason);
        }
        // take_sound returns only the AAC still waiting for pictures.
        // A failed write itself may already have reached the receiver.
        let base = ms - relative;
        let next_audio = epoch.next_sound(stream.latest_sound(), audio);
        let mut held = Backlog {
            progress: Some(progress.clone()),
            ..Default::default()
        };
        if fallback {
            for (time, packet) in stream.take_sound() {
                held.push(base + time, packet);
            }
            if !restore && let Some(packet) = handover.take() {
                held.push(ms, packet);
            }
        }
        let mut ended = false;
        let mut released = if switch || restore {
            ended = link.prepare_handover(&mut held);
            if ended && held.sound.is_empty() {
                if fallback && !progress.ending() {
                    return link.finish_music(stream, base, &mut budget);
                }
                return budget.finish(stream);
            }
            stream
                .handover_until(budget.limit(ended, Instant::now()))
                .is_ok()
        } else {
            false
        };
        let mut uncertain = fallback.then(|| (base, stream.take_tail()));
        let mut confirmed = released;
        drop(stream);
        link.audio_only = ended
            || !restore
                && (link.audio_only
                    || opening_rescue
                    || switch
                    || fallback
                        && problem.is_some_and(|e| e == STALE || studio_stream::congested(e)));
        if link.audio_only {
            progress.record_outage_start(OutageKind::AudioOnly, ms);
        } else if !restore {
            progress.record_outage_start(OutageKind::Reconnecting, ms);
        }
        restoring = None;
        // A deliberate track change starts a new connection immediately,
        // even if a previous outage cleared less than ten seconds ago.
        // Actual failures still share the retry budget across short flaps.
        if switch || restore {
            link.attempts = 0;
        }

        loop {
            if !link.audio_only && fallback && held.exceeds_hold() {
                link.audio_only = true;
            }
            stream = link.reconnect_inner(
                std::mem::take(&mut released),
                &mut held,
                &mut budget,
                &mut ended,
            )?;
            if fallback && !ended {
                ended = collect_available(&rx, queue, &mut held);
            }
            if let Some((base, tail)) = uncertain.take() {
                confirmed = stream.previous_delivered(&tail, confirmed);
                held.reclaim(base, stream.missing_sound(tail));
            }
            if fallback && ended && held.sound.is_empty() {
                return stream.finish_unused_restore(confirmed, budget.limit(true, Instant::now()));
            }
            epoch = Epoch::default();
            let mut failed = false;
            let mut split = false;
            let quick = !link.audio_only && fallback;
            if quick {
                let opening = if ended || held.exceeds_hold() {
                    Restart::AudioOnly
                } else {
                    // The restore candidate itself has been discarded. Only
                    // the fresh keyframe requested by opening() can be used.
                    if restore {
                        queue.sent.fetch_max(ms, Relaxed);
                    }
                    queue.gate.reset(false);
                    link.opening(&mut held, next_audio)?
                };
                let Restart::Pair(opening) = opening else {
                    // A new manual request is needed to try restoring again.
                    // Even a successful handshake can be too slow for an
                    // A/V restart. Use the next audio-only attempt instead.
                    // Always collect the remaining queue. The flag can be
                    // visible before we have read the final AAC and End.
                    ended |= matches!(opening, Restart::End);
                    ended |= link.prepare_handover(&mut held);
                    budget.observe(queue);
                    if ended && held.sound.is_empty() {
                        return stream
                            .finish_unused_restore(confirmed, budget.limit(true, Instant::now()));
                    }
                    if ended {
                        link.audio_only = true;
                    }
                    released = stream
                        .handover_until(budget.limit(ended, Instant::now()))
                        .is_ok();
                    drop(stream);
                    continue;
                };
                epoch.origin = Some(opening.origin);
                for (at, picture) in opening.pictures {
                    stream.push(at - opening.origin, picture)?;
                }
            }
            if link.audio_only || quick {
                // Keep the original spacing. Drain at network speed without
                // time-stretching, re-encoding or re-sending ambiguous bytes.

                let opening_deadline = Instant::now() + studio_stream::DRAIN_TIMEOUT;
                while let Some((time, packet)) = held.pop() {
                    budget.observe(queue);
                    let origin = *epoch.origin.get_or_insert(time);
                    let ms = time
                        .checked_sub(origin)
                        .ok_or("Audio backlog preceded the reconnect clock.")?;
                    // Unlike audio-only catch-up, quick A/V does not
                    // collect new arrivals between writes. Give the whole
                    // held batch one drain budget, not one per packet.
                    let closing = budget.limit(
                        ended || progress.ending() || queue.ended.load(Acquire),
                        Instant::now(),
                    );
                    let pushed = match (quick, closing) {
                        (true, deadline) => stream.push_until(
                            ms,
                            packet,
                            opening_deadline.min(deadline.unwrap_or(opening_deadline)),
                        ),
                        (false, Some(end)) => stream.push_until(ms, packet, end),
                        (false, None) => stream.push(ms, packet),
                    };
                    if let Err(e) = pushed {
                        if !retryable(e) {
                            return Err(e);
                        }
                        failed = true;
                        break;
                    }
                    queue.sent.fetch_max(time, Relaxed);
                    // On a throttled audio-only connection keep admitting new
                    // sound into the same bounded queue during catch-up.
                    if link.audio_only {
                        if !ended {
                            ended = collect_available(&rx, queue, &mut held);
                        }
                        if held.has_break_after(time) {
                            if progress.ending() {
                                // Explicit Stop permits no new clock. Seal
                                // the prefix and account for the unsent tail.
                                while let Some((ms, _)) = held.pop() {
                                    progress.expire_audio(ms);
                                }
                                stream.handover_until(budget.limit(true, Instant::now()))?;
                                return Err("Stream ended with a gap. Check the local take.");
                            }
                            // Catch-up was slower than capture. The next
                            // retained packet starts a new clock. Keep the
                            // remaining contiguous tail for the next socket.
                            released = stream
                                .handover_until(budget.limit(ended, Instant::now()))
                                .is_ok();
                            split = true;
                            failed = true;
                            break;
                        }
                    }
                }
                if ended && !failed {
                    if fallback && !progress.ending() {
                        return link.finish_music(stream, epoch.origin.unwrap_or(0), &mut budget);
                    }
                    return budget.finish(stream);
                }
            } else {
                epoch.after = Some(Instant::now());
            }
            if !failed {
                if link.audio_only && stream.latest_sound().is_none() {
                    empty_rescue = Some(confirmed);
                }
                if !link.audio_only {
                    progress.record_outage_end(epoch.origin.unwrap_or(ms));
                }
                break;
            }
            if quick || link.audio_only {
                let origin = epoch
                    .origin
                    .ok_or("No timestamp for the first recovered packet.")?;
                held.reclaim(origin, stream.take_sound());
                // The next connection must not prepend samples from the
                // previous side of a known gap. They no longer form a tail.
                confirmed = released;
                uncertain = (!split).then(|| (origin, stream.take_tail()));
            }
            drop(stream);
        }
        queue.sent.fetch_max(ms, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "set SAPFLOW_BIN to a local Sapflow server binary"]
    fn absent_first_picture_delivers_every_opening_aac_unit_to_sapflow() {
        use std::{
            fs,
            net::{Ipv4Addr, TcpListener, TcpStream},
            process::{Child, Command},
        };
        struct Receiver(Child, std::path::PathBuf);
        impl Drop for Receiver {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
                let _ = fs::remove_dir_all(&self.1);
            }
        }
        let binary = std::env::var_os("SAPFLOW_BIN").unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let dir =
            std::env::temp_dir().join(format!("studio-aac-{}-{}", std::process::id(), addr.port()));
        fs::create_dir(&dir).unwrap();
        drop(listener);
        let server = Receiver(
            Command::new(binary)
                .env_clear()
                .env("SAPFLOW_OPEN_PUBLISH", "1")
                .env("SAPFLOW_HTTP_ADDR", "127.0.0.1:0")
                .env("SAPFLOW_HTTP_THREADS", "2")
                .env("SAPFLOW_RTMP_ADDR", addr.to_string())
                .env("SAPFLOW_SRT_ADDR", "127.0.0.1:0")
                .env("SAPFLOW_RECORDINGS", &dir)
                .env("SAPFLOW_RECONNECT_GRACE", "1")
                .spawn()
                .unwrap(),
            dir,
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while TcpStream::connect(addr).is_err() {
            assert!(Instant::now() < deadline, "receiver did not open");
            thread::sleep(Duration::from_millis(20));
        }
        let mut destination = LocalServer::new(addr.port(), "event-opening").unwrap();
        destination.audio_fallback = true;
        let (progress, _, owner) = publisher(
            Destination::Local(destination),
            &server.1,
            Some(AacRate::Hz48000),
        );
        let mut owner = owner.unwrap();
        // Generated stereo AAC-LC silence with a distinct data-stream element
        // in every unit. Exceed even the extended opening queue, with no IDR.
        let packet = |i: u8| [0x81, 2, 0, i, 0x21, 0x10, 4, 0x60, 0x8c, 0x1c];
        for i in 0..180 {
            owner
                .offer(u64::from(i) * 1024 / 48, Packet::Sound(packet(i).to_vec()))
                .unwrap();
        }
        while progress.read() != StreamStatus::AudioOnly {
            assert!(
                !progress.read().finished() && Instant::now() < deadline,
                "{:?}",
                progress.read()
            );
            thread::sleep(Duration::from_millis(10));
        }
        owner.end();
        drop(owner);
        while !progress.read().finished() || progress.report_pending() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(progress.read(), StreamStatus::Sent);
        assert_eq!(progress.recoveries(), 1);
        let path = server.1.join("live/event-opening");
        let file = loop {
            if let Some(entry) = fs::read_dir(&path)
                .into_iter()
                .flatten()
                .flatten()
                .find(|e| e.path().extension().is_some_and(|ext| ext == "mp4"))
            {
                // The file exists from the first fragment, even during
                // reconnect grace. Sapflow rewrites its version 1 mvhd
                // duration from zero only after writing the final part.
                let bytes = fs::read(entry.path()).unwrap();
                if let Some(header) = bytes.windows(36).find(|w| w.starts_with(b"mvhd\x01"))
                    && header[28..36] != [0; 8]
                {
                    assert_eq!(header[24..28], 1000u32.to_be_bytes());
                    assert_eq!(header[28..36], 3840u64.to_be_bytes());
                    break bytes;
                }
            }
            assert!(
                Instant::now() < deadline,
                "receiver did not finalise the recording header"
            );
            thread::sleep(Duration::from_millis(20));
        };
        let heard: Vec<_> = file
            .windows(packet(0).len())
            .filter_map(|w| (w == packet(w[3])).then_some(w[3]))
            .collect();
        assert_eq!(heard, (0..180).collect::<Vec<_>>());
    }

    #[test]
    fn only_the_opening_audio_backlog_excludes_setup_time() {
        let at = Instant::now();
        let opened = at + Duration::from_millis(5500);
        let age = |at, now| queue_age(at, opened, true, StreamStatus::AudioOnly, now);
        let stale = MAX_AGE + Duration::from_millis(1);
        assert_eq!(age(at, opened), Duration::ZERO);
        assert_eq!(age(at, opened + stale), stale);
        let later = opened + Duration::from_secs(6);
        assert_eq!(age(later, later + stale), stale);
        assert_eq!(
            queue_age(at, opened, false, StreamStatus::AudioOnly, opened),
            opened - at
        );
    }

    #[test]
    fn slow_connect_does_not_shed_the_second_queued_packet() {
        let at = Instant::now();
        let opened = at + Duration::from_millis(1700);
        let age = queue_age(at, opened, true, StreamStatus::Sending, opened);
        assert!(age >= SHED_VIDEO && age <= MAX_AGE);
        assert!(!congested_since_open(at, opened, opened));
        assert!(congested_since_open(at, opened, opened + SHED_VIDEO));
        assert!(!congested_since_open(
            opened + Duration::from_millis(1),
            opened,
            opened + SHED_VIDEO
        ));
    }

    #[test]
    fn a_full_open_and_one_congested_drain_still_fit_beside_the_picture_budget() {
        let offered = Instant::now();
        let opened = offered + Duration::from_millis(5500);
        let now = opened + studio_stream::DRAIN_TIMEOUT;
        assert!(queue_age(offered, opened, true, StreamStatus::Starting, opened) < MAX_AGE);
        assert_eq!(
            queue_age(offered, opened, true, StreamStatus::Starting, now),
            MAX_AGE
        );
        assert!(queue_age(offered, opened, true, StreamStatus::Sending, opened) > MAX_AGE);
        assert!(queue_age(offered, opened, false, StreamStatus::Starting, opened) > MAX_AGE);
        for rate in [44_100u64, 48_000] {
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
            for i in 0..=PICTURE_LIMIT {
                owner
                    .offer(
                        i as u64,
                        Packet::Picture {
                            avcc: None,
                            data: vec![1; PICTURE_BYTES / PICTURE_LIMIT],
                        },
                    )
                    .unwrap();
            }
            assert!(owner.queue.gate.lost());
            // Even before the first AAC, opening must see the shed flag
            // without reading through the stale pictures or asking for an IDR.
            let queue = owner.queue.clone();
            let link = Link {
                dest: Destination::Local(LocalServer::new(1, "test").unwrap()),
                audio: Some(if rate == 44_100 {
                    AacRate::Hz44100
                } else {
                    AacRate::Hz48000
                }),
                progress: &queue.progress,
                queue: &queue,
                rx: &rx,
                audio_only: false,
                attempts: 1,
                healthy: None,
            };
            assert!(matches!(
                link.opening(&mut Backlog::default(), None),
                Ok(Restart::AudioOnly)
            ));
            assert!(!owner.take_keyframe_request());
            assert_eq!(owner.queue.pictures.load(Relaxed), PICTURE_LIMIT);
            let elapsed = now.duration_since(offered).as_millis() as u64;
            let mut units = 0;
            while units * 1_024_000 / rate <= elapsed {
                owner
                    .offer(units * 1_024_000 / rate, Packet::Sound(vec![2; 1536]))
                    .unwrap();
                units += 1;
            }
            assert!(units > 196, "exceeds the old reserve on both clocks");
            assert!(owner.queue.bytes.load(Relaxed) <= QUEUE_BYTES);
            owner.end();
            let mut held = Backlog::default();
            assert!(collect_available(&rx, &owner.queue, &mut held));
            assert_eq!(held.sound.len() as u64, units);
            for i in 0..units {
                assert_eq!(held.pop().unwrap().0, i * 1_024_000 / rate);
            }
            assert_eq!(owner.queue.samples.load(Relaxed), 0);
            assert_eq!(owner.queue.bytes.load(Relaxed), 0);
        }
    }

    #[test]
    fn idle_encoder_and_abandoned_send_are_distinct_from_an_orderly_end() {
        let (tx, rx) = mpsc::sync_channel(1);
        assert!(media(&rx, Duration::ZERO).is_err_and(|msg| msg.contains("five seconds")));
        tx.send(Message::End).unwrap();
        drop(tx);
        assert!(matches!(media(&rx, Duration::ZERO), Ok(Message::End)));
        assert!(media(&rx, Duration::ZERO).is_err_and(|msg| msg.contains("Encoder stopped")));
    }

    #[test]
    fn end_during_catchup_keeps_the_final_audio_and_exposes_a_queue_cut() {
        let (tx, rx) = mpsc::sync_channel(3);
        let queue = Queue::default();
        let mut held = Backlog::default();
        held.push(21, Packet::Sound(vec![1]));
        assert!(!held.has_break_after(0));
        for ms in [12021, 12042] {
            queue.samples.fetch_add(1, Relaxed);
            queue.bytes.fetch_add(1, Relaxed);
            tx.send(Message::Sample(
                Instant::now(),
                ms,
                1,
                Packet::Sound(vec![2]),
            ))
            .unwrap();
        }
        tx.send(Message::End).unwrap();
        assert!(collect_available(&rx, &queue, &mut held));
        assert!(held.has_break_after(0));
        assert_eq!(held.pop().unwrap().0, 12021);
        assert!(!held.has_break_after(12021));
        assert_eq!(held.pop().unwrap().0, 12042);
        assert_eq!(queue.samples.load(Relaxed), 0);
    }

    #[test]
    fn expiry_reports_the_actual_encoded_range_after_reclaim() {
        let progress = Progress::default();
        let mut held = Backlog {
            progress: Some(progress.clone()),
            ..Default::default()
        };
        held.push(12000, Packet::Sound(vec![77]));
        held.reclaim(0, VecDeque::from([(0, Packet::Sound(vec![1]))]));
        held.push(24000, Packet::Sound(vec![78]));
        assert_eq!(held.pop().unwrap().0, 24000);
        let report = progress.delivery();
        assert_eq!(report.expired, 2);
        assert_eq!(report.earliest_expiry_ms, Some(0));
        assert_eq!(report.latest_expiry_ms, Some(12000));
    }

    #[test]
    fn rescue_retries_while_audio_is_held_then_backs_off() {
        let ordinary = retry_delays(false);
        assert_eq!(ordinary.len(), 9);
        for (i, &wait) in ordinary.iter().enumerate() {
            assert_eq!(wait, (250u64 << i).min(8000));
        }
        let rescue = retry_delays(true);
        assert_eq!(rescue[0], ordinary[0]);
        assert!(rescue.is_sorted());
        assert!(rescue[..5].iter().sum::<u64>() < 4000);
        let mut elapsed = 0;
        for &wait in rescue {
            if elapsed < 11000 {
                assert!(wait <= 2000);
            }
            elapsed += wait;
        }
        assert!((39000..=40000).contains(&elapsed));
        assert_eq!(rescue.last(), Some(&8000));
        assert_eq!(retry_wait(4000, true, StreamStatus::AudioOnly, false), 250);
        assert_eq!(retry_wait(4000, false, StreamStatus::Sending, false), 4000);
        assert_eq!(retry_wait(4000, true, StreamStatus::AudioOnly, true), 0);
        let waiting = StreamStatus::Reconnecting {
            attempt: 14,
            limit: 17,
            audio_only: true,
        };
        assert_eq!(retry_wait(4000, true, waiting, false), 4000);
        // Any outage up to ten seconds, followed by a second cut
        // during the first 750 ms of recovery, stays inside the tail
        // on the retry schedule alone. Handshakes cost additional time.
        for blackout in 0..=10_000 {
            let mut due = 0;
            for delay in rescue {
                due += delay;
                if due > blackout {
                    break;
                }
            }
            assert!(due + 750 + retry_wait(4000, true, StreamStatus::AudioOnly, false) < 12_000);
        }
    }

    #[test]
    fn recovery_keeps_only_the_newest_twelve_seconds_on_both_aac_clocks() {
        for hz in [44100, 48000] {
            let mut held = Backlog::default();
            let mut expected = VecDeque::new();
            for i in 0u64..2500 {
                let ms = i * 1024000 / hz;
                let payload = i.to_be_bytes().to_vec();
                held.push(ms, Packet::Sound(payload.clone()));
                expected.push_back((ms, payload));
                while expected.front().unwrap().0 + 12000 <= ms {
                    expected.pop_front();
                }
            }
            assert_eq!(held.sound, expected);
            assert_eq!(held.bytes, 8 * expected.len());
            while held.pop().is_some() {}
            assert_eq!(held.bytes, 0);
        }
    }

    #[test]
    fn recovery_bounds_bursts_by_packet_count_and_size_and_ignores_pictures() {
        let mut held = Backlog::default();
        for ms in 0..1000 {
            held.push(ms, Packet::Sound(vec![1]));
        }
        assert_eq!(held.sound.len(), 576);
        held.push(
            1000,
            Packet::Picture {
                avcc: Some(vec![1]),
                data: vec![2],
            },
        );
        assert_eq!(held.bytes, 576);
        held.push(1001, Packet::Sound(vec![2; 1 << 20]));
        assert_eq!(held.bytes, 1 << 20);
        assert_eq!(held.sound.len(), 1);
        held.push(1002, Packet::Sound(vec![3]));
        assert_eq!(held.bytes, 1);
        assert_eq!(held.sound[0], (1002, vec![3]));
    }

    #[test]
    fn congested_handover_reserves_the_queue_for_sound_before_the_last_write() {
        let (tx, rx) = mpsc::sync_channel(MEDIA_SLOTS + 1);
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
        let picture = || Packet::Picture {
            avcc: None,
            data: vec![7],
        };
        for i in 0..PICTURE_LIMIT {
            owner.offer(i as u64, picture()).unwrap();
        }
        for i in PICTURE_LIMIT..MEDIA_SLOTS {
            owner.offer(i as u64 * 21, Packet::Sound(vec![3])).unwrap();
        }
        assert_eq!(queue.samples.load(Relaxed), MEDIA_SLOTS);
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
        held.push((PICTURE_LIMIT - 1) as u64 * 21, Packet::Sound(vec![2]));
        assert!(!link.prepare_handover(&mut held));
        assert_eq!(queue.bytes.load(Relaxed), 0);
        for i in MEDIA_SLOTS..MEDIA_SLOTS + 24 {
            owner.offer(i as u64 * 21, picture()).unwrap();
            owner.offer(i as u64 * 21, Packet::Sound(vec![4])).unwrap();
        }
        assert_eq!(queue.samples.load(Relaxed), 24);
        link.collect(&mut held).unwrap();
        assert_eq!(held.sound.len(), MEDIA_SLOTS - PICTURE_LIMIT + 25);
        for (i, (ms, bytes)) in held.sound.iter().enumerate() {
            assert_eq!(*ms, (PICTURE_LIMIT - 1 + i) as u64 * 21);
            assert_eq!(
                bytes[0],
                if i == 0 {
                    2
                } else if i <= MEDIA_SLOTS - PICTURE_LIMIT {
                    3
                } else {
                    4
                }
            );
        }
    }

    #[test]
    fn retry_accepts_only_opted_in_audio_and_end_always_cancels() {
        for rescue_audio in [false, true] {
            let (tx, rx) = mpsc::sync_channel(4);
            let queue = Arc::new(Queue {
                rescue_audio,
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
            queue.gate.reset(true);
            owner
                .offer(
                    100,
                    Packet::Picture {
                        avcc: None,
                        data: vec![1],
                    },
                )
                .unwrap();
            owner.offer(105, Packet::Sound(vec![2, 3])).unwrap();
            assert_eq!(queue.bytes.load(Relaxed), if rescue_audio { 2 } else { 0 });
            let progress = Progress::default();
            let mut link = Link {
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
            link.collect(&mut held).unwrap();
            assert_eq!(queue.bytes.load(Relaxed), 0);
            assert_eq!(held.sound.len(), usize::from(rescue_audio));
            if rescue_audio {
                assert_eq!(held.sound[0], (105, vec![2, 3]));
            }
            owner.end();
            assert_eq!(link.collect(&mut held), Err(INTERRUPTED));
            assert!(link.reconnect(false, &mut held).is_err());
        }
    }

    #[test]
    fn failed_opening_picture_preserves_only_aac_still_in_the_interleaver() {
        let mut held = Backlog::default();
        held.push(8043, Packet::Sound(vec![3]));
        held.reclaim(8000, VecDeque::from([(21, Packet::Sound(vec![2]))]));
        assert_eq!(held.sound, [(8021, vec![2]), (8043, vec![3])]);
        assert_eq!(held.bytes, 2);
    }

    fn quick_opening(
        first_audio: u64,
        second_picture: u64,
        end: bool,
    ) -> (Option<Opening>, Backlog) {
        opening_with_audio(Some(first_audio), second_picture, end, 100)
    }

    fn opening_with_audio(
        sound: Option<u64>,
        second_picture: u64,
        end: bool,
        anchor: u64,
    ) -> (Option<Opening>, Backlog) {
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
        if let Some(first_audio) = sound {
            held.push(first_audio, Packet::Sound(vec![1]));
        }
        let picture = |key: bool, n| Packet::Picture {
            avcc: key.then(|| vec![1]),
            data: vec![n],
        };
        owner.offer(934, picture(false, 1)).unwrap();
        if let Some(first_audio) = sound {
            owner
                .offer(first_audio + 21, Packet::Sound(vec![2]))
                .unwrap();
        }
        owner.offer(967, picture(true, 2)).unwrap();
        if let Some(first_audio) = sound {
            owner
                .offer(first_audio + 43, Packet::Sound(vec![3]))
                .unwrap();
        }
        let opening = if end {
            owner.end();
            assert!(matches!(link.opening(&mut held, None), Ok(Restart::End)));
            assert!(!owner.take_keyframe_request());
            assert!(link.prepare_handover(&mut held));
            None
        } else {
            owner.offer(second_picture, picture(false, 3)).unwrap();
            if sound.is_none() {
                owner.offer(anchor, Packet::Sound(vec![4])).unwrap();
            }
            // A discarded earlier key or rounded-down AAC step must not
            // move the real first held unit, even at the 750 ms limit.
            let result = link.opening(&mut held, Some(anchor)).unwrap();
            assert!(owner.take_keyframe_request());
            assert!(!owner.take_keyframe_request());
            match result {
                Restart::Pair(pair) => Some(pair),
                Restart::AudioOnly => {
                    // A late picture can reject the pair before the first
                    // AAC arrives. The handover still owns that unit.
                    assert!(!link.prepare_handover(&mut held));
                    None
                }
                Restart::End => panic!("encoder still open"),
            }
        };
        assert_eq!(queue.bytes.load(Relaxed), 0);
        if let Some(first_audio) = sound {
            assert_eq!(
                held.sound,
                [
                    (first_audio, vec![1]),
                    (first_audio + 21, vec![2]),
                    (first_audio + 43, vec![3])
                ]
            );
        } else {
            assert_eq!(held.sound, [(anchor, vec![4])]);
        }
        (opening, held)
    }

    #[test]
    fn empty_backlog_reserves_the_next_unit_and_accounts_for_any_earlier_expiry() {
        let clock = Epoch {
            origin: Some(400),
            after: None,
        };
        let next = clock.next_sound(Some(500), Some(AacRate::Hz48000)).unwrap();
        let new = opening_with_audio(None, 1000, false, next).0.unwrap();
        assert_eq!((new.origin, new.pictures[0].0 - new.origin), (921, 46));
        let mut clock = Epoch {
            origin: Some(new.origin),
            after: None,
        };
        let progress = Progress::default();
        let aac = Packet::Sound(vec![1]);
        let at = Instant::now();
        assert_eq!(clock.accounted_time(false, at, 920, &aac, &progress), None);
        assert_eq!(
            clock.accounted_time(false, at, 921, &aac, &progress),
            Some(0)
        );
        assert_eq!(progress.delivery().expired, 1);
        assert_eq!(progress.delivery().earliest_expiry_ms, Some(920));
        assert!(opening_with_audio(None, 1000, false, 249).0.is_none());
    }

    #[test]
    fn quick_reconnect_never_shows_the_first_fresh_picture_ahead_of_the_music() {
        let (opening, _) = quick_opening(625, 1000, false);
        let opening = opening.unwrap();
        assert_eq!(opening.origin, 625);
        assert_eq!(opening.pictures.len(), 2);
        assert_eq!(opening.pictures[0].0 - opening.origin, 342);
        assert!(
            matches!(&opening.pictures[0].1, Packet::Picture { avcc: Some(_), data } if data == &[2])
        );
        assert_eq!(opening.pictures[1].0 - opening.origin, 375);
        assert!(
            matches!(&opening.pictures[1].1, Packet::Picture { avcc: None, data } if data == &[3])
        );
        // If audio starts after the keyframe it must not move video later.
        let (opening, _) = quick_opening(978, 1034, false);
        let opening = opening.unwrap();
        assert_eq!(
            (opening.origin, opening.pictures[0].0 - opening.origin),
            (967, 0)
        );
    }

    #[test]
    fn slow_rejoins_retain_the_sound_for_audio_only_and_stop_cancels_the_wait() {
        assert!(quick_opening(250, 1000, false).0.is_some());
        assert!(quick_opening(249, 1000, false).0.is_none());
        assert!(quick_opening(625, 967, false).0.is_none());
        quick_opening(625, 1000, true);
    }

    #[test]
    fn delayed_aac_with_a_picture_burst_leaves_room_or_rescues_every_unit() {
        // In the 48-picture case Ordered would keep 46 after the first
        // AAC, then refuse the third picture before the next unit arrived.
        for count in [40, 41, 48, 49] {
            let (tx, rx) = mpsc::sync_channel(MEDIA_SLOTS + 1);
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
            let link = Link {
                dest: Destination::Local(LocalServer::new(1, "test").unwrap()),
                audio: Some(AacRate::Hz48000),
                progress: &queue.progress,
                queue: &queue,
                rx: &rx,
                audio_only: false,
                attempts: 1,
                healthy: None,
            };
            let picture = |i: u64| Packet::Picture {
                avcc: (i == 0).then(|| vec![1]),
                data: vec![i as u8],
            };
            for i in 0..count {
                owner.offer(100 + i * 14, picture(i)).unwrap();
            }
            owner.offer(79, Packet::Sound(vec![0])).unwrap();
            for i in count..count + 3 {
                owner.offer(100 + i * 14, picture(i)).unwrap();
            }
            let sound = |i: u8| (79 + u64::from(i) * 1024 / 48, vec![i]);
            for i in 1..12 {
                let (at, data) = sound(i);
                owner.offer(at, Packet::Sound(data)).unwrap();
            }
            let mut held = Backlog::default();
            let opening = link.opening(&mut held, Some(79)).unwrap();
            if count == 40 {
                let Restart::Pair(pair) = opening else {
                    panic!("the bounded opening should retain a complete GOP")
                };
                assert_eq!(pair.origin, 79);
                assert_eq!(pair.pictures.len(), 40);
                assert_eq!(held.sound, [sound(0)]);
            } else {
                assert!(matches!(opening, Restart::AudioOnly));
                assert!(held.sound.is_empty());
            }
            owner.end();
            assert!(link.prepare_handover(&mut held));
            assert_eq!(held.sound, (0..12).map(sound).collect::<Vec<_>>());
            assert_eq!(queue.bytes.load(Relaxed), 0);
            assert_eq!(queue.samples.load(Relaxed), 0);
        }
    }

    #[test]
    fn opening_never_grants_a_rescue_after_cancellation_or_an_abandoned_encoder() {
        for cancel in [false, true] {
            let (tx, rx) = mpsc::sync_channel(1);
            let queue = Queue {
                rescue_audio: true,
                ..Default::default()
            };
            if cancel {
                queue.progress.end_take();
                tx.send(Message::End).unwrap();
            }
            drop(tx);
            let link = Link {
                dest: Destination::Local(LocalServer::new(1, "test").unwrap()),
                audio: Some(AacRate::Hz48000),
                progress: &queue.progress,
                queue: &queue,
                rx: &rx,
                audio_only: false,
                attempts: 1,
                healthy: None,
            };
            let mut held = Backlog::default();
            held.push(21, Packet::Sound(vec![7]));
            assert!(matches!(link.opening(&mut held, None), Err(INTERRUPTED)));
            assert_eq!(held.sound, [(21, vec![7])]);
        }
    }

    #[test]
    fn restore_keeps_delayed_sound_without_moving_subsequent_video() {
        let mut clock = Epoch {
            origin: Some(10_000),
            after: None,
        };
        let now = Instant::now();
        assert_eq!(
            clock.restore_origin(11_810, Some(1000), Some(AacRate::Hz48000)),
            None
        );
        assert_eq!(
            clock.restore_origin(11_081, Some(1000), Some(AacRate::Hz44100)),
            Some(11_023)
        );
        assert_eq!(
            clock.restore_origin(9_999, Some(0), Some(AacRate::Hz48000)),
            None
        );
        assert_eq!(
            clock.restore_origin(10_270, Some(1000), Some(AacRate::Hz48000)),
            None
        );
        assert_eq!(
            clock.restore_origin(10_999, Some(1000), Some(AacRate::Hz48000)),
            Some(11_021)
        );
        clock.origin = clock.restore_origin(11_081, Some(1000), Some(AacRate::Hz48000));
        assert_eq!(
            clock.time(false, now, 11_021, &Packet::Sound(vec![1])),
            Some(0)
        );
        assert_eq!(
            clock.time(false, now, 11_042, &Packet::Sound(vec![2])),
            Some(21)
        );
        let next = Packet::Picture {
            avcc: None,
            data: vec![3],
        };
        assert_eq!(clock.time(false, now, 11_114, &next), Some(93));
    }

    #[test]
    fn restart_discards_stale_media_and_waits_for_a_new_keyframe() {
        let now = Instant::now();
        let mut epoch = Epoch {
            after: Some(now),
            ..Default::default()
        };
        let key = Packet::Picture {
            avcc: Some(vec![1]),
            data: vec![1],
        };
        let delta = Packet::Picture {
            avcc: None,
            data: vec![1],
        };
        let sound = Packet::Sound(vec![1]);
        assert_eq!(
            epoch.time(false, now - Duration::from_millis(1), 100, &key),
            None
        );
        assert_eq!(epoch.time(false, now, 200, &delta), None);
        assert_eq!(epoch.time(false, now, 301, &sound), None);
        assert_eq!(epoch.time(false, now, 308, &key), Some(0));
        assert_eq!(epoch.time(false, now, 305, &sound), None);
        assert_eq!(epoch.time(false, now, 326, &sound), Some(18));
        assert_eq!(epoch.time(false, now, 341, &delta), Some(33));
        let mut radio = Epoch::default();
        assert_eq!(radio.time(true, now, 400, &key), None);
        assert_eq!(radio.time(true, now, 412, &sound), Some(0));
        assert_eq!(radio.time(true, now, 433, &sound), Some(21));
    }
}

#[cfg(test)]
mod wire_tests;
