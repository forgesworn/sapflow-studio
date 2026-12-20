//! Independent confidence signals. Automatic cues use the same take clock,
//! bounded writer and backup log as operator marks. Never use a cue to infer
//! that media was delivered or that a passage is safe to publish.
use super::*;
use studio_video::ListenState;

#[derive(Default, Clone, Copy)]
pub(super) struct Incidents {
    flags: u16,
    count: u16,
    last: Option<Instant>,
    burst: u8,
}

const EVENTS: [(&str, &str); 10] = [
    ("Camera lost", "Camera returned"),
    ("Input stalled", "Input moving"),
    ("WAV stalled", "WAV moving"),
    ("Main WAV failed", "Main WAV recovered"),
    ("Backup WAV failed", "Backup WAV recovered"),
    ("Stream reconnecting", "Reconnect ended"),
    ("Stream audio only", "Audio-only period ended"),
    ("Primary stream failed", "Primary stream recovered"),
    ("Return stalled", "Return moving"),
    ("Secondary SRT failed", "Secondary SRT recovered"),
];

impl Incidents {
    fn observe(&mut self, flags: [bool; 10], now: Instant, mut log: impl FnMut(&str)) {
        let current = flags
            .into_iter()
            .enumerate()
            .fold(0u16, |bits, (i, on)| bits | (u16::from(on) << i));
        let changed = current ^ self.flags;
        self.flags = current;
        if changed == 0 {
            return;
        }
        if self
            .last
            .is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_secs(10))
        {
            self.last = Some(now);
            self.burst = 0;
        }
        for (i, (start, end)) in EVENTS.iter().enumerate() {
            if changed & (1 << i) == 0 {
                continue;
            }
            // Leave headroom in the cue queue for the performer. Chatter
            // remains visible in the live meters even when logging is capped.
            if self.count >= 512 || self.burst >= 12 {
                return;
            }
            self.count += 1;
            self.burst += 1;
            log(if self.count == 512 {
                "Automatic cue limit reached"
            } else if self.burst == 12 {
                "Repeated changes · automatic cues paused briefly"
            } else if current & (1 << i) != 0 {
                start
            } else {
                end
            });
        }
    }
}

impl Camera {
    pub(super) fn note_incidents(&mut self) {
        if !self.can_mark() {
            return;
        }
        let session = self.session.as_mut().unwrap();
        #[cfg(target_os = "macos")]
        let missing = self.status.camera_absent();
        #[cfg(not(target_os = "macos"))]
        let missing = self.status.video_error.is_some();
        let stream = session.stream_status();
        let flags = [
            missing,
            self.status.has_audio() && self.health.stalled(),
            matches!(session.master_status(), Some(MasterStatus::Writing))
                && session.wav_frames() > 0
                && !self.health.wav_running(),
            matches!(session.master_status(), Some(MasterStatus::Failed(_))),
            session.backup().is_some_and(|b| b.failed()),
            matches!(stream, Some(StreamStatus::Reconnecting { .. })),
            matches!(stream, Some(StreamStatus::AudioOnly)),
            matches!(stream, Some(StreamStatus::Failed(_))),
            self.listener
                .as_ref()
                .is_some_and(|l| l.state() == ListenState::Stalled),
            matches!(session.secondary_status(), Some(StreamStatus::Failed(_))),
        ];
        self.incidents.observe(flags, Instant::now(), |event| {
            let text = format!("Studio · {event}");
            match session.mark(&text) {
                Ok(ms) => self.marks.push((ms, text)),
                Err(_) => self.message = Some("Automatic cue incomplete. Check the take log."),
            }
        });
    }

    pub(super) fn confidence(&self, ui: &mut Ui, wav: (&str, Color32), stream: (&str, Color32)) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let input = if !self.status.has_audio() {
            ("Off", DIM)
        } else if self.status.finished() {
            ("Ended", DIM)
        } else if self.health.stalled() {
            ("Stalled", GOLD)
        } else if self
            .health
            .alerts
            .latest
            .is_some_and(|w| w.recovered_ms.is_none())
            || self.health.alerts.waiting
        {
            ("Quiet", GOLD)
        } else if self.status.soundcheck.frames == 0 {
            ("Checking", DIM)
        } else {
            ("Moving", TEAL)
        };
        let backup = match session.backup() {
            None => ("Off", DIM),
            Some(b) if b.failed() || (self.status.finished() && !b.saved()) => ("Failed", GOLD),
            Some(b) if b.saved() => ("Saved", TEAL),
            Some(b) if b.drive.slow() => ("Slow", GOLD),
            Some(b) if b.frames == 0 => ("Starting", DIM),
            Some(_) => ("Writing", TEAL),
        };
        let (source, returned) = if let Some(listener) = &self.listener {
            use ListenState::*;
            (
                if listener.is_public_programme() {
                    "Programme"
                } else {
                    "Source"
                },
                match listener.state() {
                    Stereo => ("L + R", TEAL),
                    Quiet => ("Quiet", GOLD),
                    LeftQuiet => ("Left quiet", GOLD),
                    RightQuiet => ("Right quiet", GOLD),
                    Checking => ("Checking", DIM),
                    Unavailable => ("Unknown", GOLD),
                    Stalled => ("Stalled", GOLD),
                },
            )
        } else {
            (
                "Return",
                if self.viewer.is_some() {
                    ("Waiting", DIM)
                } else {
                    ("Off", DIM)
                },
            )
        };
        ui.columns(5, |columns| {
            for (column, (name, (state, colour))) in columns.iter_mut().zip([
                ("Input", input),
                ("Main WAV", wav),
                ("Backup", backup),
                ("Stream", stream),
                (source, returned),
            ]) {
                column.label(RichText::new(name).small().color(DIM));
                column
                    .add(Label::new(RichText::new(state).color(colour).strong()).truncate())
                    .on_hover_text(state);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_changes_once_and_bounds_flapping() {
        let mut incidents = Incidents::default();
        let now = Instant::now();
        let mut out = vec![];
        let mut flags = [false; 10];
        for missing in [false, true, true, true, false] {
            flags[0] = missing;
            incidents.observe(flags, now, |event| out.push(event.to_string()));
        }
        assert_eq!(out, ["Camera lost", "Camera returned"]);
        for _ in 0..3000 {
            flags[8] = !flags[8];
            incidents.observe(flags, now, |event| out.push(event.to_string()));
        }
        assert_eq!(out.len(), 12);
        assert!(out[11].contains("paused"));
        flags[7] = true;
        incidents.observe(flags, now + Duration::from_secs(11), |event| {
            out.push(event.to_string())
        });
        assert_eq!(out[12], "Primary stream failed");
    }
}
