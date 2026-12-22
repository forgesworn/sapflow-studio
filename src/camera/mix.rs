//! A mix belongs to one preview. Draft choices do not change the signal,
//! arm a writer or enable monitoring.
mod profile;
use super::*;
use studio_audio::{
    Audience, ChannelRoute, PreRoll, STEMS, Tracks,
    programme::{Mix, Status as MixStatus},
};

#[derive(Default)]
pub(super) struct Panel {
    draft: Option<Mix>,
    review: Option<profile::Inputs>,
    confirmed: bool,
    private: bool,
    discard: bool,
    message: Option<&'static str>,
    phones: crate::headphones::Panel,
}

pub(super) fn failed(s: MixStatus) -> bool {
    files_failed(s) || s.audience_error || s.raw_clips.contains(&true)
}

pub(super) fn files_failed(s: MixStatus) -> bool {
    s.tracks.failed > 0 || s.tracks.report_failed || s.preroll_saved == Some(false)
}

pub(super) fn clipped_inputs(mix: Mix, clips: [bool; 3]) -> Vec<u16> {
    let (left, right) = match mix.route {
        ChannelRoute::Mono(ch) => (ch, ch),
        ChannelRoute::Pair { left, right } => (left, right),
    };
    let audience = mix.tracks.audience.map_or(0, |mic| mic.channel);
    let mut channels = Vec::new();
    for (input, clipped) in [left, right, audience].into_iter().zip(clips) {
        if clipped && input != 0 && !channels.contains(&input) {
            channels.push(input);
        }
    }
    channels
}

fn channel(ui: &mut Ui, id: usize, selected: &mut u16, total: u16, optional: bool) {
    let label = |n: u16| {
        if n == 0 {
            "Off".into()
        } else {
            format!("Ch {n}")
        }
    };
    ComboBox::from_id_salt(("programme", id))
        .width(78.)
        .selected_text(label(*selected))
        .show_ui(ui, |ui| {
            for n in u16::from(!optional)..=total {
                ui.selectable_value(selected, n, label(n));
            }
        });
}

fn route(ui: &mut Ui, mix: &mut Mix, inputs: u16) {
    let (mut left, mut right, mut mono) = match mix.route {
        ChannelRoute::Mono(n) => (n, if n == 1 { 2 } else { 1 }, true),
        ChannelRoute::Pair { left, right } => (left, right, false),
    };
    ui.horizontal_wrapped(|ui| {
        if inputs > 1 {
            ui.selectable_value(&mut mono, false, "Stereo");
            ui.selectable_value(&mut mono, true, "Dual mono");
        }
        ui.label(if mono { "Both sides" } else { "Left" });
        channel(ui, 0, &mut left, inputs, false);
        if !mono {
            ui.label("Right");
            channel(ui, 1, &mut right, inputs, false);
        }
    });
    mix.route = if mono {
        ChannelRoute::Mono(left)
    } else {
        ChannelRoute::Pair { left, right }
    };
}

fn additional(ui: &mut Ui, tracks: &mut Tracks, inputs: u16) {
    ui.strong("Audience microphone");
    ui.horizontal_wrapped(|ui| {
        let mut mic = tracks.audience.unwrap_or(Audience {
            channel: 0,
            db: -18,
        });
        channel(ui, 2, &mut mic.channel, inputs, true);
        if mic.channel != 0 {
            ui.add(Slider::new(&mut mic.db, -30..=-6).suffix(" dB"));
        }
        tracks.audience = (mic.channel != 0).then_some(mic);
    });
    if tracks.audience.is_some() {
        ui.colored_label(
            GOLD,
            "This mic goes to viewers and the master. Both signals are scaled to leave headroom.",
        );
    } else {
        ui.colored_label(
            DIM,
            "Choose a separate channel on this mixer to add room sound.",
        );
    }
    ui.add_space(5.);
    ui.strong("Dry channels");
    ui.horizontal_wrapped(|ui| {
        for (i, slot) in tracks.dry.iter_mut().enumerate() {
            channel(ui, i + 3, slot, inputs, true);
            if *slot == 0 {
                tracks.dry_names[i] = studio_audio::StemName::EMPTY;
            } else {
                let mut text = tracks.dry_names[i].as_str().to_owned();
                if ui
                    .add(
                        TextEdit::singleline(&mut text)
                            .desired_width(92.)
                            .hint_text("Name")
                            .char_limit(32),
                    )
                    .spoken("Dry stem name")
                    .changed()
                {
                    tracks.dry_names[i] = studio_audio::StemName::from_lossy(&text);
                }
            }
        }
    });
    ui.colored_label(
        DIM,
        "Each selection saves a 24-bit mono WAV on the main drive only. \
         These files stop first if the drive falls behind.",
    );
}

