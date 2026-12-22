use super::*;
mod tracks;
use std::path::PathBuf;
use studio_audio::{
    ChannelRoute, CheckOptions, MonoConfidence, PhaseConfidence, PreRoll, Session, Source, Status,
};

#[derive(Default)]
pub(super) struct Audio {
    channels: tracks::Selection,
    pub headphones: headphones::Panel,
    inputs: Vec<Source>,
    selected: usize,
    pub session: Option<Session>,
    recovery: Option<std::thread::JoinHandle<std::io::Result<u64>>>,
    last_dir: Option<PathBuf>,
    backup: backup::Backup,
    last_backup: Option<PathBuf>,
    banner: alerts::Banner,
    preroll: PreRoll,
    pending: Option<Change>,
    notice: Option<&'static str>,
}

/// Keep the current check running until the operator accepts the loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Input,
    Route(ChannelRoute),
    PreRoll(PreRoll),
    Close,
}

pub(super) fn loudness(m: studio_audio::Measurements) -> String {
    let reading = |value: Option<f32>| value.map_or_else(|| "…".to_string(), |v| format!("{v:.1}"));
    let mut line = format!(
        "M {} · S {} · I {} LUFS · Max {} dBTP",
        reading(m.momentary_lufs),
        reading(m.short_term_lufs),
        reading(m.integrated_lufs),
        reading(m.true_peak_dbtp)
    );
    if let Some(r) = m.correlation {
        line.push_str(&format!(" · L/R {r:+.2}"));
    }
    if m.mono_warning {
        line.push_str(" · Check mono");
    } else if m.had_mono_warning {
        line.push_str(" · Earlier mono loss");
    }
    line
}

fn meter(ui: &mut Ui, status: &Status, width: f32) {
    let (rect, response) = ui.allocate_exact_size(vec2(width, 24.), Sense::hover());
    let channels = status.format.map_or(2, |f| usize::from(f.channels));
    let mut text = Vec::with_capacity(2);
    for ch in 0..channels {
        let y = rect.center().y
            + if channels == 1 {
                0.
            } else {
                ch as f32 * 10. - 5.
            };
        let db = 20. * status.peaks[ch].log10();
        text.push(if db < -60. {
            "below -60".into()
        } else {
            format!("{db:.1}")
        });
        for n in 0..32 {
            let step = width / 32.;
            let r = Rect::from_min_size(
                pos2(rect.left() + step * n as f32, y - 3.5),
                vec2(step - 1., 7.),
            );
            let tint = if -60. + n as f32 * 1.875 > db {
                EDGE
            } else if n >= 31 {
                Color32::LIGHT_RED
            } else if n >= 25 {
                GOLD
            } else {
                TEAL
            };
            ui.painter().rect_filled(r, 1, tint);
        }
    }
    response.on_hover_text(format!("Peak level   {} dBFS", text.join(" / ")));
}

fn phase_summary(phase: PhaseConfidence, active: bool) -> (String, Color32, &'static str) {
    if !active {
        return (
            "Phase off".into(),
            DIM,
            "Check levels to measure stereo phase and mono fold-down confidence.",
        );
    }
    match phase.confidence {
        MonoConfidence::Listening => (
            "Phase listening…".into(),
            DIM,
            "Listening for 0.3 s before assessing stereo phase and mono confidence.",
        ),
        MonoConfidence::Quiet => (
            "Mono quiet".into(),
            DIM,
            "Signal is below -48 dBFS RMS. Play audio to measure phase and mono confidence.",
        ),
        MonoConfidence::MonoDirect => (
            "Mono safe".into(),
            TEAL,
            "Single-channel mono routing. No stereo phase cancellation is possible.",
        ),
        MonoConfidence::LeftOnly => (
            "Right quiet".into(),
            GOLD,
            "Only the left channel has sustained signal. Check the right channel route and cable.",
        ),
        MonoConfidence::RightOnly => (
            "Left quiet".into(),
            GOLD,
            "Only the right channel has sustained signal. Check the left channel route and cable.",
        ),
        MonoConfidence::High if phase.matched => {
            let r = phase.correlation.unwrap_or(1.0);
            (
                format!("Matched ({r:+.2})"),
                GOLD,
                "Left and right are nearly identical (dual mono). Mono fold-down is safe, but verify stereo routing if stereo was intended.",
            )
        }
        MonoConfidence::High => {
            let r = phase.correlation.unwrap_or(1.0);
            (
                format!("Mono high ({r:+.2})"),
                TEAL,
                "Strong phase alignment. The mix folds down to mono with high confidence.",
            )
        }
        MonoConfidence::Moderate => {
            let r = phase.correlation.unwrap_or(0.0);
            (
                format!("Mono ok ({r:+.2})"),
                TEAL,
                "Wide or uncorrelated stereo. No cancellation, though wide elements will sit quieter in mono.",
            )
        }
        MonoConfidence::Low => {
            let r = phase.correlation.unwrap_or(-0.25);
            (
                format!("Mono weak ({r:+.2})"),
                GOLD,
                "Negative phase correlation. Some programme energy will cancel when summed to mono.",
            )
        }
        MonoConfidence::Cancelling => {
            let r = phase.correlation.unwrap_or(-1.0);
            (
                format!("Cancels ({r:+.2})"),
                Color32::LIGHT_RED,
                "Severe cancellation in mono. Check cable polarity, balanced wiring and mixer routing.",
            )
        }
    }
}

fn phase_bar(ui: &mut Ui, phase: PhaseConfidence, active: bool, width: f32) {
    let (_, colour, detail) = phase_summary(phase, active);
    let (rect, response) = ui.allocate_exact_size(vec2(width, 14.), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 2, EDGE);
    let mid = rect.center().x;
    if active {
        if let Some(corr) = phase.correlation {
            let clamped = corr.clamp(-1.0, 1.0);
            let span = (rect.width() * 0.5 - 2.0).max(1.0);
            let x = mid + clamped * span;
            let bar = Rect::from_min_max(
                pos2(mid.min(x), rect.top() + 2.0),
                pos2(mid.max(x), rect.bottom() - 2.0),
            );
            painter.rect_filled(bar, 1, colour);
            painter.line_segment(
                [pos2(x, rect.top() + 1.0), pos2(x, rect.bottom() - 1.0)],
                Stroke::new(2.0, TEXT),
            );
        } else if phase.confidence == MonoConfidence::MonoDirect {
            let bar = Rect::from_min_max(
                pos2(mid, rect.top() + 2.0),
                pos2(rect.right() - 2.0, rect.bottom() - 2.0),
            );
            painter.rect_filled(bar, 1, TEAL);
        }
    }
    painter.line_segment(
        [pos2(mid, rect.top()), pos2(mid, rect.bottom())],
        Stroke::new(1.0, DIM),
    );
    let hover = if active {
        if let Some(pct) = phase.mono_percent() {
            format!("{detail}\nMono sum energy retained: {pct}%")
        } else {
            detail.to_owned()
        }
    } else {
        detail.to_owned()
    };
    response.on_hover_text(hover);
}

