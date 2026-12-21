//! The operator can check the mix without arming an output. Keep input,
//! WAV and network evidence separate, even when a take ends unexpectedly.
use super::*;
use studio_audio::{ChannelRoute, Format, Signal, Soundcheck, programme::Status as MixStatus};

// Sample peak at −3 dBFS on the same scale as the live meters.
pub(super) const HEADROOM: i64 = 23198;

#[derive(Default)]
pub(super) struct Monitor {
    input: Clock,
    wav: Clock,
    segments: Clock,
    pub(super) rehearsal: Option<Format>,
    pub(super) alerts: studio_audio::Alerts,
    pub(super) banner: alerts::Banner,
}

#[derive(Default)]
struct Clock {
    frames: u64,
    changed: Option<Instant>,
}

impl Clock {
    fn observe(&mut self, frames: u64, now: Instant) {
        if frames != self.frames || self.changed.is_none() {
            self.frames = frames;
            self.changed = Some(now);
        }
    }
    fn stalled(&self) -> bool {
        self.changed.is_some_and(late)
    }
}

fn late(at: Instant) -> bool {
    at.elapsed() >= Duration::from_secs(1)
}

#[derive(Debug, PartialEq)]
pub(super) struct Advice {
    pub title: &'static str,
    pub detail: &'static str,
    pub colour: Color32,
}

pub(super) fn programme_ready(audio: bool, status: MixStatus) -> bool {
    !audio || (!status.pending && !status.saving && status.mix.is_some())
}

// The audience blend deliberately reduces peaks. Input clipping can
// therefore be real even if the final stereo meter never reaches zero dBFS.
fn review_warning(
    check: Soundcheck,
    clips: i64,
    mix: MixStatus,
    master: Option<MasterStatus>,
    drive: studio_audio::Drive,
) -> Option<Advice> {
    let (title, detail) = if drive.overflow || drive.failed {
        (
            "Main WAV incomplete",
            "Check the backup and receiver. Keep the drives connected.",
        )
    } else if matches!(master, Some(MasterStatus::CheckTiming(_))) {
        (
            "Check WAV timing",
            "Listen for gaps and check sync against the picture before using this take.",
        )
    } else if mix.audience_error {
        (
            "Check audience mic",
            "Invalid samples were muted. Listen to the programme mix.",
        )
    } else if check.dc_offset() {
        (
            "Check for DC offset",
            "Listen to the WAV and check the cable and interface.",
        )
    } else if mix::files_failed(mix) {
        (
            "Check local files",
            "Check the dry channels and pre-roll in the take folder.",
        )
    } else if mix.raw_clips.contains(&true) {
        (
            "Input clipped before mixing",
            "Check the individual channel gains and listen for distortion.",
        )
    } else if clips > 0 || check.peaks.into_iter().any(|level| level >= 32768) {
        (
            "Check for clipping",
            "Listen to the loudest passages for distortion.",
        )
    } else {
        return None;
    };
    Some(Advice {
        title,
        detail,
        colour: GOLD,
    })
}

fn current_signal_fault(check: Soundcheck, format: Option<Format>) -> bool {
    check.dc_offset()
        || format.is_some_and(|f| {
            matches!(
                check.signal(f),
                Signal::Quiet | Signal::LeftOnly | Signal::RightOnly | Signal::Cancelling
            )
        })
}

fn rehearsal_picture_ok(status: Status) -> bool {
    #[cfg(target_os = "macos")]
    if status.camera_losses > 0
        || status.holding_frames > 0
        || status.camera_switching()
        || status.camera_absent()
    {
        return false;
    }
    status.movie_error().is_none()
}

