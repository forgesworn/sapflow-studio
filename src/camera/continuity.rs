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
    // Unknown is not recovery. Keep a fault latched until the corresponding
    // writer, input or receiver supplies positive evidence of movement.
    fn observe(&mut self, flags: [Option<bool>; 10], now: Instant, mut log: impl FnMut(&str)) {
        let mut current = self.flags;
        for (i, observed) in flags.into_iter().enumerate() {
            if let Some(on) = observed {
                current = (current & !(1 << i)) | (u16::from(on) << i);
            }
        }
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

fn wav_motion(
    master: Option<MasterStatus>,
    failed: bool,
    frames: u64,
    running: bool,
) -> Option<bool> {
    (master == Some(MasterStatus::Writing) && !failed && frames > 0).then_some(!running)
}

fn return_motion(state: Option<ListenState>) -> Option<bool> {
    match state {
        Some(ListenState::Stalled) => Some(true),
        Some(
            ListenState::Stereo
            | ListenState::LeftQuiet
            | ListenState::RightQuiet
            | ListenState::Quiet,
        ) => Some(false),
        _ => None,
    }
}

fn stream_fault(state: Option<StreamStatus>) -> Option<bool> {
    match state {
        Some(StreamStatus::Failed(_)) => Some(true),
        Some(StreamStatus::Sending | StreamStatus::AudioOnly) => Some(false),
        _ => None,
    }
}

fn srt_state(state: StreamStatus) -> (&'static str, Color32) {
    match state {
        StreamStatus::Starting => ("Connecting", DIM),
        StreamStatus::Sending => ("Sending", TEAL),
        StreamStatus::AudioOnly => ("Ack", TEAL),
        StreamStatus::Reconnecting { .. } => ("Retrying", GOLD),
        StreamStatus::Failed(_) => ("Failed", GOLD),
        StreamStatus::Stopping => ("Stopping", DIM),
        _ => ("Stopped", DIM),
    }
}

impl Camera {
    pub(super) fn note_incidents(&mut self) {
        if !self.can_mark() {
            return;
        }
        let session = self.session.as_mut().unwrap();
        #[cfg(target_os = "macos")]
        let video_stopped = false;
        #[cfg(not(target_os = "macos"))]
        let video_stopped = self.status.video_error.is_some();
        let missing = (!self.status.camera_switching())
            .then_some(self.status.camera_absent() || video_stopped);
        let stream = session.stream_status();
        let master = session.master_status();
        let drive = session.drive();
        let failed =
            drive.failed || drive.overflow || matches!(master, Some(MasterStatus::Failed(_)));
        let flags = [
            missing,
            self.status.has_audio().then_some(self.health.stalled()),
            wav_motion(
                master,
                failed,
                session.wav_frames(),
                self.health.wav_running(),
            ),
            (failed || master == Some(MasterStatus::Writing) && self.health.wav_running())
                .then_some(failed),
            session
                .backup()
                .and_then(|b| (b.failed() || b.frames > 0).then_some(b.failed())),
            Some(matches!(stream, Some(StreamStatus::Reconnecting { .. }))),
            Some(matches!(stream, Some(StreamStatus::AudioOnly))),
            stream_fault(stream),
            return_motion(self.listener.as_ref().map(|l| l.state())),
            stream_fault(session.secondary_status()),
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
        } else if !self.status.finished() && self.health.stalled() {
            ("Stalled", GOLD)
        } else if self.status.finished() {
            ("Ended", DIM)
        } else if self.status.soundcheck.dc_offset() {
            ("DC offset", GOLD)
        } else if self
            .health
            .alerts
            .latest
            .is_some_and(|w| w.recovered_ms.is_none())
            || self.health.alerts.waiting
        {
            ("Quiet", GOLD)
        } else if session.mix_status().raw_clips.contains(&true) {
            ("Clipped", GOLD)
        } else if self.status.soundcheck.frames == 0 {
            ("Checking", DIM)
        } else {
            ("Moving", TEAL)
        };
        let backup = match session.backup() {
            None => ("Off", DIM),
            Some(b) if b.failed() || (self.status.finished() && !b.saved()) => ("Failed", GOLD),
            Some(b) => match crate::backup::drive_warning(&b) {
                Some(message) => (message, GOLD),
                None if b.check_timing => ("Timing", GOLD),
                None if b.saved() => ("Saved", TEAL),
                None if b.frames == 0 => ("Starting", DIM),
                None => ("Writing", TEAL),
            },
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
        let secondary = session.secondary_status().map(srt_state);
        let cells = [
            ("Input", input),
            ("Main WAV", wav),
            ("Backup", backup),
            ("Stream", stream),
            (source, returned),
        ]
        .into_iter()
        .chain(secondary.map(|state| ("SRT audio", state)));
        ui.columns(5 + usize::from(secondary.is_some()), |columns| {
            for (column, (name, (state, colour))) in columns.iter_mut().zip(cells) {
                column.label(RichText::new(name).small().color(DIM));
                column
                    .add(Label::new(RichText::new(state).color(colour).strong()).truncate())
                    .on_hover_text(if name == "SRT audio" && state == "Ack" {
                        "SRT receiver acknowledged audio. Check the audience return separately."
                    } else {
                        state
                    });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_return_and_failed_writer_are_not_recoveries() {
        let mut incidents = Incidents::default();
        let mut flags = [None; 10];
        let mut out = vec![];
        let now = Instant::now();
        flags[2] = wav_motion(Some(MasterStatus::Writing), false, 48_000, false);
        flags[8] = return_motion(Some(ListenState::Stalled));
        flags[9] = stream_fault(Some(StreamStatus::Failed("offline")));
        incidents.observe(flags, now, |event| out.push(event.to_owned()));
        for state in [
            None,
            Some(ListenState::Unavailable),
            Some(ListenState::Checking),
        ] {
            flags[2] = wav_motion(Some(MasterStatus::Failed("disk")), true, 48_000, false);
            flags[8] = return_motion(state);
            flags[9] = stream_fault(Some(StreamStatus::Stopped));
            incidents.observe(flags, now, |event| out.push(event.to_owned()));
        }
        assert_eq!(
            out,
            ["WAV stalled", "Return stalled", "Secondary SRT failed"]
        );
        flags[2] = wav_motion(Some(MasterStatus::Writing), false, 49_000, true);
        flags[8] = return_motion(Some(ListenState::Stereo));
        flags[9] = stream_fault(Some(StreamStatus::AudioOnly));
        incidents.observe(flags, now, |event| out.push(event.to_owned()));
        assert_eq!(
            &out[3..],
            ["WAV moving", "Return moving", "Secondary SRT recovered"]
        );
        assert_eq!(srt_state(StreamStatus::AudioOnly), ("Ack", TEAL));
        assert_eq!(srt_state(StreamStatus::Failed("offline")), ("Failed", GOLD));
    }

    #[test]
    fn marks_changes_once_and_bounds_flapping() {
        let mut incidents = Incidents::default();
        let now = Instant::now();
        let mut out = vec![];
        let mut flags = [Some(false); 10];
        for missing in [false, true, true, true, false] {
            flags[0] = Some(missing);
            incidents.observe(flags, now, |event| out.push(event.to_string()));
        }
        assert_eq!(out, ["Camera lost", "Camera returned"]);
        for _ in 0..3000 {
            flags[8] = flags[8].map(|value| !value);
            incidents.observe(flags, now, |event| out.push(event.to_string()));
        }
        assert_eq!(out.len(), 12);
        assert!(out[11].contains("paused"));
        flags[7] = Some(true);
        incidents.observe(flags, now + Duration::from_secs(11), |event| {
            out.push(event.to_string())
        });
        assert_eq!(out[12], "Primary stream failed");
    }
}