impl Panel {
    pub(super) fn demo(&mut self, mix: Mix) {
        if std::env::var_os("STUDIO_DEMO_RECALL").is_some() {
            let (inputs, draft) = profile::demo_recall();
            self.load_draft(inputs, draft);
        } else {
            self.draft = Some(mix);
        }
    }
    pub fn open(&self) -> bool {
        self.draft.is_some()
    }

    pub(super) fn toggle_headphone_mute(&mut self) -> Option<bool> {
        self.phones.toggle_mute()
    }

    #[cfg(test)]
    pub(super) fn headphones_muted(&self) -> bool {
        self.phones.muted()
    }

    pub(super) fn encode_bundle_mix(mix: Mix, channels: u16, rate: u32) -> serde_json::Value {
        profile::encode_mix_body(mix, channels, rate)
    }

    pub(super) fn decode_bundle_mix(
        value: &serde_json::Value,
    ) -> Result<(u16, u32, Mix), &'static str> {
        profile::decode_mix_body(value)
    }

    pub(super) fn stage_bundle_mix(
        &mut self,
        camera: String,
        mixer: String,
        channels: u16,
        rate: u32,
        mix: Mix,
    ) {
        self.load_draft(
            profile::Inputs::for_bundle(camera, mixer, channels, rate),
            mix,
        );
    }

    pub(super) fn lock_for_take(&mut self) {
        self.draft = None;
        self.review = None;
        self.clear_consent();
    }

    pub fn summary(&mut self, ui: &mut Ui, session: &Session, finished: bool) {
        let s = session.mix_status();
        let Some(mix) = s.mix else { return };
        let take = session.folder().is_some();
        ui.horizontal_wrapped(|ui| {
            if !finished
                && !session.stopping()
                && !take
                && ui
                    .add_enabled(!s.pending, Button::new("Programme mix…"))
                    .clicked()
            {
                self.draft = Some(mix);
                self.clear_consent();
            }
            ui.colored_label(
                if s.pending { GOLD } else { DIM },
                if s.pending {
                    "Checking channels…".to_owned()
                } else {
                    match mix.route {
                        ChannelRoute::Mono(n) => format!("Ch {n} · dual mono"),
                        route => route.label(),
                    }
                },
            );
            if !self.open() {
                self.phones.programme(ui, session, true);
            }
        });
        if let Some(mic) = mix.tracks.audience {
            ui.colored_label(
                TEAL,
                format!("Audience Ch {} · {} dB in programme", mic.channel, mic.db),
            );
        }
        for input in clipped_inputs(mix, s.raw_clips) {
            ui.colored_label(
                GOLD,
                format!("Ch {input} clipped before mixing. Check input gain."),
            );
        }
        if s.audience_error {
            ui.colored_label(GOLD, "Invalid audience samples muted. Check the mix.");
        }
        if mix.tracks.dry != [0; STEMS] {
            let dry = mix
                .tracks
                .dry
                .iter()
                .enumerate()
                .filter(|(_, n)| **n != 0)
                .map(|(i, n)| {
                    let name = mix.tracks.dry_names[i];
                    if name.is_empty() {
                        n.to_string()
                    } else {
                        format!("{n} ({})", name.as_str())
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            if finished {
                ui.label(format!("Dry WAVs saved · {} · main drive", s.tracks.saved));
            } else {
                ui.colored_label(DIM, format!("Dry Ch {dry} · main drive only"));
            }
        }
        if !finished && mix.tracks.active() {
            ui.horizontal_wrapped(|ui| {
                let mic = mix.tracks.audience.map_or(0, |m| m.channel);
                for (ch, level) in mix
                    .tracks
                    .dry
                    .into_iter()
                    .chain([if mix.tracks.dry.contains(&mic) {
                        0
                    } else {
                        mic
                    }])
                    .zip(s.peaks)
                {
                    if ch == 0 {
                        continue;
                    }
                    let db = if level < 0.0001 {
                        "quiet".into()
                    } else {
                        format!("{:.0} dB", 20. * level.log10())
                    };
                    ui.colored_label(
                        if level >= 0.99 { GOLD } else { DIM },
                        format!("Ch {ch} {db}"),
                    );
                }
            });
        }
        if s.tracks.failed > 0 || s.tracks.report_failed {
            ui.colored_label(
                GOLD,
                if s.tracks.report_failed {
                    "Channel report failed. Check each dry WAV."
                } else {
                    "Dry WAV incomplete. Check Channels.json."
                },
            );
        }
        if mix.preroll.enabled() {
            let seconds = s.preroll_frames as f64 / f64::from(s.rate);
            match s.preroll_saved {
                Some(false) => {
                    ui.colored_label(GOLD, "Pre-roll unavailable. Check the main drive.");
                }
                Some(true) => {
                    ui.label(format!("Pre-roll · {seconds:.1} s saved locally"));
                }
                None if !finished => {
                    ui.colored_label(
                        GOLD,
                        format!("Local pre-roll · {seconds:.1} s of {}", mix.preroll.label()),
                    );
                }
                _ => (),
            }
        }
    }

    fn options(&mut self, ui: &mut Ui, session: &Session, status: MixStatus, mix: &mut Mix) {
        ui.strong("Main channels");
        route(ui, mix, status.input_channels);
        ui.colored_label(
            DIM,
            "One mix feeds the movie, stream, master WAV and optional backup.",
        );
        ui.separator();
        additional(ui, &mut mix.tracks, status.input_channels);
        ui.separator();
        ui.strong("Private pre-roll");
        ui.horizontal_wrapped(|ui| {
            for duration in PreRoll::ALL {
                ui.selectable_value(&mut mix.preroll, duration, duration.label());
            }
        });
        if mix.preroll.enabled() {
            ui.colored_label(
                GOLD,
                "Record saves the recent stereo preview separately in Pre-roll \
                 on the main drive. Changing the mix clears it.",
            );
        } else {
            ui.colored_label(
                DIM,
                "Earlier sound stays out of the stream, movie, master and dry channels.",
            );
        }
        if session.can_monitor() {
            ui.separator();
            ui.strong("Headphones");
            let changed = status.mix != Some(*mix);
            if changed {
                ui.colored_label(DIM, "Apply the mix first. Changing it stops monitoring.");
            }
            self.phones.programme(ui, session, changed);
        }
    }

    fn clear_consent(&mut self) {
        self.phones.clear_consent();
        self.confirmed = false;
        self.private = false;
        self.discard = false;
        self.message = None;
    }

    fn load_draft(&mut self, inputs: profile::Inputs, mix: Mix) {
        self.clear_consent();
        self.review = Some(inputs);
        self.draft = Some(mix);
    }

    fn profile_buttons(
        &mut self,
        ui: &mut Ui,
        session: &mut Session,
        selected: Result<profile::Selection<'_>, &'static str>,
        status: MixStatus,
        mix: &mut Mix,
    ) {
        let ready = selected.is_ok() && status.fresh() && !status.saving;
        let unchanged = status.mix == Some(*mix);
        ui.horizontal_wrapped(|ui| {
            let load = ui.add_enabled(ready, Button::new("Load mix…"))
                .on_hover_text("Replace the draft only. Check the channels before applying.")
                .clicked();
            let save = ui.add_enabled(ready && unchanged, Button::new("Save applied mix…"))
                .on_hover_text("Save device names, format and applied routing. No audio, folders or monitoring settings.")
                .clicked();
            if let Err(reason) = selected {
                ui.colored_label(DIM, reason);
            } else if !ready {
                ui.colored_label(GOLD, "Waiting for mixer");
            }
            if !load && !save {
                return;
            }
            let picker = rfd::FileDialog::new().add_filter("Studio programme mix", &["json"]);
            let path = if load {
                picker.set_title("Load a mix for review").pick_file()
            } else {
                picker.set_title("Save the applied mix").set_file_name("show.mix.json").save_file()
            };
            let Some(path) = path else { return };
            self.clear_consent();
            let result = selected.and_then(|pair| pair.inspect(session)).and_then(|(inputs, applied)| {
                if status.mix != Some(applied) {
                    return Err("The active mix changed. Check the live channels again.");
                }
                if load {
                    *mix = inputs.load(&path)?;
                    self.load_draft(inputs, *mix);
                } else {
                    inputs.save(&path, applied)?;
                    self.message = Some("Applied mix saved. Check the physical wiring before reuse.");
                }
                Ok(())
            });
            if let Err(error) = result {
                self.message = Some(error);
            }
        });
    }

    fn review_mix(&self, ui: &mut Ui, mix: Mix) {
        let Some(inputs) = &self.review else { return };
        ui.add(
            Label::new(RichText::new(format!("Check draft · {}", inputs.mixer())).strong())
                .truncate(),
        )
        .on_hover_text(inputs.mixer());
        let route = match mix.route {
            ChannelRoute::Mono(n) => format!("Dual mono Ch {n}"),
            ChannelRoute::Pair { left, right } => format!("Left {left} · Right {right}"),
        };
        let room = mix.tracks.audience.map_or_else(
            || "Audience off".into(),
            |mic| format!("Audience Ch {} at {} dB to viewers", mic.channel, mic.db),
        );
        ui.colored_label(GOLD, format!("{route} · {room}"));
        let dry = mix
            .tracks
            .dry
            .into_iter()
            .filter(|&n| n != 0)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let dry = if dry.is_empty() { "off" } else { &dry };
        ui.colored_label(
            GOLD,
            format!(
                "Local dry channels {dry} · Private pre-roll {}",
                mix.preroll.label()
            ),
        );
    }

    fn consent(&self, mix: Mix, buffered: bool) -> bool {
        (!buffered || self.discard)
            && (!(self.review.is_some() || mix.tracks.active()) || self.confirmed)
            && (!mix.preroll.enabled() || self.private)
    }

    fn apply_draft(
        &self,
        session: &mut Session,
        expected: Option<Mix>,
        inspect: impl FnOnce(&mut Session) -> Result<(profile::Inputs, Mix), &'static str>,
    ) -> Result<(), &'static str> {
        let mix = self.draft.ok_or("Check the mix before applying.")?;
        let buffered = expected.is_some_and(|m| m.preroll.enabled());
        if !self.consent(mix, buffered) {
            return Err("Review the channels and private settings before applying.");
        }
        if let Some(reviewed) = &self.review {
            let (current, applied) = inspect(session)?;
            if &current != reviewed || expected != Some(applied) {
                return Err("The inputs changed. Check the setup and load the mix again.");
            }
        }
        if session.mix_status().mix != expected {
            return Err("The active mix changed. Check it again before applying.");
        }
        session.set_mix(mix)
    }

    fn dialog(
        &mut self,
        ctx: &Context,
        session: &mut Session,
        selected: Result<profile::Selection<'_>, &'static str>,
    ) -> bool {
        if session.folder().is_some() || session.stopping() {
            if self.open() {
                self.lock_for_take();
            }
            return false;
        }
        let status = session.mix_status();
        let Some(mut mix) = self.draft else {
            return false;
        };
        let original = mix;
        let mut apply = false;
        let mut close = false;
        let modal = Modal::new(Id::new("programme-mix")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 60.).clamp(320., 500.));
            ui.heading("Programme mix");
            ui.label(format!(
                "{} inputs · {} Hz · selection locks when recording starts",
                status.input_channels, status.rate
            ));
            self.profile_buttons(ui, session, selected, status, &mut mix);
            // A frame can arrive between painting and Apply. Require consent
            // whenever pre-roll is enabled, even before the first frame.
            let buffered = status.mix.is_some_and(|m| m.preroll.enabled());
            let footer = if status.mix == Some(mix) {
                166.
            } else if buffered {
                270.
            } else {
                238.
            };
            let footer = footer + 40. + if self.review.is_some() { 58. } else { 0. };
            ui.spacing_mut().scroll = style::ScrollStyle {
                foreground_color: true,
                ..style::ScrollStyle::solid()
            };
            ScrollArea::vertical()
                .max_height((ctx.content_rect().height() - footer).max(86.))
                .auto_shrink([false, true])
                .show(ui, |ui| self.options(ui, session, status, &mut mix));
            if mix != original {
                self.clear_consent();
            }
            ui.separator();
            self.review_mix(ui, mix);
            let changed = status.mix != Some(mix);
            let valid = mix.validate(status.input_channels);
            if let Some(reason) = self.message {
                ui.colored_label(GOLD, reason);
            }
            if let Err(reason) = valid {
                ui.colored_label(GOLD, reason);
            } else if changed {
                if buffered {
                    ui.checkbox(
                        &mut self.discard,
                        "Discard buffered pre-roll when applying this mix.",
                    );
                }
                if mix.tracks.active() || self.review.is_some() {
                    ui.checkbox(
                        &mut self.confirmed,
                        "I checked the programme and local channel selections.",
                    );
                }
                if mix.preroll.enabled() {
                    let label = if mix.tracks.audience.is_some() {
                        "Save earlier sound, including the audience mic, locally."
                    } else {
                        "Save earlier preview sound locally when I record."
                    };
                    ui.checkbox(&mut self.private, label);
                }
            }
            let consent = self.consent(mix, buffered)
                && (self.review.is_none()
                    || (selected.is_ok() && status.fresh() && !status.saving));
            ui.horizontal(|ui| {
                apply = primary(ui, "Apply mix", changed && valid.is_ok() && consent).clicked();
                close = ui.button(if changed { "Cancel" } else { "Done" }).clicked();
                if ui.button("Reset choices").clicked() {
                    mix = Mix::new(status.input_channels).unwrap_or(mix);
                    self.review = None;
                    self.clear_consent();
                }
            });
        });
        self.draft = Some(mix);
        if apply {
            match self.apply_draft(session, status.mix, |s| selected?.inspect(s)) {
                Ok(()) => {
                    *self = Self::default();
                    return true;
                }
                Err(reason) => {
                    self.clear_consent();
                    self.message = Some(reason);
                }
            }
        } else if close || modal.should_close() {
            self.lock_for_take();
        }
        false
    }
}