fn assess(
    check: Soundcheck,
    format: Option<Format>,
    stale: bool,
    take: bool,
    pattern: bool,
    dual_mono: bool,
) -> Advice {
    use Signal::*;
    let [l, r] = check.peaks;
    let (title, detail, colour) = if let Some(format) = format {
        // Dual mono is written and streamed as two identical channels.
        // Keep fault detection on the actual stereo output, including loss
        // of one side. Only a healthy pair changes its interpretation.
        let signal = match check.signal(format) {
            Both | Matched if dual_mono => Mono,
            other => other,
        };
        if stale {
            (
                "Audio input stalled",
                "Check the mixer connection. The meters have stopped updating.",
                GOLD,
            )
        } else if l.max(r) >= 32768
            // A held clip stays visible by the meter. Give later signal
            // loss or cancellation priority in the live advice.
            && !(take && current_signal_fault(check, Some(format)))
        {
            let side = match (l >= 32768, r >= 32768, format.channels) {
                (_, _, 1) => "Mono input clipped",
                (true, true, _) => "Both channels clipped",
                (true, _, _) => "Left channel clipped",
                _ => "Right channel clipped",
            };
            (
                side,
                if take {
                    "Lower the input gain. Check the recording for distortion."
                } else {
                    "Lower the gain at the mixer, then check again."
                },
                GOLD,
            )
        } else if check.dc_offset() {
            (
                "Check for DC offset",
                "A channel is holding a high, nearly constant level. Listen on headphones and check the cable and interface.",
                GOLD,
            )
        } else {
            match signal {
                Listening => ("Listening…", "Play the loudest part of the set.", DIM),
                Quiet => (
                    "Very quiet",
                    "Play a signal. Check the mixer output and input selection.",
                    GOLD,
                ),
                LeftOnly => (
                    "Right channel quiet",
                    "Check the right cable, pan and mixer routing.",
                    GOLD,
                ),
                RightOnly => (
                    "Left channel quiet",
                    "Check the left cable, pan and mixer routing.",
                    GOLD,
                ),
                Cancelling => (
                    "Sound may cancel in mono",
                    "Check cable polarity and listen to the mix in mono.",
                    GOLD,
                ),
                Matched => (
                    "Left and right match",
                    "For stereo, check the mixer routing. This may be intentional mono.",
                    GOLD,
                ),
                Both if pattern => (
                    "Both test tones active",
                    "Select your camera and mixer to check the gig sound.",
                    TEAL,
                ),
                Mono | Both if l.max(r) >= HEADROOM => (
                    "Little headroom",
                    "Peaks reached −3 dBFS. Leave room for louder passages.",
                    GOLD,
                ),
                Mono if dual_mono => (
                    "Dual mono active",
                    "The selected mix goes to both sides. Check it on headphones.",
                    TEAL,
                ),
                Mono => (
                    "Mono input active",
                    "The stream sends the same mix to both channels.",
                    TEAL,
                ),
                Both if take => (
                    "Both channels active",
                    "Monitor the mix on headphones and check the receiver.",
                    TEAL,
                ),
                Both => (
                    "Both channels active",
                    "Try the loudest passage, then listen to a private rehearsal.",
                    TEAL,
                ),
            }
        }
    } else {
        (
            "No audio selected",
            if take {
                "This take has no sound."
            } else {
                "Choose Change inputs and select your mixer to include sound."
            },
            GOLD,
        )
    };
    Advice {
        title,
        detail,
        colour,
    }
}

impl Monitor {
    pub(super) fn update(&mut self, status: Status, session: &Session) {
        self.alerts = session.alerts();
        let now = Instant::now();
        if status.has_audio() {
            self.input.observe(status.soundcheck.frames, now);
        }
        if status.error().is_some()
            || self.input.stalled()
            || status.soundcheck.dc_offset()
            || mix::failed(session.mix_status())
            || status.clips > 0
        {
            self.rehearsal = None;
        }
        if let Some(StreamStatus::Receiving(segments)) = session.stream_status() {
            self.segments.observe(segments, now);
        }
        if session.master_status().is_some() {
            self.wav.observe(session.wav_frames(), now);
        }
    }

    pub(super) fn next(&mut self, status: Status, session: Option<&Session>) {
        if let Some(s) = session.filter(|s| s.folder().is_some()) {
            // A completed local test is evidence about those inputs only.
            self.rehearsal = status.audio_format().filter(|format| {
                status.finished()
                    && status.error().is_none()
                    && rehearsal_picture_ok(status)
                    && s.alerts().count == 0
                    && !s.alerts().waiting
                    && review_warning(
                        status.soundcheck,
                        status.clips,
                        s.mix_status(),
                        s.master_status(),
                        s.drive(),
                    )
                    .is_none()
                    && s.backup().is_none_or(|b| b.saved() && !b.check_timing)
                    && status.soundcheck.heard_all(*format)
                    && matches!(s.master_status(), Some(MasterStatus::Saved(n)) if n > 0)
                    && matches!(s.stream_status(), Some(StreamStatus::Saved(n)) if n > 0)
            });
        }
        self.alerts = Default::default();
        self.banner = Default::default();
        self.input = Clock::default();
        self.wav = Clock::default();
        self.segments = Clock::default();
    }