fn adjacent_pairs(input_channels: u16) -> Vec<(u16, u16)> {
    let mut pairs = Vec::new();
    let mut ch = 1u16;
    while ch < input_channels {
        pairs.push((ch, ch + 1));
        ch += 2;
    }
    if input_channels >= 3 && !input_channels.is_multiple_of(2) {
        pairs.push((input_channels - 1, input_channels));
    }
    pairs
}

fn routing_controls(ui: &mut Ui, status: &Status, editable: bool) -> Option<ChannelRoute> {
    let route = status.route?;
    let total = status.input_channels;
    if total < 2 {
        return None;
    }
    ui.add_space(4.);
    ui.horizontal(|ui| {
        ui.strong("Channel routing");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.colored_label(DIM, format!("{total} input channels"));
        });
    });
    let (cur_left, cur_right) = match route {
        ChannelRoute::Mono(ch) => (ch, None),
        ChannelRoute::Pair { left, right } => (left, Some(right)),
    };
    let mut next = route;
    ui.add_enabled_ui(editable, |ui| {
        ui.horizontal(|ui| {
            if total > 2 {
                let pairs = adjacent_pairs(total);
                let pair_label = match route {
                    ChannelRoute::Pair { left, right } if pairs.contains(&(left, right)) => {
                        format!("Ch {left} & {right}")
                    }
                    _ => "Custom".to_owned(),
                };
                ui.label("Pair");
                ComboBox::from_id_salt("route_pair")
                    .width(92.)
                    .selected_text(pair_label)
                    .show_ui(ui, |ui| {
                        for (left, right) in pairs {
                            let target = ChannelRoute::Pair { left, right };
                            ui.selectable_value(&mut next, target, format!("Ch {left} & {right}"));
                        }
                    });
            }
            ui.label(if total > 2 { "L" } else { "Left" });
            ComboBox::from_id_salt("route_left")
                .width(if total > 2 { 72. } else { 80. })
                .selected_text(format!("Ch {cur_left}"))
                .show_ui(ui, |ui| {
                    for ch in 1..=total {
                        let target = match cur_right {
                            Some(right) => ChannelRoute::Pair { left: ch, right },
                            None => ChannelRoute::Mono(ch),
                        };
                        ui.selectable_value(&mut next, target, format!("Ch {ch}"));
                    }
                });
            ui.label(if total > 2 { "R" } else { "Right" });
            let right_label =
                cur_right.map_or_else(|| "Off (Mono)".to_owned(), |ch| format!("Ch {ch}"));
            ComboBox::from_id_salt("route_right")
                .width(96.)
                .selected_text(right_label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut next, ChannelRoute::Mono(cur_left), "Off (Mono)");
                    for ch in 1..=total {
                        let target = ChannelRoute::Pair {
                            left: cur_left,
                            right: ch,
                        };
                        ui.selectable_value(&mut next, target, format!("Ch {ch}"));
                    }
                });
        });
    });
    (next != route).then_some(next)
}

fn signal(status: &Status) -> (&'static str, Color32) {
    let peak = status.peaks[0].max(status.peaks[1]);
    if status.format.is_none() {
        ("Waiting for input…", DIM)
    } else if status
        .last_frame
        .is_some_and(|t| t.elapsed() > Duration::from_secs(1))
    {
        ("Stalled", GOLD)
    } else if status
        .last_clip
        .is_some_and(|t| t.elapsed() < Duration::from_millis(1500))
    {
        ("Clipping", Color32::LIGHT_RED)
    } else if let Some(last) = status.alerts.latest
        && last.recovered_ms.is_none()
    {
        match last.quiet {
            studio_audio::Quiet::Left => ("Check L", GOLD),
            studio_audio::Quiet::Right => ("Check R", GOLD),
            _ => ("Quiet", GOLD),
        }
    } else if peak < 0.001 {
        ("Quiet", GOLD)
    } else {
        ("Signal", TEAL)
    }
}

impl Audio {
    pub fn armed(&self) -> bool {
        self.session.as_ref().is_some_and(Session::armed)
    }
    pub fn recovering(&self) -> bool {
        self.recovery.is_some()
    }

    pub(super) fn begin_graceful_shutdown(&mut self) -> bool {
        if let Some(session) = self.session.as_mut() {
            if session.armed() && !session.stopping() {
                let _ = session.stop();
            }
            let status = session.status();
            return !status.done || self.recovering();
        }
        self.recovering()
    }

    pub(super) fn show_alert(&mut self, ui: &mut Ui) -> bool {
        let Some(s) = self.session.as_ref().filter(|s| s.armed()) else {
            return false;
        };
        Self::status_line(ui, &mut self.banner, &s.status(), s.stopping())
    }

    fn status_line(
        ui: &mut Ui,
        banner: &mut alerts::Banner,
        status: &Status,
        stopping: bool,
    ) -> bool {
        let stalled = status
            .last_frame
            .is_some_and(|t| t.elapsed() > Duration::from_secs(1));
        if let Some(b) = &status.backup {
            if status.primary_failed {
                ui.colored_label(GOLD, "Main WAV failed");
            } else {
                ui.label("Main WAV");
            }
            ui.separator();
            backup::show(ui, b, stopping);
            ui.separator();
        }
        if status.track_status.failed > 0 {
            ui.colored_label(GOLD, "Dry track incomplete");
        }
        if status.audience_error {
            ui.colored_label(GOLD, "Check audience mic");
        }
        if !status.done && status.drive.overflow && alerts::drive(ui, status.drive) {
            return true;
        }
        if stopping {
            ui.label("Saving audio. Keep the drives connected.");
            return true;
        }
        if !status.done && !status.primary_failed && !stalled && alerts::drive(ui, status.drive) {
            return true;
        }
        !status.done && banner.show(ui, status.alerts, status.milliseconds(), stalled, false)
    }

    pub(super) fn guard_close(&mut self) {
        self.pending.get_or_insert(Change::Close);
    }

