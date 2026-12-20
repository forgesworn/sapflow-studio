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

// Retain only AAC which has never been offered to a socket. Bound media
// time, bytes and packet count independently. A long outage evicts the
// oldest music first, leaving one continuous tail on the encoder clock.
#[derive(Default)]
struct Backlog {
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
            self.pop();
        }
    }

    // Pushing the first sound can fail while writing either opening
    // picture. Ordered still owns any AAC it hasn't tried to send.
    fn reclaim(&mut self, origin: u64, pending: VecDeque<(u64, Packet)>) {
        if pending.is_empty() {
            return;
        }
        let mut rest = std::mem::take(self);
        for (time, packet) in pending {
            self.push(origin + time, packet);
        }
        while let Some((time, packet)) = rest.pop() {
            self.push(time, packet);
        }
    }

    fn pop(&mut self) -> Option<(u64, Packet)> {
        let (ms, data) = self.sound.pop_front()?;
        self.bytes -= data.len();
        Some((ms, Packet::Sound(data)))
    }
}

// A first reconnect can keep both tracks. Hold just the opening picture
// over the queued sound. The next picture resumes the capture clock. Leave
// headroom under Ordered's one-second limit and its 48-packet audio queue.
const MAX_HOLD: Duration = Duration::from_millis(750);

struct Opening {
    origin: u64,
    first: Packet,
    second: (u64, Packet),
}

// Same overall patience (about 40 seconds of waits), with more chances
// to drain the 12-second AAC queue before the oldest music expires.
// Connection setup time is additional and can consume that budget too.
fn retry_delays(rescue_audio: bool) -> &'static [u64] {
    if rescue_audio {
        &[
            250, 500, 750, 1000, 1250, 1500, 2000, 2000, 2000, 4000, 8000, 8000, 8000,
        ]
    } else {
        &[250, 500, 1000, 2000, 4000, 8000, 8000, 8000, 8000]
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
        self.queue.discarding.store(false, Relaxed);
    }
}