    pub(super) fn stalled(&self) -> bool {
        self.input.stalled()
    }

    pub(super) fn wav_ms(&self, format: Format) -> u64 {
        self.wav.frames * 1000 / u64::from(format.rate)
    }

    pub(super) fn wav_running(&self) -> bool {
        self.wav.frames > 0 && !self.wav.stalled()
    }

    fn wav_state(&self, status: Option<MasterStatus>, audio: bool) -> (&'static str, Color32) {
        match status {
            Some(MasterStatus::Writing) if self.wav.stalled() => ("Write stalled", GOLD),
            Some(MasterStatus::Writing) if self.wav.frames == 0 => ("Starting…", DIM),
            Some(MasterStatus::Writing) => ("Recording", TEAL),
            Some(MasterStatus::Saved(_)) => ("Saved", TEAL),
            Some(MasterStatus::CheckTiming(_)) => ("Check timing", GOLD),
            Some(MasterStatus::Failed(_)) => ("Failed", GOLD),
            None if audio => ("Not started", DIM),
            None => ("Off", DIM),
        }
    }

    fn stream_state(
        &self,
        stream: Option<StreamStatus>,
        last: Option<Instant>,
        take: bool,
    ) -> (&'static str, Color32) {
        use StreamStatus::*;
        match stream {
            Some(Starting) => ("Starting…", DIM),
            // Private reception advances in complete segments, not packets.
            Some(Receiving(_))
                if self
                    .segments
                    .changed
                    .is_some_and(|at| at.elapsed() >= Duration::from_secs(3)) =>
            {
                ("Waiting for segment", GOLD)
            }
            Some(Receiving(0)) => ("Waiting for segment", DIM),
            Some(Receiving(_)) => ("Rehearsing", TEAL),
            Some(Reconnecting { .. }) => ("Reconnecting…", GOLD),
            Some(Sending | AudioOnly) if last.is_none_or(late) => ("Waiting for network", GOLD),
            Some(Sending) => ("Sending", TEAL),
            Some(AudioOnly) => ("Audio only", GOLD),
            Some(Sent) => ("Sent", TEAL),
            Some(Stopping) => ("Stopping…", DIM),
            Some(Stopped) => ("Stopped", DIM),
            Some(Saved(_)) => ("Received", TEAL),
            Some(Failed(_)) => ("Failed", GOLD),
            None if take => ("Off", DIM),
            None => ("Untested", DIM),
        }
    }
}

impl Camera {
    pub(super) fn programme(&self) -> MixStatus {
        self.session
            .as_ref()
            .map(Session::mix_status)
            .unwrap_or_default()
    }

    pub(super) fn audio_review(&self) -> Option<Advice> {
        let session = self.session.as_ref()?;
        review_warning(
            self.status.soundcheck,
            self.status.clips,
            session.mix_status(),
            session.master_status(),
            session.drive(),
        )
    }

    pub(super) fn main_failed(&self) -> bool {
        self.session.as_ref().is_some_and(|session| {
            let drive = session.drive();
            drive.failed
                || drive.overflow
                || matches!(session.master_status(), Some(MasterStatus::Failed(_)))
        })
    }

    pub(super) fn main_running(&self) -> bool {
        self.session.as_ref().and_then(Session::master_status) == Some(MasterStatus::Writing)
            && !self.main_failed()
            && self.health.wav_running()
    }