    pub(super) fn protected_check(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| !s.armed() && !s.stopping() && self.protect_check(&s.status()))
    }

    fn buffering(&self, status: &Status) -> bool {
        // Include commands still on their way to the input thread.
        self.session
            .as_ref()
            .is_some_and(|s| !s.armed() && !s.stopping())
            && (self.preroll.enabled() || status.preroll.enabled() || status.preroll_frames > 0)
    }

    fn protect_check(&self, status: &Status) -> bool {
        self.buffering(status) || status.tracks.active() || !self.channels.ready()
    }

    fn request_change(&mut self, change: Change, status: &Status) {
        let confirm = match change {
            Change::PreRoll(next) => {
                self.buffering(status)
                    && next.seconds() < self.preroll.seconds().max(status.preroll.seconds())
            }
            _ => self.protect_check(status),
        };
        if confirm {
            self.pending = Some(change);
        } else {
            self.apply_change(change);
        }
    }

    fn apply_change(&mut self, change: Change) {
        let result = match change {
            Change::Input | Change::Close => self.session.as_mut().map_or(Ok(()), Session::stop),
            Change::Route(next) => self
                .session
                .as_mut()
                .ok_or("Check levels before routing.")
                .and_then(|s| s.set_route(next)),
            Change::PreRoll(next) => self
                .session
                .as_mut()
                .map_or(Ok(()), |s| s.set_preroll(next)),
        };
        self.notice = result.err();
        if result.is_ok() {
            match change {
                Change::Input | Change::Close => {
                    self.preroll = PreRoll::Off;
                    self.headphones.reset();
                    self.channels = tracks::Selection::default();
                }
                Change::Route(_) => self.headphones.reset(),
                Change::PreRoll(next) => self.preroll = next,
            }
        }
    }

    /// True only after an explicit dismissal of the current check.
    fn confirm_change(&mut self, ctx: &Context, change: Change) -> bool {
        let mut accept = false;
        let mut cancel = false;
        self.headphones.clear_consent();
        let response = Modal::new(Id::new("audio-change")).show(ctx, |ui| {
            ui.set_width(412.);
            let status = self.session.as_ref().map(Session::status).unwrap_or_default();
            let buffering = self.buffering(&status);
            let action = match change {
                Change::Close => "Stop checking levels?".to_owned(),
                Change::Input => "Change audio input?".to_owned(),
                Change::Route(route) => format!("Switch to {}?", route.label()),
                Change::PreRoll(PreRoll::Off) => "Turn off pre-roll?".to_owned(),
                Change::PreRoll(next) => format!("Shorten pre-roll to {}?", next.label()),
            };
            ui.heading(action);
            if buffering {
                ui.colored_label(GOLD, format!("Pre-roll held in memory · {} · Nothing saved", clock(status.preroll_ms())));
                ui.label(match change {
                    Change::PreRoll(next) if next.enabled() => "Audio older than the new limit will be discarded.",
                    Change::Route(_) => "This discards the buffered audio and starts fresh pre-roll on the new channels.",
                    _ => "This discards the buffered audio. To save it, keep pre-roll and choose Record WAV.",
                });
            }
            if status.tracks.active() || !self.channels.ready() {
                ui.label("Dry track and audience mic choices will be cleared.");
            }
            if matches!(change, Change::Input | Change::Close | Change::Route(_)) {
                ui.label("This also stops headphone monitoring.");
            }
            ui.horizontal(|ui| {
                cancel = primary(ui, if buffering { "Keep pre-roll" } else { "Keep channels" }, true).clicked();
                accept = ui.button(match change {
                    Change::Close => "Discard and close check",
                    Change::Input => "Discard and change input",
                    Change::Route(_) => "Discard and switch channels",
                    Change::PreRoll(PreRoll::Off) => "Discard and turn off",
                    Change::PreRoll(_) => "Shorten pre-roll",
                }).clicked();
            });
        });
        if cancel || response.should_close() {
            self.pending = None;
        } else if accept {
            self.pending = None;
            self.apply_change(change);
            return change == Change::Close && self.notice.is_none();
        }
        false
    }

    fn apply_devices(&mut self, mut devices: Vec<Source>) {
        let previous = self.inputs.get(self.selected).cloned();
        devices.push(Source::Tone);
        self.inputs = devices;
        self.notice = None;
        if let Some(prev) = previous {
            if let Some(index) = self.inputs.iter().position(|s| s == &prev) {
                self.selected = index;
            } else {
                self.selected = 0;
                if matches!(prev, Source::Device { .. }) {
                    self.notice = Some(
                        "Previously selected input is no longer listed. Check the selected input.",
                    );
                }
            }
        } else {
            self.selected = 0;
        }
    }

    fn load(&mut self) {
        self.apply_devices(studio_audio::devices());
    }

    fn options(&mut self, ui: &mut Ui, status: &Status, demo: bool) {
        ui.label("Keep a local WAV and timed cues, even if OBS disconnects. Scene switches leave this input alone.");
        ui.add_space(6.);
        ui.strong("Audio input");
        let before = self.selected;
        ui.add_enabled_ui(self.session.is_none(), |ui| {
            ComboBox::from_id_salt("inputs")
                .width(ui.available_width())
                .truncate()
                .selected_text(self.inputs[self.selected].label())
                .show_ui(ui, |ui| {
                    for (i, source) in self.inputs.iter().enumerate() {
                        ui.selectable_value(&mut self.selected, i, source.label());
                    }
                });
        });
        if self.selected != before {
            self.notice = None;
        }
        let source = self.inputs[self.selected].clone();
        let help = if source == Source::Tone && self.inputs.len() == 1 && !demo {
            "No input devices found. Use the test tone or connect a microphone or mixer and refresh the list."
        } else if source == Source::Tone {
            "Generated stereo tone only. No microphone or speaker access."
        } else {
            "Check levels opens the chosen input so you can route any channel pair and verify levels. Nothing is saved during the check."
        };
        ui.label(RichText::new(help).color(DIM));
        ui.add_space(4.);
        ui.horizontal(|ui| {
            meter(ui, status, 274.);
            if self.session.is_some() {
                let (info, c) = signal(status);
                let peak = status.peaks[0].max(status.peaks[1]);
                let label = if info == "Signal" {
                    format!("{info}  {:.0} dBFS", 20. * peak.log10())
                } else {
                    info.to_owned()
                };
                ui.colored_label(c, label);
            } else {
                ui.colored_label(DIM, "Input off");
            }
        });
        let active_check = self.session.is_some() && status.format.is_some();
        ui.horizontal(|ui| {
            phase_bar(ui, status.phase, active_check, 274.);
            let (label, colour, detail) = phase_summary(status.phase, active_check);
            ui.colored_label(colour, label).on_hover_text(detail);
        });
        if let Some(f) = status.format {
            let channels = match status.route {
                Some(route) if status.input_channels > 1 => {
                    let kind = if f.channels == 1 { "Mono" } else { "Stereo" };
                    format!("{kind} ({} of {} ch)", route.label(), status.input_channels)
                }
                _ if f.channels == 1 => "Mono".to_owned(),
                _ => "Stereo".to_owned(),
            };
            let size = f64::from(f.rate) * f64::from(f.channels) * 3. * 3600. / 1e9;
            ui.label(format!(
                "24-bit WAV · {} Hz · {channels} · {size:.2} GB per hour",
                f.rate
            ));
        } else {
            ui.label(RichText::new("24-bit WAV · New file every 30 minutes").color(DIM));
        }
        if let Some(check) = self.session.as_ref()
            && let Some(route) = routing_controls(
                ui,
                status,
                !check.stopping() && !status.done && self.channels.ready(),
            )
        {
            self.request_change(Change::Route(route), status);
        }
        if let Some(check) = self.session.as_mut() {
            self.channels.controls(ui, check, status, &mut self.notice);
            self.headphones.show(ui, check, status);
        }
        ui.add_space(4.);
        let active_preroll = self
            .session
            .as_ref()
            .map_or(self.preroll, |_| status.preroll);
        let mut next_preroll = active_preroll;
        let can_edit_preroll = !status.tracks.active()
            && self.channels.ready()
            && self
                .session
                .as_ref()
                .is_none_or(|s| !s.stopping() && !status.done);
        ui.horizontal(|ui| {
            ui.strong("Pre-roll");
            ui.add_enabled_ui(can_edit_preroll, |ui| {
                for option in PreRoll::ALL {
                    ui.selectable_value(&mut next_preroll, option, option.label())
                        .on_hover_text(if option.enabled() {
                            "Opt in to hold a bounded rolling buffer of the selected channels in memory before Record WAV."
                        } else {
                            "Off by default. Nothing is retained in memory before Record WAV."
                        });
                }
            });
        });
        if next_preroll != active_preroll {
            self.request_change(Change::PreRoll(next_preroll), status);
        }
        if status.tracks.active() {
            self.preroll = PreRoll::Off;
            ui.colored_label(
                DIM,
                "Pre-roll is off for extra channels. Dry tracks stay on the main drive.",
            );
        } else if active_preroll.enabled() {
            if active_check {
                ui.colored_label(
                    TEAL,
                    format!(
                        "Holding {} of {} s selected audio in memory · nothing saved until Record WAV.",
                        clock(status.preroll_ms()),
                        active_preroll.seconds()
                    ),
                );
            } else {
                ui.colored_label(
                    DIM,
                    format!(
                        "Opted in to {} s pre-roll. Check levels to start buffering selected audio.",
                        active_preroll.seconds()
                    ),
                );
            }
        } else {
            ui.colored_label(
                DIM,
                "Off by default. Opt in to capture 15, 30 or 60 s before clicking Record WAV.",
            );
        }
        if let Some(notice) = self.notice {
            ui.colored_label(GOLD, notice);
        }
    }

    fn recover(&mut self) {
        let Some(file) = rfd::FileDialog::new()
            .set_title("Choose a stopped Studio recording")
            .add_filter("Studio audio", &["wav"])
            .pick_file()
        else {
            return;
        };
        let Some(out) = rfd::FileDialog::new()
            .set_title("Save recovered audio as a new WAV")
            .set_file_name("Recovered.wav")
            .add_filter("WAV", &["wav"])
            .save_file()
        else {
            return;
        };
        self.recovery = Some(std::thread::spawn(move || {
            studio_audio::recover(&file, &out)
        }));
    }
}