impl Link<'_> {
    fn collect(&self, held: &mut Backlog) -> Result<()> {
        while let Ok(message) = self.rx.try_recv() {
            let Message::Sample(_, ms, size, packet) = message else {
                return Err(INTERRUPTED);
            };
            self.queue.bytes.fetch_sub(size, Relaxed);
            held.push(ms, packet);
        }
        Ok(())
    }

    fn opening(&self, held: &mut Backlog) -> Result<Option<Opening>> {
        self.queue.keyframe.store(true, Relaxed);
        let start = Instant::now();
        let mut key: Option<(u64, Packet)> = None;
        loop {
            let status = self.progress.read();
            if self.queue.ended.load(Relaxed)
                || status.finished()
                || status == StreamStatus::Stopping
            {
                return Err(INTERRUPTED);
            }
            if start.elapsed() >= MAX_HOLD {
                return Ok(None);
            }
            let (ms, size, packet) = match self.rx.recv_timeout(Duration::from_millis(15)) {
                Ok(Message::Sample(_, ms, size, packet)) => (ms, size, packet),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                _ => return Err(INTERRUPTED),
            };
            self.queue.bytes.fetch_sub(size, Relaxed);
            if matches!(packet, Packet::Sound(_)) {
                held.push(ms, packet);
                continue;
            }
            let Some((first_ms, first)) = key else {
                if matches!(packet, Packet::Picture { avcc: Some(_), .. }) {
                    key = Some((ms, packet));
                }
                continue;
            };
            let origin = held
                .sound
                .front()
                .map_or(first_ms, |(t, _)| first_ms.min(*t));
            let latest = held.sound.back().map_or(ms, |(t, _)| ms.max(*t));
            if ms <= first_ms || Duration::from_millis(latest - origin) > MAX_HOLD {
                return Ok(None);
            }
            return Ok(Some(Opening {
                origin,
                first,
                second: (ms - origin, packet),
            }));
        }
    }

    fn reconnect(&mut self, preserve: bool, held: &mut Backlog) -> Result<Broadcast> {
        self.healthy = None;
        let delays = retry_delays(self.queue.rescue_audio);
        loop {
            let &delay = delays.get(self.attempts as usize).ok_or(EXHAUSTED)?;
            self.attempts += 1;
            // A quick first reconnect can keep video. After a failed
            // attempt, use the opted-in AAC track to drain the outage.
            self.audio_only |= self.queue.rescue_audio && self.attempts > 1;
            self.progress
                .reconnect(self.attempts, delays.len() as u8, self.audio_only)?;
            let keep = preserve && self.attempts == 1;
            let discard_picture = !keep || self.audio_only;
            self.queue.discarding.store(discard_picture, Relaxed);
            let wait = if keep { 0 } else { delay };
            let due = Instant::now() + Duration::from_millis(wait);
            loop {
                if self.queue.ended.load(Relaxed)
                    || self.progress.read().finished()
                    || self.progress.read() == StreamStatus::Stopping
                {
                    return Err(INTERRUPTED);
                }
                if discard_picture && self.queue.rescue_audio {
                    self.collect(held)?;
                }
                if Instant::now() >= due {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            match Broadcast::open_tracks(
                self.dest.clone(),
                self.audio,
                self.audio_only,
                self.progress.clone(),
            ) {
                Ok(stream) => {
                    if discard_picture && self.queue.rescue_audio {
                        self.collect(held)?;
                    }
                    self.queue.discarding.store(false, Relaxed);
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
    fn time(&mut self, audio_only: bool, at: Instant, ms: u64, packet: &Packet) -> Option<u64> {
        if self.after.is_some_and(|cut| at < cut)
            || audio_only && matches!(packet, Packet::Picture { .. })
        {
            return None;
        }
        if self.origin.is_none() {
            if !audio_only && !matches!(packet, Packet::Picture { avcc: Some(_), .. }) {
                return None;
            }
            self.origin = Some(ms);
        }
        ms.checked_sub(self.origin?)
    }
}

pub(super) fn publish(
    dest: Destination,
    audio: Option<AacRate>,
    progress: &Progress,
    queue: &Queue,
    rx: mpsc::Receiver<Message>,
) -> Result<()> {
    let next = || rx.recv_timeout(Duration::from_secs(5)).ok();
    let Some(first @ Message::Sample(..)) = next() else {
        return Err("No media to send. Check your inputs.");
    };
    let fallback = queue.rescue_audio;
    let mut stream = Broadcast::open(dest.clone(), audio, progress.clone())?;
    let mut link = Link {
        dest,
        audio,
        progress,
        queue,
        rx: &rx,
        audio_only: false,
        attempts: 0,
        healthy: None,
    };
    // The very first connection retains the original encoder priming.
    let mut epoch = Epoch {
        origin: Some(0),
        after: None,
    };
    let mut restoring = false;
    for message in std::iter::once(first).chain(std::iter::from_fn(next)) {
        let status = progress.read();
        if status == StreamStatus::Stopping {
            return stream.stop_sending();
        }
        if status.finished() {
            return Err(INTERRUPTED);
        }
        let Message::Sample(at, ms, size, packet) = message else {
            return stream.finish();
        };
        queue.bytes.fetch_sub(size, Relaxed);
        if link.audio_only {
            restoring |= progress.take_restore_request();
        }
        // Keep transmitting music until a picture can actually start a
        // decodable new stream. Do not spend a whole GOP waiting off air.
        let restore = restoring
            && matches!(packet, Packet::Picture { avcc: Some(_), .. })
            && at.elapsed() < Duration::from_millis(200);
        let Some(relative) = epoch.time(link.audio_only && !restore, at, ms, &packet) else {
            queue.sent.fetch_max(ms, Relaxed);
            continue;
        };
        let old = at.elapsed();
        let established = matches!(status, StreamStatus::Sending | StreamStatus::AudioOnly);
        let switch = established
            && fallback
            && !link.audio_only
            && (old >= SHED_VIDEO || stream.picture_starved(relative, &packet));
        let mut handover = None;
        let problem = if switch || restore {
            if restore || matches!(packet, Packet::Sound(_)) {
                handover = Some(packet);
            }
            None
        } else if old > MAX_AGE {
            if fallback && matches!(packet, Packet::Sound(_)) {
                handover = Some(packet);
            }
            Some(STALE)
        } else {
            match stream.push(relative, packet) {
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
            && (!(established || matches!(status, StreamStatus::Reconnecting { .. }))
                || !(retryable(reason) || reason == STALE))
        {
            return Err(reason);
        }
        // take_sound returns only the AAC still waiting for pictures.
        // A failed write itself may already have reached the receiver.
        let base = ms - relative;
        let mut held = Backlog::default();
        if fallback {
            for (time, packet) in stream.take_sound() {
                held.push(base + time, packet);
            }
            if !restore && let Some(packet) = handover.take() {
                held.push(ms, packet);
            }
        }
        drop(stream);
        link.audio_only = !restore
            && (link.audio_only
                || switch
                || fallback && problem.is_some_and(|e| e == STALE || studio_stream::congested(e)));
        restoring = false;
        // A deliberate track change starts a new connection immediately,
        // even if a previous outage cleared less than ten seconds ago.
        // Actual failures still share the retry budget across short flaps.
        if switch || restore {
            link.attempts = 0;
        }
        loop {
            stream = link.reconnect(switch || restore, &mut held)?;
            epoch = Epoch::default();
            let mut failed = false;
            let quick = !link.audio_only && fallback && !restore;
            if quick {
                let Some(opening) = link.opening(&mut held)? else {
                    // Even a successful handshake can be too slow for an
                    // A/V restart. Use the next audio-only attempt instead.
                    drop(stream);
                    continue;
                };
                epoch.origin = Some(opening.origin);
                stream.push(0, opening.first)?;
                stream.push(opening.second.0, opening.second.1)?;
            }
            if link.audio_only || quick {
                // Keep the original spacing. Drain at network speed without
                // time-stretching, re-encoding or re-sending ambiguous bytes.
                while let Some((time, packet)) = held.pop() {
                    let origin = *epoch.origin.get_or_insert(time);
                    if let Err(e) =
                        stream.push(time.checked_sub(origin).ok_or(INTERRUPTED)?, packet)
                    {
                        if !retryable(e) {
                            return Err(e);
                        }
                        failed = true;
                        break;
                    }
                    queue.sent.fetch_max(time, Relaxed);
                }
            } else if restore && link.attempts == 1 && at.elapsed() < MAX_AGE {
                epoch.origin = Some(ms);
                if let Err(e) = stream.push(0, handover.take().ok_or(INTERRUPTED)?) {
                    if !retryable(e) {
                        return Err(e);
                    }
                    failed = true;
                }
            } else {
                epoch.after = Some(Instant::now());
            }
            if !failed {
                break;
            }
            if quick {
                held.reclaim(epoch.origin.ok_or(INTERRUPTED)?, stream.take_sound());
            }
            drop(stream);
        }
        queue.sent.fetch_max(ms, Relaxed);
    }
    Err(INTERRUPTED)
}

#[cfg(test)]
mod tests {
    use super::*;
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
            queue.discarding.store(true, Relaxed);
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
        held.push(first_audio, Packet::Sound(vec![1]));
        let picture = |key: bool, n| Packet::Picture {
            avcc: key.then(|| vec![1]),
            data: vec![n],
        };
        owner.offer(934, picture(false, 1)).unwrap();
        owner
            .offer(first_audio + 21, Packet::Sound(vec![2]))
            .unwrap();
        owner.offer(967, picture(true, 2)).unwrap();
        owner
            .offer(first_audio + 43, Packet::Sound(vec![3]))
            .unwrap();
        if end {
            owner.end();
            assert!(matches!(link.opening(&mut held), Err(INTERRUPTED)));
            return (None, held);
        }
        owner.offer(second_picture, picture(false, 3)).unwrap();
        let opening = link.opening(&mut held).unwrap();
        assert!(owner.take_keyframe_request());
        assert!(!owner.take_keyframe_request());
        assert_eq!(queue.bytes.load(Relaxed), 0);
        assert_eq!(
            held.sound,
            [
                (first_audio, vec![1]),
                (first_audio + 21, vec![2]),
                (first_audio + 43, vec![3])
            ]
        );
        (opening, held)
    }

    #[test]
    fn quick_reconnect_holds_one_fresh_picture_over_unmodified_music() {
        let (opening, _) = quick_opening(625, 1000, false);
        let opening = opening.unwrap();
        assert_eq!(opening.origin, 625);
        assert!(matches!(opening.first, Packet::Picture { avcc: Some(_), data } if data == [2]));
        assert!(
            matches!(opening.second, (375, Packet::Picture { avcc: None, data }) if data == [3])
        );
        // If audio starts after the keyframe it must not move video later.
        let (opening, _) = quick_opening(978, 1034, false);
        assert_eq!(opening.unwrap().origin, 967);
    }

    #[test]
    fn slow_rejoins_retain_the_sound_for_audio_only_and_stop_cancels_the_wait() {
        assert!(quick_opening(250, 1000, false).0.is_some());
        assert!(quick_opening(249, 1000, false).0.is_none());
        assert!(quick_opening(625, 967, false).0.is_none());
        quick_opening(625, 1000, true);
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