    pub(super) fn mix(&self) -> Advice {
        let s = self.status;
        let take = self.has_take();
        if self.main_failed() {
            return Advice {
                title: "Main WAV incomplete",
                detail: if let Some(b) = self.session.as_ref().and_then(Session::backup)
                    && !b.failed()
                {
                    if b.saved() && b.check_timing {
                        "Backup saved. Check its timing against the picture."
                    } else if b.saved() {
                        "Backup saved. Listen through the end of the take."
                    } else {
                        "Watch the backup and stream. Keep both drives connected."
                    }
                } else {
                    "Check the movie soundtrack and receiver. Recover the WAV after stopping."
                },
                colour: GOLD,
            };
        }
        if let Some(issue) = s.movie_error()
            && (s.finished() || !self.health.stalled())
        {
            return Advice {
                title: match self.session.as_ref().and_then(Session::master_status) {
                    Some(MasterStatus::Saved(_)) => "WAV saved",
                    Some(MasterStatus::Writing) if self.main_running() => "WAV recording continues",
                    _ => "Local video incomplete",
                },
                detail: issue,
                colour: GOLD,
            };
        }
        if s.finished() && s.error().is_some() {
            return Advice {
                title: "Capture interrupted",
                detail: "Check the input and any saved files before using this take.",
                colour: GOLD,
            };
        }
        if s.finished() && self.health.alerts.waiting {
            return Advice {
                title: "No sustained sound detected",
                detail: "Check the input selection and listen to the WAV.",
                colour: GOLD,
            };
        }
        if s.finished() && self.health.alerts.count > 0 {
            return Advice {
                title: "Check the quiet passages",
                detail: "Listen to the WAV at the marked times before using this take.",
                colour: GOLD,
            };
        }
        if s.finished()
            && let Some(advice) = self.audio_review()
        {
            return advice;
        }
        if s.finished() && s.has_audio() && s.clips == 0 {
            return Advice {
                title: "Take finished",
                detail: "Listen to the beginning, loudest passage and end of the take.",
                colour: DIM,
            };
        }
        if self.stopping() && !s.finished() {
            return Advice {
                title: "Finishing take…",
                detail: "Keep Studio open while the files are saved.",
                colour: DIM,
            };
        }
        if !self.health.stalled()
            && let Some(last) = self.health.alerts.latest
            && last.recovered_ms.is_none()
        {
            return Advice {
                title: "Low signal in the WAV",
                detail: "Listen to the mixer on headphones. Check the receiver separately.",
                colour: GOLD,
            };
        }
        let programme = self.programme();
        if !take && !s.finished() && !programme_ready(s.has_audio(), programme) {
            return Advice {
                title: "Checking programme mix…",
                detail: "Wait for the selected channels before recording or sending.",
                colour: GOLD,
            };
        }
        let current = assess(
            s.soundcheck,
            s.audio_format(),
            !s.finished() && self.health.stalled(),
            take,
            self.video.is_none(),
            programme
                .mix
                .is_some_and(|mix| matches!(mix.route, ChannelRoute::Mono(_))),
        );
        // Input clips latch for the whole take. Keep them by the meters,
        // without replacing current dropouts, DC or mono cancellation.
        if !s.finished()
            && !self.health.stalled()
            && !current_signal_fault(s.soundcheck, s.audio_format())
            && mix::failed(programme)
            && let Some(warning) = self.audio_review()
        {
            return warning;
        }
        current
    }

    pub(super) fn rehearsed(&self) -> bool {
        !self.has_take()
            && self.health.rehearsal.is_some()
            && self.health.rehearsal == self.status.audio_format()
            && !self.health.stalled()
            && self.status.error().is_none()
            && self.audio_review().is_none()
            && programme_ready(self.status.has_audio(), self.programme())
    }