impl Camera {
    pub(super) fn mix_dialog(&mut self, ctx: &Context) {
        let selected = profile::Selection::new(&self.cameras, self.video, &self.mics, self.sound);
        if let Some(session) = self.session.as_mut()
            && self.audio_mix.dialog(ctx, session, selected)
        {
            self.health.rehearsal = None;
            self.reset_soundcheck();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arming_releases_the_draft_and_unused_consent() {
        let mut panel = Panel {
            draft: Some(Mix::new(2).unwrap()),
            confirmed: true,
            private: true,
            discard: true,
            ..Default::default()
        };
        panel.lock_for_take();
        assert!(!panel.open() && !panel.confirmed && !panel.private && !panel.discard);
    }

    #[test]
    fn identifies_the_physical_clipped_inputs_once_even_in_dual_mono() {
        let mix = Mix {
            route: ChannelRoute::Mono(4),
            tracks: Tracks {
                audience: Some(Audience {
                    channel: 6,
                    db: -12,
                }),
                ..Tracks::default()
            },
            preroll: PreRoll::Off,
        };
        assert_eq!(clipped_inputs(mix, [true, true, true]), [4, 6]);
        assert!(failed(MixStatus {
            raw_clips: [false, true, false],
            ..Default::default()
        }));
    }

    #[test]
    fn short_desk_keeps_mix_actions_on_screen_and_drafts_private() {
        let ctx = Context::default();
        let mut desk = Camera::new(true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(930., 580.));
        let draw = |desk: &mut Camera| {
            ctx.run(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| {
                    assert!(!desk.update(ctx));
                },
            )
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while desk.frame.is_none() || desk.session.as_ref().unwrap().mix_status().mix.is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(12));
            draw(&mut desk);
        }
        let initial = desk.session.as_ref().unwrap().mix_status().mix.unwrap();
        desk.audio_mix.draft = Some(Mix {
            preroll: PreRoll::Seconds60,
            route: ChannelRoute::Mono(1),
            tracks: Tracks {
                dry: [1, 2, 0, 0],
                dry_names: [studio_audio::StemName::EMPTY; STEMS],
                audience: Some(Audience {
                    channel: 2,
                    db: -12,
                }),
            },
        });
        draw(&mut desk);
        draw(&mut desk);
        let painted = draw(&mut desk);
        for label in ["Cancel", "Apply mix", "Reset choices"] {
            assert!(
                painted.shapes.iter().any(|item| {
                    if let Shape::Text(t) = &item.shape
                        && t.galley.text() == label
                    {
                        return screen
                            .intersect(item.clip_rect)
                            .contains_rect(t.visual_bounding_rect());
                    }
                    false
                }),
                "Missing or clipped {label}"
            );
        }
        let s = desk.session.as_ref().unwrap();
        assert!(!s.can_monitor());
        assert_eq!(s.mix_status().mix, Some(initial));
        assert_eq!(s.mix_status().preroll_frames, 0);
        assert!(s.folder().is_none());
        desk.reset();
        assert!(!desk.audio_mix.open());
    }
}