impl Studio {
    pub(super) fn demo_levels(&mut self) {
        self.audio.inputs = vec![Source::Tone];
        self.audio.selected = 0;
        self.audio.preroll = PreRoll::Off;
        self.audio.notice = None;
        self.audio.session = Some(Session::check(Source::Tone));
        self.dialog = Some(Dialog::Audio);
    }

    pub(super) fn audio_controls(&mut self, ui: &mut Ui) {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if self.audio.recovering() {
                ui.label("Recovering WAV…");
            } else if let Some(s) = self.audio.session.as_ref().filter(|s| s.armed()) {
                let status = s.status();
                if ui
                    .add_enabled(
                        !s.stopping(),
                        Button::new(if s.stopping() {
                            "Saving…"
                        } else {
                            "Stop WAV…"
                        }),
                    )
                    .clicked()
                {
                    self.dialog = Some(Dialog::StopAudio);
                }
                self.audio.headphones.recording(ui, s, &status);
                meter(ui, &status, 104.);
                let m = status.measurements;
                let label = m
                    .integrated_lufs
                    .map_or_else(|| "LUFS".into(), |i| format!("{i:.1} LUFS"));
                ui.menu_button(label, |ui| {
                    ui.label("WAV estimates");
                    ui.label(loudness(m));
                    ui.label("Momentary · short-term · integrated · maximum true peak");
                    if status.tracks.active() {
                        ui.separator();
                        ui.label(tracks::summary(status.tracks));
                        ui.label("Dry tracks stay on the main drive.");
                    }
                });
                if status.phase.confidence == MonoConfidence::Cancelling {
                    ui.colored_label(Color32::LIGHT_RED, "Phase").on_hover_text(
                        "Sound is cancelling in mono. Check cable polarity and channel routing.",
                    );
                }
                let (info, c) = signal(&status);
                ui.colored_label(c, info);
                let kind = if status.frames == 0 {
                    "STARTING"
                } else if s.source == Source::Tone {
                    "TEST"
                } else {
                    "WAV REC"
                };
                let route_info = status
                    .route
                    .map(|r| format!(" · {}", r.label()))
                    .unwrap_or_default();
                let preroll_info = if status.preroll_frames > 0 {
                    format!(" · Includes {} pre-roll", clock(status.preroll_ms()))
                } else {
                    String::new()
                };
                ui.colored_label(
                    GOLD,
                    RichText::new(format!("{kind}  {}", clock(status.milliseconds()))).monospace(),
                )
                .on_hover_text(format!(
                    "{}{route_info} · Part {}{preroll_info}",
                    s.source.label(),
                    status.part.max(1)
                ));
            } else if ui
                .button("Record audio…")
                .on_hover_text("Check levels, record a local WAV or recover a take")
                .clicked()
            {
                self.audio.preroll = PreRoll::Off;
                self.audio.load();
                self.dialog = Some(Dialog::Audio);
            }
        });
    }

    pub(super) fn refresh_audio(&mut self, ctx: &Context) {
        if let Some(job) = &self.audio.recovery {
            ctx.request_repaint_after(Duration::from_millis(150));
            if job.is_finished() {
                let result = self.audio.recovery.take().unwrap().join();
                match result {
                    Ok(Ok(ms)) => self.message(&format!(
                        "Recovered {} of audio into a new file. Check the end of the take.",
                        clock(ms)
                    )),
                    _ => self.message(
                        "Could not recover this WAV. Choose a Studio audio part and an unused file name on a drive with enough space.",
                    ),
                }
            }
        }
        let Some(s) = self.audio.session.as_mut() else {
            return;
        };
        ctx.request_repaint_after(Duration::from_millis(65));
        if !s.armed() && !matches!(self.dialog, Some(Dialog::Audio)) {
            let _ = s.stop();
        }
        let status = s.status();
        if !status.done {
            return;
        }
        let armed = s.armed();
        self.audio.headphones.reset();
        self.audio.channels = tracks::Selection::default();
        self.audio.pending = None;
        self.audio.session = None;
        self.audio.banner = alerts::Banner::default();
        if armed {
            self.audio.last_backup = status.backup.as_ref().map(|b| b.directory.clone());
            self.audio.backup = Default::default();
            self.audio.preroll = PreRoll::Off;
            self.audio.notice = None;
        }
        if let Some(dir) = &status.directory {
            self.audio.last_dir = Some(dir.clone());
            self.notice = format!(
                "{} · {}",
                if status.primary_failed {
                    "Main WAV incomplete"
                } else if status.error.is_some() {
                    "Incomplete take"
                } else {
                    "Audio saved"
                },
                dir.display()
            );
        }
        let review = if status.alerts.latest.is_some() || status.alerts.waiting {
            format!("\n\n{}", alerts::review(status.alerts))
        } else {
            String::new()
        };
        let review = if status.measurements.true_peak_dbtp.is_some() {
            format!(
                "{review}\n\nWAV estimates · {}",
                loudness(status.measurements)
            )
        } else {
            review
        };
        let review = format!("{review}{}", tracks::review(&status));
        let second = status
            .backup
            .as_ref()
            .map(|b| {
                let label = if b.saved() {
                    "Backup WAV saved"
                } else {
                    "Backup WAV incomplete"
                };
                let cues = if b.cue_error {
                    " · Cue log incomplete"
                } else {
                    ""
                };
                format!("\n\n{label}{cues}\n{}", b.directory.display())
            })
            .unwrap_or_default();
        if let Some(error) = status.error {
            self.message(&format!("{error}{review}{second}"));
        } else if status.primary_failed {
            self.message(&format!(
                "Main WAV incomplete. Use the backup for this take.{second}{review}"
            ));
        } else if armed && let Some(dir) = &status.directory {
            let log = if status.cue_error {
                "Cue log incomplete. Keep the desk log."
            } else {
                "Cue log saved."
            };
            let pre = if status.preroll_frames > 0 {
                format!(" (includes {} pre-roll)", clock(status.preroll_ms()))
            } else {
                String::new()
            };
            self.message(&format!(
                "{} of audio saved{pre}. {log}{review}\n\n{}{second}",
                clock(status.milliseconds()),
                dir.display()
            ));
        }
    }

    pub(super) fn audio_dialog(&mut self, ctx: &Context) {
        if let Some(change) = self.audio.pending {
            if self.audio.confirm_change(ctx, change) {
                self.audio.backup = Default::default();
            } else {
                self.dialog = Some(Dialog::Audio);
            }
            return;
        }
        let mut dismiss = false;
        let mut arm = None;
        if self.audio.inputs.is_empty() {
            self.audio.load();
        }
        self.audio.selected = self.audio.selected.min(self.audio.inputs.len() - 1);
        let response = Modal::new(Id::new("audio")).show(ctx, |ui| {
            ui.set_width(500.);
            ui.heading("Record audio");
            let a = &mut self.audio;
            let status = a.session.as_ref().map(Session::status).unwrap_or_default();
            // Keep both recording destinations visible even when a mixer
            // adds more channel and monitoring options than fit on screen.
            let footer = 218.
                + if a.backup.error.is_some() { 40. } else { 0. }
                + if !a.channels.ready() { 24. } else { 0. };
            ui.spacing_mut().scroll = style::ScrollStyle {
                foreground_color: true,
                ..style::ScrollStyle::solid()
            };
            ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - footer).max(140.))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    a.options(ui, &status, self.capture.is_some());
                });
            ui.separator();
            a.backup.choose(ui);
            if !a.channels.ready() {
                ui.colored_label(GOLD, "Apply or discard channel changes before recording.");
            }
            ui.horizontal(|ui| {
                if let Some(check) = a.session.as_ref() {
                    if primary(
                        ui,
                        "Record WAV…",
                        a.channels.ready()
                            && status.format.is_some()
                            && !check.stopping()
                            && !status.done,
                    )
                    .clicked()
                    {
                        arm = rfd::FileDialog::new()
                            .set_title("Choose a folder to start recording")
                            .pick_folder();
                    }
                    if ui
                        .add_enabled(!check.stopping(), Button::new("Change input"))
                        .clicked()
                    {
                        a.request_change(Change::Input, &status);
                    }
                } else {
                    if primary(ui, "Check levels", true).clicked() {
                        a.notice = None;
                        a.session = Some(Session::check_with_options(
                            a.inputs[a.selected].clone(),
                            CheckOptions {
                                route: None,
                                preroll: a.preroll,
                            },
                        ));
                    }
                    if ui.button("Refresh inputs").clicked() {
                        a.load();
                    }
                }
                let protect = a.protect_check(&status);
                let cancel = if protect { "Close check…" } else { "Cancel" };
                if ui.button(cancel).clicked() {
                    if protect {
                        a.guard_close();
                    } else {
                        dismiss = true;
                    }
                }
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(a.session.is_none(), Button::new("Recover WAV…").small())
                    .on_hover_text(
                        "Copy complete frames from an interrupted Studio WAV into a new file.",
                    )
                    .clicked()
                {
                    a.recover();
                    dismiss = a.recovering();
                }
                if let Some(dir) = &a.last_backup
                    && ui.small_button("Copy backup path").clicked()
                {
                    ui.ctx().copy_text(dir.display().to_string());
                }
                if let Some(dir) = &a.last_dir
                    && ui.small_button("Copy last folder path").clicked()
                {
                    ui.ctx().copy_text(dir.display().to_string());
                }
            });
        });
        if let Some(dir) = arm {
            match self
                .audio
                .session
                .as_mut()
                .unwrap()
                .record_with_backup(dir, self.audio.backup.folder.clone())
            {
                Ok(()) => {
                    self.audio.headphones.clear_consent();
                    self.notice = "Starting local audio. Press M to add cues to this take.".into()
                }
                Err(e) => {
                    self.audio.backup.error = Some(e);
                    self.dialog = Some(Dialog::Audio);
                }
            }
        } else if dismiss || (response.should_close() && !self.audio.protected_check()) {
            self.audio.apply_change(Change::Close);
            if self.audio.notice.is_some() {
                self.dialog = Some(Dialog::Audio);
            } else {
                self.audio.backup = Default::default();
            }
        } else {
            self.dialog = Some(Dialog::Audio);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::App;

    fn frame(ctx: &Context, app: &mut Studio, events: Vec<Event>) -> FullOutput {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(930., 580.))),
            events,
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest())
        })
    }

    fn click(ctx: &Context, app: &mut Studio, label: &str) {
        // The modal first measures its content, then moves into place.
        frame(ctx, app, vec![]);
        frame(ctx, app, vec![]);
        let output = frame(ctx, app, vec![]);
        let pos = output
            .shapes
            .iter()
            .find_map(|shape| {
                let Shape::Text(text) = &shape.shape else {
                    return None;
                };
                if text.galley.text() != label {
                    return None;
                }
                let bounds = Rect::from_min_size(text.pos, text.galley.size());
                assert!(
                    shape.clip_rect.contains_rect(bounds) && !text.galley.elided,
                    "{label} clipped"
                );
                Some(bounds.center())
            })
            .unwrap_or_else(|| panic!("Missing {label}"));
        frame(ctx, app, vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(
                ctx,
                app,
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
    }

    #[test]
    fn short_desk_keeps_wav_backup_and_record_controls_visible() {
        use crate::accesskit_tests::{MIN_VIEWPORT, button, within};
        let ctx = Context::default();
        let mut desk = Studio::new(&ctx);
        ctx.enable_accesskit();
        desk.demo_levels();
        wait(&desk, |s| s.format.is_some());
        let screen = Rect::from_min_size(Pos2::ZERO, MIN_VIEWPORT);
        for error in [
            None,
            Some("The selected backup folder is unavailable. Choose another drive."),
        ] {
            desk.audio.backup.error = error;
            for _ in 0..2 {
                frame(&ctx, &mut desk, vec![]);
            }
            let paint = frame(&ctx, &mut desk, vec![]);
            let tree = paint.platform_output.accesskit_update.unwrap();
            for label in ["Back up WAV…", "Record WAV…", "Change input", "Cancel"] {
                within(button(&tree, label, true), MIN_VIEWPORT, label);
                assert!(
                    paint.shapes.iter().any(|shape| {
                        matches!(&shape.shape, Shape::Text(t) if t.galley.text()==label &&
                            screen.intersect(shape.clip_rect).contains_rect(t.visual_bounding_rect()))
                    }),
                    "Missing or clipped {label}"
                );
            }
        }
        assert!(!desk.audio.armed());
    }

    #[test]
    fn simultaneous_warnings_keep_both_drives_and_channel_labels_at_minimum_width() {
        use studio_audio::{BackupStatus, Quiet, Warning};
        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(930., 580.));
        for expected in [
            "WAV incomplete",
            "behind",
            "Low space",
            "Both channels quiet",
            "Audio input stalled",
            "No sound yet",
            "Dismiss",
        ] {
            let mut status = Status {
                primary_failed: expected != "behind" && expected != "Low space",
                backup: Some(BackupStatus {
                    directory: PathBuf::from("A very long backup drive and show name ".repeat(80)),
                    frames: 1234,
                    drive: Default::default(),
                    result: Some(Ok(1234)),
                    clean: false,
                    cue_error: false,
                    check_timing: false,
                }),
                audience_error: true,
                ..Default::default()
            };
            status.track_status.failed = 4;
            match expected {
                "WAV incomplete" => status.drive.overflow = true,
                "behind" => status.drive.pending_ms = 29_900,
                "Low space" => status.drive.low_seconds = Some(42),
                "Audio input stalled" => {
                    status.last_frame = Some(Instant::now() - Duration::from_secs(2))
                }
                "No sound yet" => status.alerts.waiting = true,
                _ => {
                    status.alerts.count = 1;
                    status.alerts.latest = Some(Warning {
                        start_ms: 32_400_000,
                        quiet: Quiet::Both,
                        recovered_ms: (expected == "Dismiss").then_some(32_430_000),
                    });
                }
            }
            let out = ctx.run(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| {
                    TopBottomPanel::bottom("strip")
                        .exact_height(30.)
                        .frame(Frame::NONE.inner_margin(Margin::symmetric(15, 0)))
                        .show(ctx, |ui| {
                            ui.horizontal_centered(|ui| {
                                assert!(Audio::status_line(
                                    ui,
                                    &mut alerts::Banner::default(),
                                    &status,
                                    false
                                ));
                            });
                        });
                },
            );
            let mut labels = Vec::new();
            let mut strip = None;
            for shape in out.shapes {
                match shape.shape {
                    Shape::Rect(r) if r.fill == GOLD => strip = Some(r.rect),
                    Shape::Text(t) => {
                        let bounds = t.visual_bounding_rect();
                        assert!(
                            !t.galley.elided
                                && bounds.top() >= 550.
                                && screen.intersect(shape.clip_rect).contains_rect(bounds),
                            "Clipped {} on {expected} at {bounds:?}",
                            t.galley.text()
                        );
                        labels.push((t.galley.text().to_owned(), bounds));
                    }
                    _ => {}
                }
            }
            assert!(
                labels.iter().any(|(s, _)| s.contains(expected)),
                "Missing {expected}: {labels:?}"
            );
            let main = if status.primary_failed {
                "Main WAV failed"
            } else {
                "Main WAV"
            };
            for prefix in [
                main,
                "Backup",
                "Interrupted",
                "Dry track incomplete",
                "Check audience mic",
            ] {
                let (_, bounds) = labels.iter().find(|(s, _)| s == prefix).unwrap();
                if expected != "Dismiss" {
                    assert!(
                        bounds.right() < strip.unwrap().left(),
                        "{expected} covered {prefix}"
                    );
                }
            }
        }
    }

    #[test]
    fn guarded_checks_protect_pending_pre_roll_and_existing_channel_choices() {
        use crate::accesskit_tests::{MIN_VIEWPORT, button, render_at, within};

        let ctx = Context::default();
        let mut desk = Studio::new(&ctx);
        desk.demo_levels();
        wait(&desk, |s| s.format.is_some());
        assert!(!desk.audio.protected_check());
        let mut status = desk.audio.session.as_ref().unwrap().status();
        status.tracks.dry[0] = 1;
        let change = Change::Route(ChannelRoute::Mono(2));
        desk.audio.request_change(change, &status);
        assert_eq!(desk.audio.pending, Some(change));
        // A window close must not change the destructive action under the pointer.
        desk.audio.guard_close();
        assert_eq!(desk.audio.pending, Some(change));
        click(&ctx, &mut desk, "Keep channels");
        assert_eq!(
            desk.audio.session.as_ref().unwrap().status().route,
            status.route
        );

        status.tracks = Default::default();
        assert!(!status.preroll.enabled() && status.preroll_frames == 0);
        desk.audio
            .request_change(Change::PreRoll(PreRoll::Seconds15), &status);
        assert!(desk.audio.protect_check(&status) && desk.audio.protected_check());
        desk.audio.guard_close();
        let tree = render_at(MIN_VIEWPORT, |ctx| desk.audio_dialog(ctx));
        for name in ["Keep pre-roll", "Discard and close check"] {
            within(button(&tree, name, true), MIN_VIEWPORT, name);
        }
        click(&ctx, &mut desk, "Discard and close check");
        assert!(desk.dialog.is_none() && !desk.audio.protected_check());
        wait(&desk, |s| s.done);
    }

    #[test]
    fn pre_roll_survives_cancelled_changes_until_the_operator_confirms() {
        let ctx = Context::default();
        let mut desk = Studio::new(&ctx);
        desk.demo_levels();
        let window = PreRoll::Seconds30;
        desk.audio
            .request_change(Change::PreRoll(window), &Status::default());
        wait(&desk, |s| s.preroll_frames >= 4800);
        let before = desk.audio.session.as_ref().unwrap().status();

        click(&ctx, &mut desk, "Change input");
        assert_eq!(desk.audio.pending, Some(Change::Input));
        click(&ctx, &mut desk, "Keep pre-roll");
        assert_eq!(desk.audio.pending, None);
        click(&ctx, &mut desk, "Ch 2");
        click(&ctx, &mut desk, "Off (Mono)");
        let mono = ChannelRoute::Mono(1);
        assert_eq!(desk.audio.pending, Some(Change::Route(mono)));
        click(&ctx, &mut desk, "Keep pre-roll");
        for next in [PreRoll::Off, PreRoll::Seconds15] {
            desk.audio.request_change(Change::PreRoll(next), &before);
            assert_eq!(desk.audio.pending, Some(Change::PreRoll(next)));
            click(&ctx, &mut desk, "Keep pre-roll");
        }
        click(&ctx, &mut desk, "Close check…");
        assert_eq!(desk.audio.pending, Some(Change::Close));
        frame(&ctx, &mut desk, vec![]);
        frame(
            &ctx,
            &mut desk,
            vec![Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert_eq!(desk.audio.pending, None);
        let check = desk.audio.session.as_ref().unwrap();
        let after = check.status();
        assert!(!check.stopping() && after.preroll_frames >= before.preroll_frames);
        assert_eq!(after.preroll, window);
        assert_eq!(after.route, before.route);

        desk.audio.request_change(Change::Route(mono), &after);
        click(&ctx, &mut desk, "Discard and switch channels");
        wait(&desk, |s| s.route == Some(mono) && s.preroll_frames > 0);
        click(&ctx, &mut desk, "Change input");
        click(&ctx, &mut desk, "Discard and change input");
        assert!(desk.audio.session.as_ref().unwrap().stopping());
        assert_eq!(desk.audio.preroll, PreRoll::Off);
        wait(&desk, |s| s.done);
        frame(&ctx, &mut desk, vec![]);
        assert!(desk.audio.session.is_none() && matches!(desk.dialog, Some(Dialog::Audio)));
    }

    fn wait(app: &Studio, ready: impl Fn(&Status) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let s = app.audio.session.as_ref().unwrap().status();
            if ready(&s) {
                return;
            }
            assert!(Instant::now() < deadline && !s.done, "{:?}", s.error);
            std::thread::sleep(Duration::from_millis(12));
        }
    }

    #[test]
    fn recording_actions_fit_inside_the_shortest_desk() {
        let ctx = Context::default();
        let mut desk = Studio::new(&ctx);
        desk.demo_levels();
        wait(&desk, |s| s.format.is_some());
        // Only the displayed name changes. The running input remains a test tone.
        let host = if cfg!(target_os = "macos") {
            "coreaudio"
        } else if cfg!(target_os = "windows") {
            "wasapi"
        } else {
            "alsa"
        };
        desk.audio.inputs[0] = Source::Device {
            id: format!("{host}:fixture").parse().unwrap(),
            name: "Very long mixer input description ".repeat(50),
        };
        desk.audio.notice = Some(
            "A long warning on the input can put the backup controls below the fold. The primary actions must stay visible.",
        );
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(930., 580.));
        frame(&ctx, &mut desk, vec![]);
        frame(&ctx, &mut desk, vec![]);
        let output = ctx.run(
            RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| desk.update(ctx, &mut eframe::Frame::_new_kittest()),
        );
        desk.audio.session.as_mut().unwrap().stop().unwrap();
        for action in ["Record WAV…", "Change input", "Cancel", "Recover WAV…"] {
            assert!(
                output.shapes.iter().any(|shape| {
                    if let Shape::Text(text) = &shape.shape
                        && text.galley.text() == action
                    {
                        return screen
                            .intersect(shape.clip_rect)
                            .contains_rect(text.visual_bounding_rect());
                    }
                    false
                }),
                "Missing or clipped {action}"
            );
        }
    }

    #[test]
    fn meter_holds_a_brief_clip_and_distinguishes_missing_frames() {
        let mut s = Status {
            format: Some(studio_audio::Format {
                rate: 48000,
                channels: 2,
            }),
            last_frame: Some(Instant::now()),
            last_clip: Some(Instant::now() - Duration::from_millis(500)),
            ..Default::default()
        };
        assert_eq!(signal(&s).0, "Clipping");
        s.last_clip = Some(Instant::now() - Duration::from_secs(2));
        assert_eq!(signal(&s).0, "Quiet");
        s.last_frame = s.last_clip;
        assert_eq!(signal(&s).0, "Stalled");
    }

    #[test]
    fn phase_summary_and_adjacent_pairs_cover_all_desk_states() {
        assert_eq!(
            phase_summary(PhaseConfidence::default(), false).0,
            "Phase off"
        );
        assert_eq!(
            phase_summary(PhaseConfidence::default(), true).0,
            "Phase listening…"
        );
        assert_eq!(
            phase_summary(
                PhaseConfidence {
                    confidence: MonoConfidence::MonoDirect,
                    mono_ratio: Some(1.0),
                    ..Default::default()
                },
                true
            )
            .0,
            "Mono safe"
        );
        assert!(
            phase_summary(
                PhaseConfidence {
                    correlation: Some(1.0),
                    mono_ratio: Some(1.0),
                    matched: true,
                    confidence: MonoConfidence::High,
                },
                true
            )
            .0
            .starts_with("Matched")
        );
        assert!(
            phase_summary(
                PhaseConfidence {
                    correlation: Some(0.65),
                    mono_ratio: Some(0.82),
                    matched: false,
                    confidence: MonoConfidence::High,
                },
                true
            )
            .0
            .starts_with("Mono high")
        );
        assert!(
            phase_summary(
                PhaseConfidence {
                    correlation: Some(-0.98),
                    mono_ratio: Some(0.01),
                    matched: false,
                    confidence: MonoConfidence::Cancelling,
                },
                true
            )
            .0
            .starts_with("Cancels")
        );
        assert_eq!(adjacent_pairs(2), vec![(1, 2)]);
        assert_eq!(adjacent_pairs(3), vec![(1, 2), (2, 3)]);
        assert_eq!(adjacent_pairs(8), vec![(1, 2), (3, 4), (5, 6), (7, 8)]);
    }

    #[test]
    fn desk_marks_an_independent_take_and_waits_for_save() {
        let ctx = Context::default();
        let mut desk = Studio::new(&ctx);
        desk.demo_levels();
        frame(&ctx, &mut desk, vec![]);
        wait(&desk, |s| s.format.is_some());
        assert!(!desk.audio.armed());
        desk.audio
            .session
            .as_mut()
            .unwrap()
            .record(std::env::temp_dir())
            .unwrap();
        desk.dialog = None;
        wait(&desk, |s| s.frames > 0);
        frame(&ctx, &mut desk, vec![]);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(930., 580.));
        let paint = ctx.run(
            RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| desk.update(ctx, &mut eframe::Frame::_new_kittest()),
        );
        let action = |name: &str| {
            paint
                .shapes
                .iter()
                .find_map(|shape| {
                    if let Shape::Text(text) = &shape.shape
                        && text.galley.text() == name
                    {
                        let bounds = text.visual_bounding_rect();
                        assert!(
                            screen.intersect(shape.clip_rect).contains_rect(bounds),
                            "Clipped {name}"
                        );
                        return Some(bounds);
                    }
                    None
                })
                .unwrap_or_else(|| panic!("Missing {name}"))
        };
        assert!(action("Stop WAV…").top() > action("Fade    350 ms").bottom());
        desk.cue = "Headliner".into();
        frame(
            &ctx,
            &mut desk,
            vec![Event::Key {
                key: Key::M,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert_eq!(desk.log.notes(), "00:00:00  Headliner");
        desk.audio.session.as_mut().unwrap().stop().unwrap();
        assert!(desk.audio.armed());
        wait(&desk, |s| s.done);
        frame(&ctx, &mut desk, vec![]);
        assert!(!desk.audio.armed());
        let dir = desk.audio.last_dir.as_ref().unwrap();
        let log = std::fs::read_to_string(dir.join("Cues.jsonl")).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(log.contains("Headliner") && log.contains("Doors open") && log.contains("stop"));
    }

    #[test]
    fn escape_and_backdrop_do_not_discard_a_buffered_performance() {
        let ctx = Context::default();
        let mut desk = Studio::new(&ctx);
        desk.demo_levels();
        desk.audio.preroll = PreRoll::Seconds15;
        desk.audio
            .session
            .as_mut()
            .unwrap()
            .set_preroll(PreRoll::Seconds15)
            .unwrap();
        wait(&desk, |s| s.preroll_frames > 0);
        frame(&ctx, &mut desk, vec![]);
        frame(
            &ctx,
            &mut desk,
            vec![Event::Key {
                key: Key::Escape,
                physical_key: Some(Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(matches!(desk.dialog, Some(Dialog::Audio)));
        for pressed in [true, false] {
            frame(
                &ctx,
                &mut desk,
                vec![Event::PointerButton {
                    pos: pos2(3., 3.),
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        assert!(matches!(desk.dialog, Some(Dialog::Audio)));
        let s = desk.audio.session.as_mut().unwrap();
        assert!(!s.stopping() && s.status().preroll_frames > 0);
        s.stop().unwrap();
    }

    #[test]
    fn desk_supports_channel_routing_phase_and_opt_in_preroll_end_to_end() {
        let ctx = Context::default();
        let mut desk = Studio::new(&ctx);
        desk.demo_levels();
        wait(&desk, |s| {
            s.format.is_some() && s.phase.confidence == MonoConfidence::Moderate
        });
        assert_eq!(desk.audio.preroll, PreRoll::Off);
        frame(&ctx, &mut desk, vec![]);

        // Opt in to 15 s pre-roll and route Ch 2 & 1 on the active soundcheck session.
        desk.audio.preroll = PreRoll::Seconds15;
        let session = desk.audio.session.as_mut().unwrap();
        session
            .set_route(ChannelRoute::pair(2, 1).unwrap())
            .unwrap();
        session.set_preroll(PreRoll::Seconds15).unwrap();
        wait(&desk, |s| {
            s.route == Some(ChannelRoute::pair(2, 1).unwrap()) && s.preroll_frames >= 9600
        });
        frame(&ctx, &mut desk, vec![]);

        desk.audio
            .session
            .as_mut()
            .unwrap()
            .record(std::env::temp_dir())
            .unwrap();
        desk.dialog = None;
        wait(&desk, |s| {
            s.directory.is_some() && s.frames >= s.preroll_frames + 2400
        });
        frame(&ctx, &mut desk, vec![]);
        desk.audio.session.as_mut().unwrap().stop().unwrap();
        wait(&desk, |s| s.done);
        frame(&ctx, &mut desk, vec![]);

        // Pre-roll resets to explicit opt-in after a completed take.
        assert_eq!(desk.audio.preroll, PreRoll::Off);
        let dir = desk.audio.last_dir.as_ref().unwrap();
        let log: Vec<serde_json::Value> = std::fs::read_to_string(dir.join("Cues.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(log[0]["route"], serde_json::json!([2, 1]));
        assert_eq!(log[0]["preroll_seconds"], 15);
        assert!(log[0]["preroll_frames"].as_u64().unwrap() >= 9600);
        assert_eq!(log.last().unwrap()["event"], "stop");
    }
}