    pub(super) fn check_panel(&mut self, ui: &mut Ui) {
        let take = self.has_take();
        let advice = self.mix();
        let finished = self.status.finished();
        let session = self.session.as_ref().unwrap();
        let drive = session.drive();
        let wav = if drive.failed || drive.overflow {
            ("Incomplete", GOLD)
        } else if session.master_status() == Some(MasterStatus::Writing)
            && drive.low_seconds.is_some()
        {
            ("Low space", GOLD)
        } else {
            self.health
                .wav_state(session.master_status(), self.status.has_audio())
        };
        let stream = if self.status.short_rehearsal(session.stream_status()) {
            ("Short copy", GOLD)
        } else {
            self.health
                .stream_state(session.stream_status(), session.last_sent(), take)
        };
        let rehearsed = self.rehearsed();
        let mut reset = false;
        Frame::NONE
            .fill(PANEL)
            .corner_radius(7)
            .inner_margin(Margin::symmetric(13, 9))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 4.;
                ui.horizontal(|ui| {
                    tag(ui, if take { "TAKE AUDIO" } else { "SOUNDCHECK" }, BLUE);
                    ui.label(
                        RichText::new(advice.title)
                            .color(advice.colour)
                            .size(16.)
                            .strong(),
                    );
                    if !take && !finished && self.status.has_audio() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            reset = ui
                                .button("Check again")
                                .on_hover_text(
                                    "Clear held peaks and listen again with the same inputs.",
                                )
                                .clicked();
                        });
                    }
                });
                ui.colored_label(DIM, advice.detail);
                if take {
                    self.confidence(ui, wav, stream);
                    return;
                }
                ui.horizontal(|ui| {
                    if rehearsed {
                        ui.strong("Last rehearsal");
                        ui.colored_label(TEAL, "WAV saved   ·   Stream received");
                    } else {
                        ui.strong(if session.backup().is_some() {
                            "Main WAV"
                        } else {
                            "24-bit WAV"
                        });
                        ui.colored_label(wav.1, wav.0);
                        if let Some(b) = session.backup() {
                            ui.add_space(8.);
                            backup::show(ui, &b, session.stopping());
                        }
                        ui.add_space(8.);
                        ui.strong("Stream");
                        ui.colored_label(stream.1, stream.0);
                    }
                });
            });
        if reset {
            self.reset_soundcheck();
        }
    }
    pub(super) fn reset_soundcheck(&mut self) {
        self.session.as_mut().unwrap().reset_soundcheck();
        self.health.input = Clock::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alerts_name_the_quiet_or_clipped_side_and_clear_only_in_preview() {
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let read = |[l, r]: [f32; 2]| {
            let mut check = Soundcheck::default();
            check
                .observe(format, [l, r, -l, -r].into_iter().cycle().take(96000))
                .unwrap();
            check
        };
        let assess = |s, fmt, stale, take| super::assess(s, fmt, stale, take, false, false);
        assert_eq!(
            super::assess(read([0.75, 0.25]), Some(format), false, false, true, false).title,
            "Both test tones active"
        );
        for (samples, label) in [
            ([0., 0.], "Very quiet"),
            ([0.1, 0.], "Right channel quiet"),
            ([0., 0.1], "Left channel quiet"),
            ([0.2, 0.2], "Left and right match"),
            ([0.2, -0.2], "Sound may cancel in mono"),
            ([0.8, 0.2], "Little headroom"),
            ([0.1, -1.], "Right channel clipped"),
            ([-1., 0.2], "Left channel clipped"),
            ([1., 1.], "Both channels clipped"),
        ] {
            let advice = assess(read(samples), Some(format), false, false);
            assert_eq!(advice.title, label);
            assert_eq!(advice.colour, GOLD);
        }
        let mut clipped = read([1., 0.1]);
        clipped
            .observe(format, [0., 0.1, 0., -0.1].into_iter().cycle().take(192000))
            .unwrap();
        assert_eq!(
            assess(clipped, Some(format), false, true).title,
            "Left channel quiet"
        );
        assert_eq!(clipped.peaks[0], 32768);
        let mix = read([0.1, 0.3]);
        assert_eq!(assess(mix, Some(format), false, true).colour, TEAL);
        assert_eq!(
            assess(mix, Some(format), true, false).title,
            "Audio input stalled"
        );
        assert_eq!(assess(mix, None, false, false).title, "No audio selected");
        assert!(
            assess(read([1., 0.3]), Some(format), false, true)
                .detail
                .contains("distortion")
        );
    }

    #[test]
    fn sustained_hot_dc_prompts_a_wiring_check_in_preview_and_during_a_take() {
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let mut check = Soundcheck::default();
        check
            .observe(format, [0.9, 0.9].into_iter().cycle().take(96000))
            .unwrap();
        assert!(!check.heard_all(format));
        for take in [false, true] {
            let advice = assess(check, Some(format), false, take, false, true);
            assert_eq!(advice.title, "Check for DC offset");
            assert_eq!(advice.colour, GOLD);
        }
        check.observe(format, [1., 0.].into_iter()).unwrap();
        assert_eq!(
            assess(check, Some(format), false, false, false, false).title,
            "Left channel clipped"
        );
    }

    #[test]
    fn intentional_dual_mono_preserves_headroom_and_stereo_fault_warnings() {
        let format = Format {
            rate: 48000,
            channels: 2,
        };
        let advice = |[l, r]: [f32; 2], dual| {
            let mut check = Soundcheck::default();
            check
                .observe(format, [l, r, -l, -r].into_iter().cycle().take(96000))
                .unwrap();
            assess(check, Some(format), false, false, true, dual)
        };
        assert_eq!(advice([0.2, 0.2], false).title, "Left and right match");
        assert_eq!(advice([0.2, 0.2], true).title, "Dual mono active");
        assert_eq!(advice([0.8, 0.8], true).title, "Little headroom");
        assert_eq!(advice([1., 1.], true).title, "Both channels clipped");
        assert_eq!(advice([0.1, 0.], true).title, "Right channel quiet");
        assert_eq!(advice([0.1, -0.1], true).title, "Sound may cancel in mono");
    }

    #[test]
    fn finished_take_review_cannot_hide_input_or_writer_faults() {
        let mut check = Soundcheck::default();
        let mut mix = MixStatus::default();
        let good = Some(MasterStatus::Saved(48000));
        let mut drive = studio_audio::Drive::default();
        assert!(review_warning(check, 0, mix, good, drive).is_none());
        mix.raw_clips[2] = true;
        assert_eq!(
            review_warning(check, 0, mix, good, drive).unwrap().title,
            "Input clipped before mixing"
        );
        mix.audience_error = true;
        assert_eq!(
            review_warning(check, 0, mix, good, drive).unwrap().title,
            "Check audience mic"
        );
        mix.audience_error = false;
        check
            .observe(
                Format {
                    rate: 48000,
                    channels: 2,
                },
                [0.8, 0.8].into_iter().cycle().take(96000),
            )
            .unwrap();
        assert_eq!(
            review_warning(check, 0, mix, good, drive).unwrap().title,
            "Check for DC offset"
        );
        assert_eq!(
            review_warning(check, 0, mix, Some(MasterStatus::CheckTiming(48000)), drive)
                .unwrap()
                .title,
            "Check WAV timing"
        );
        drive.overflow = true;
        assert_eq!(
            review_warning(check, 0, mix, good, drive).unwrap().title,
            "Main WAV incomplete"
        );
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn a_holding_picture_does_not_certify_the_rehearsed_camera() {
        let mut status = Status::default();
        assert!(rehearsal_picture_ok(status));
        status.holding_frames = 3;
        assert!(!rehearsal_picture_ok(status));
        status.holding_frames = 0;
        status.camera_losses = 1;
        assert!(!rehearsal_picture_ok(status));
    }

    #[test]
    fn preparation_waits_for_new_channels_and_previous_writers() {
        let mut status = MixStatus::default();
        assert!(programme_ready(false, status));
        assert!(!programme_ready(true, status));
        status.mix = Some(studio_audio::programme::Mix::new(2).unwrap());
        assert!(programme_ready(true, status));
        status.pending = true;
        assert!(!programme_ready(true, status));
        status.pending = false;
        status.saving = true;
        assert!(!programme_ready(true, status));
    }

    #[test]
    fn input_disk_and_network_have_independent_evidence() {
        let mut health = Monitor::default();
        let now = Instant::now();
        let earlier = now - Duration::from_secs(2);
        let writing = Some(MasterStatus::Writing);
        health.input.observe(48000, earlier);
        health.wav.observe(0, now);
        assert!(health.stalled());
        assert_eq!(health.wav_state(writing, true).0, "Starting…");
        health.input.observe(49000, now);
        health.wav.observe(48000, earlier);
        health.wav.observe(48000, now);
        assert!(!health.stalled());
        assert_eq!(health.wav_state(writing, true), ("Write stalled", GOLD));
        health.wav.observe(49000, now);
        assert_eq!(health.wav_state(writing, true), ("Recording", TEAL));
        health.segments.observe(1, earlier - Duration::from_secs(2));
        assert_eq!(
            health.stream_state(Some(StreamStatus::Receiving(1)), None, true),
            ("Waiting for segment", GOLD)
        );
        health.segments.observe(2, now);
        assert_eq!(
            health.stream_state(Some(StreamStatus::Receiving(2)), None, true),
            ("Rehearsing", TEAL)
        );
        let sending = Some(StreamStatus::Sending);
        assert_eq!(
            health.stream_state(sending, Some(earlier), true),
            ("Waiting for network", GOLD)
        );
        assert_eq!(
            health.stream_state(sending, Some(now), true),
            ("Sending", TEAL)
        );
        assert_eq!(
            health.stream_state(Some(StreamStatus::Failed("refused")), Some(now), true),
            ("Failed", GOLD)
        );
        assert_eq!(health.stream_state(None, None, false), ("Untested", DIM));
        assert_eq!(
            health.wav_state(Some(MasterStatus::Failed("disk")), true),
            ("Failed", GOLD)
        );
    }
}
