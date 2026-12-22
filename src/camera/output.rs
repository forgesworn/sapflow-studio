//! An explicit destination, a key-free connection check and a final confirmation.
use super::*;
use std::{path::PathBuf, thread::JoinHandle};
use studio_video::{Endpoint, Viewer};

type Check = Result<(), &'static str>;

pub(super) struct ServerForm {
    pub(super) extra: connections::Extra,
    pub(super) import_message: Option<&'static str>,
    pub(super) local: bool,
    pub(super) port: String,
    pub(super) key: String,
    pub(super) audio_fallback: bool,
    pub(super) low_bitrate_audio: bool,
    pub(super) prefer_hevc: bool,
    pub(super) viewer: String,
    pub(super) address: String,
    pub(super) checking: Option<JoinHandle<Check>>,
    pub(super) checked: Option<(Instant, Check)>,
    pub(super) preferred: Option<PathBuf>,
    pub(super) prepare_error: Option<&'static str>,
}

impl Default for ServerForm {
    fn default() -> Self {
        Self {
            extra: Default::default(),
            import_message: None,
            local: false,
            port: "1935".into(),
            key: String::new(),
            audio_fallback: false,
            low_bitrate_audio: false,
            prefer_hevc: false,
            viewer: String::new(),
            address: String::new(),
            checking: None,
            checked: None,
            preferred: None,
            prepare_error: None,
        }
    }
}

impl ServerForm {
    pub(super) fn for_record_config(config: studio_video::RecordConfig) -> Self {
        Self {
            low_bitrate_audio: config.audio_bitrate_pref() == studio_video::AacBitrate::Kbps192,
            prefer_hevc: config.stream_codec_pref() == studio_video::StreamCodec::Hevc,
            ..Self::default()
        }
    }

    pub(super) fn target(&self) -> Result<Stream, &'static str> {
        let video_codec = if self.prefer_hevc {
            studio_video::StreamCodec::Hevc
        } else {
            studio_video::StreamCodec::H264
        };
        let audio_bitrate = if self.low_bitrate_audio {
            studio_video::AacBitrate::Kbps192
        } else {
            studio_video::AacBitrate::Kbps320
        };
        if self.local {
            let port = self.port.parse().map_err(|_| "Enter a valid port.")?;
            let mut server = LocalServer::new(port, &self.key)?;
            server.audio_fallback = self.audio_fallback;
            server.video_codec = video_codec;
            server.audio_bitrate = audio_bitrate;
            server.secondary = self.extra.destination(&self.key)?;
            Ok(Stream::Server(server))
        } else {
            let mut server = Endpoint::parse(&self.address)?.with_key(&self.key)?;
            server.audio_fallback = self.audio_fallback;
            server.video_codec = video_codec;
            server.audio_bitrate = audio_bitrate;
            server.secondary = self.extra.destination(&self.key)?;
            Ok(Stream::Remote(server))
        }
    }

    fn listener(&self) -> Result<Option<Viewer>, &'static str> {
        if self.viewer.is_empty() {
            return Ok(None);
        }
        Viewer::parse(&self.viewer).map(Some)
    }

    fn target_error(&self, target: &Result<Stream, &'static str>) -> Option<&'static str> {
        (!self.key.is_empty() && (self.local || Endpoint::parse(&self.address).is_ok()))
            .then(|| target.as_ref().err().copied())
            .flatten()
    }

    pub(super) fn connection(&self) -> (Color32, &'static str) {
        if self.local {
            return (DIM, "Local server · publishing untested");
        }
        match self.checked {
            Some((_, Err(_))) => (GOLD, "Check failed. Go back and verify the server."),
            Some((at, Ok(()))) if at.elapsed() >= Duration::from_secs(120) => {
                (DIM, "Earlier TLS check expired · key untested")
            }
            Some((_, Ok(()))) => (TEAL, "TLS verified · key untested"),
            None => (DIM, "Server and key untested"),
        }
    }

    fn forget_key(&mut self, ctx: &Context) {
        self.key.clear();
        self.prepare_error = None;
        self.extra.clear(ctx);
        self.import_message = None;
        self.audio_fallback = false;
        self.low_bitrate_audio = false;
        self.prefer_hevc = false;
        self.viewer.clear();
        ctx.data_mut(|data| {
            data.remove::<text_edit::TextEditState>(Id::new("studio-output-viewer"))
        });
        ctx.data_mut(|data| data.remove::<text_edit::TextEditState>(Id::new("studio-output-key")));
    }

    fn remote(&mut self, ui: &mut Ui) {
        ui.strong("Server");
        let changed = ui
            .add_enabled(
                self.checking.is_none(),
                TextEdit::singleline(&mut self.address)
                    .hint_text("rtmps://host/live")
                    .desired_width(ui.available_width()),
            )
            .spoken("RTMPS server address")
            .changed();
        if changed {
            self.checked = None;
            self.forget_key(ui.ctx());
        }
        let parsed = Endpoint::parse(&self.address);
        if self.checking.as_ref().is_some_and(|job| job.is_finished()) {
            self.checked = Some((
                Instant::now(),
                self.checking
                    .take()
                    .unwrap()
                    .join()
                    .unwrap_or(Err("Could not complete the check.")),
            ));
        }
        ui.horizontal(|ui| {
            if self.checking.is_some() {
                ui.label("Checking connection…");
                ui.ctx().request_repaint_after(Duration::from_millis(80));
            } else if ui
                .add_enabled(parsed.is_ok(), Button::new("Check connection"))
                .clicked()
            {
                let endpoint = parsed.clone().unwrap();
                self.checked = None;
                self.checking = Some(std::thread::spawn(move || endpoint.check()));
            }
            if matches!(self.checked, Some((_, Ok(())))) {
                let (colour, label) = self.connection();
                ui.colored_label(colour, label);
            } else {
                ui.colored_label(DIM, "Sends no key, picture or sound.");
            }
        });
        if let Some((_, Err(message))) = self.checked {
            ui.colored_label(GOLD, message);
        } else if !self.address.is_empty()
            && let Err(message) = parsed
        {
            ui.colored_label(GOLD, message);
        }
    }

    fn edit(
        &mut self,
        ui: &mut Ui,
        ready: bool,
        audio: bool,
        cancel: &mut bool,
    ) -> Option<PathBuf> {
        ui.heading("Stream setup");
        ui.spacing_mut().scroll = style::ScrollStyle {
            foreground_color: true,
            ..style::ScrollStyle::solid()
        };
        let footer =
            212. + if self.target_error(&self.target()).is_some() {
                48.
            } else {
                0.
            } + if self.prepare_error.is_some() {
                24.
            } else {
                0.
            };
        ScrollArea::vertical()
            .id_salt("studio-output-fields")
            .max_height((ui.ctx().content_rect().height() - footer).max(120.))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.add_space(4.);
                let import = ui.horizontal_wrapped(|ui| {
                    let prev = self.local;
                    ui.selectable_value(&mut self.local, false, "RTMPS");
                    ui.selectable_value(&mut self.local, true, "Local RTMP");
                    if self.local != prev {
                        self.forget_key(ui.ctx());
                        self.checking = None;
                        self.checked = None;
                    }
                    audio && !self.local && ui
                        .add_enabled(self.checking.is_none(), Button::new("Import V4V event…"))
                        .clicked()
                }).inner;
                ui.add_space(4.);
                if self.local {
                    ui.label("Use a trusted server on this computer.");
                    ui.horizontal(|ui| {
                        ui.label("rtmp://localhost:");
                        if ui
                            .add(
                                TextEdit::singleline(&mut self.port)
                                    .desired_width(65.)
                                    .hint_text("Port"),
                            )
                            .spoken("Local server port")
                            .changed()
                        {
                            self.forget_key(ui.ctx());
                        }
                        ui.label("/live");
                    });
                } else {
                    if import
                        && let Some(file) = rfd::FileDialog::new()
                            .add_filter("Studio event", &["json"])
                            .pick_file()
                    {
                        match connections::event(&file) {
                            Ok((address, viewer)) => {
                                self.forget_key(ui.ctx());
                                self.checked = None;
                                self.address = address;
                                self.viewer = viewer;
                                self.import_message = Some(
                                    "Check both addresses against the event before entering a key.",
                                );
                            }
                            Err(e) => self.import_message = Some(e),
                        }
                    }
                    if let Some(msg) = self.import_message {
                        ui.colored_label(GOLD, msg);
                    }
                    self.remote(ui);
                }
                ui.add_space(4.);
                ui.strong("Stream key");
                ui.add(
                    TextEdit::singleline(&mut self.key)
                        .id(Id::new("studio-output-key"))
                        .password(true)
                        .desired_width(ui.available_width()),
                )
                .spoken("Stream key");
                ui.colored_label(DIM, "Use your OBS server and key. Studio won’t save them.");
                if audio {
                    ui.separator();
                    ui.checkbox(
                        &mut self.audio_fallback,
                        "Switch to audio only if the link struggles",
                    )
                    .on_hover_text(
                        "For servers that support AAC-only streams. Restore video when the link recovers.",
                    );
                    ui.strong("Check audience sound · optional");
                    ui.add(
                        TextEdit::singleline(&mut self.viewer)
                            .id(Id::new("studio-output-viewer"))
                            .hint_text("https://host/live/event/index.m3u8")
                            .desired_width(ui.available_width()),
                    )
                    .spoken("Audience sound check URL");
                    match self.listener() {
                        Err(reason) => ui.colored_label(GOLD, reason),
                        Ok(Some(viewer)) if viewer.is_public_programme() => ui.colored_label(
                            DIM,
                            "Checks the public mix when sending. A holding screen may be silent.",
                        ),
                        Ok(Some(_)) => {
                            ui.colored_label(DIM, "Checks the Sapflow viewer feed when sending.")
                        }
                        Ok(None) => ui.colored_label(
                            DIM,
                            "Use a Sapflow link or https://host/live-programme/event/stereo.m3u8",
                        ),
                    };
                    self.extra.edit(ui);
                    ui.checkbox(
                        &mut self.low_bitrate_audio,
                        "Use 192 kb/s AAC for severe 4G links",
                    )
                    .on_hover_text(
                        "Keep 320 kb/s by default; opt in to 192 kb/s on constrained 4G uplinks.",
                    );
                    ui.checkbox(
                        &mut self.prefer_hevc,
                        "Prefer HEVC stream (Enhanced RTMP, H.264 fallback)",
                    )
                    .on_hover_text(
                        "Negotiates Enhanced RTMP hvc1 if supported by the server; falls back to H.264 without downgrading TLS.",
                    );
                }
            });
        let target = self.target();
        if let Some(reason) = self.target_error(&target) {
            ui.colored_label(GOLD, reason);
        }
        ui.separator();
        if let Some(reason) = self.prepare_error {
            ui.colored_label(GOLD, reason);
        } else {
            ui.label("Next, check your recording folders with a temporary file. You’ll confirm before sending.");
        }
        let mut folder = None;
        ui.horizontal(|ui| {
            let label = if self.preferred.is_some() {
                "Review gig check"
            } else {
                "Choose folder…"
            };
            if primary(
                ui,
                label,
                ready
                    && target.is_ok()
                    && self.listener().is_ok()
                    && (self.local || self.checking.is_none()),
            )
            .clicked()
            {
                folder = self.preferred.clone().or_else(|| {
                    rfd::FileDialog::new()
                        .set_title("Check the main recording folder")
                        .pick_folder()
                });
            }
            *cancel = ui.button("Cancel").clicked();
        });
        folder
    }
}

impl Camera {
    pub(super) fn server_dialog(&mut self, ctx: &Context) {
        let ready = self.frame.is_some()
            && self.camera_ready()
            && !self.status.finished()
            && self.last_image.elapsed() < Duration::from_secs(1)
            && soundcheck::programme_ready(
                self.status.has_audio(),
                self.session
                    .as_ref()
                    .map(Session::mix_status)
                    .unwrap_or_default(),
            );
        let Some(form) = &mut self.server else { return };
        let mut cancel = false;
        let modal = Modal::new(Id::new("studio-output"))
            .frame(Frame::popup(&ctx.style()).inner_margin(18))
            .show(ctx, |ui| {
                ui.set_width((ctx.content_rect().width() - 56.).clamp(320., 500.));
                form.edit(ui, ready, self.status.has_audio(), &mut cancel)
            });
        if cancel || modal.should_close() || self.status.finished() {
            self.cancel_server(ctx);
        } else if let Some(folder) = modal.inner {
            form.prepare_error = None;
            self.gig = Some(gig::Gig::for_folder(
                folder,
                self.backup.folder.as_ref(),
                self.status.audio_format(),
            ));
        }
    }

    pub(super) fn cancel_server(&mut self, ctx: &Context) {
        if let Some(mut form) = self.server.take() {
            form.forget_key(ctx);
        }
    }

    pub(super) fn send_confirmed(&mut self, ctx: &Context, parent: &std::path::Path) {
        let form = self.server.as_ref().unwrap();
        self.record_config.stream_codec = if form.prefer_hevc {
            studio_video::StreamCodec::Hevc as u32
        } else {
            studio_video::StreamCodec::H264 as u32
        };
        self.record_config.stream_audio_bitrate_bps = if form.low_bitrate_audio {
            studio_video::AacBitrate::Kbps192.bps()
        } else {
            studio_video::AacBitrate::Kbps320.bps()
        };
        let target = form
            .target()
            .and_then(|stream| Ok((stream, form.listener()?)));
        match target {
            Ok((stream, viewer)) => {
                let destination = match &stream {
                    Stream::Remote(s) => s.host().to_owned(),
                    _ => "local server".into(),
                };
                self.start_take(parent, Some(stream));
                if self.message.is_some()
                    && !self.has_take()
                    && self.session.as_ref().is_some_and(|s| {
                        s.stream_status().is_none() && !s.stopping() && !s.status().finished()
                    })
                {
                    // Local preparation failed before any publisher existed.
                    // Keep the still-open, masked form only. A retry must
                    // pass a fresh drive check and explicit confirmation.
                    let form = self.server.as_mut().unwrap();
                    form.preferred = Some(parent.to_owned());
                    form.prepare_error = self.message.take();
                    return;
                }
                if self.message.is_none() {
                    self.destination = Some(destination);
                    self.viewer = viewer;
                }
            }
            Err(e) => self.message = Some(e),
        }
        // A sender's eventual result (including authentication failure)
        // never returns credentials to setup.
        self.cancel_server(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND_SECRET: &str = "srtpassphrase12345";

    fn paint_output(
        ctx: &Context,
        desk: &mut Camera,
        screen: Rect,
        events: Vec<Event>,
        secrets: &[&str],
    ) -> (Vec<(String, Rect)>, accesskit::TreeUpdate) {
        let output = ctx.run(
            RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |ctx| assert!(!desk.update(ctx)),
        );
        let tree = output
            .platform_output
            .accesskit_update
            .expect("The desktop must emit AccessKit updates");
        let dump = format!("{tree:?}");
        for &secret in secrets {
            assert!(!dump.contains(secret), "AccessKit leaked secret");
        }
        let labels = output
            .shapes
            .into_iter()
            .filter_map(|shape| {
                let epaint::Shape::Text(text) = shape.shape else {
                    return None;
                };
                let label = text.galley.text();
                for &secret in secrets {
                    assert!(!label.contains(secret), "Painted text leaked secret");
                }
                let bounds = Rect::from_min_size(text.pos, text.galley.size());
                (screen.contains_rect(bounds) && shape.clip_rect.contains_rect(bounds))
                    .then(|| (label.to_owned(), bounds))
            })
            .collect();
        (labels, tree)
    }

    #[test]
    fn accesskit_server_controls_keep_the_stream_key_private() {
        use crate::accesskit_tests::{
            SAMPLE, button, checkbox, control, field, password, password_secret, render,
        };

        let mut empty = ServerForm::default();
        let empty_tree = render(|ctx| {
            CentralPanel::default().show(ctx, |ui| {
                assert!(empty.edit(ui, false, true, &mut false).is_none());
            });
        });
        control(
            &empty_tree,
            accesskit::Role::TextInput,
            "RTMPS server address",
        );
        control(&empty_tree, accesskit::Role::PasswordInput, "Stream key");
        control(
            &empty_tree,
            accesskit::Role::TextInput,
            "Audience sound check URL",
        );
        button(&empty_tree, "Check connection", false);
        button(&empty_tree, "Import V4V event…", true);
        button(&empty_tree, "Choose folder…", false);
        button(&empty_tree, "Cancel", true);

        let mut form = ServerForm {
            extra: connections::Extra::enabled_for_test(
                "127.0.0.1:9000",
                "live/backup",
                SECOND_SECRET,
            ),
            key: SAMPLE.into(),
            address: "rtmps://example.invalid/live".into(),
            viewer: "https://example.invalid/live/show/index.m3u8".into(),
            ..Default::default()
        };
        for local in [false, true] {
            form.local = local;
            let tree = render(|ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    assert!(form.edit(ui, false, true, &mut false).is_none());
                });
            });
            if local {
                field(&tree, "Local server port", &form.port);
            } else {
                field(&tree, "RTMPS server address", &form.address);
                button(&tree, "Check connection", true);
                button(&tree, "Import V4V event…", true);
            }
            checkbox(&tree, "Switch to audio only if the link struggles", false);
            field(&tree, "Audience sound check URL", &form.viewer);
            checkbox(&tree, "Also send audio to a separate SRT receiver", true);
            field(
                &tree,
                "Secondary receiver IP address and port",
                "127.0.0.1:9000",
            );
            field(&tree, "Public SRT stream path", "live/backup");
            password(&tree, "Stream key");
            password_secret(&tree, "SRT passphrase", SECOND_SECRET);
            checkbox(&tree, "Use 192 kb/s AAC for severe 4G links", false);
            checkbox(
                &tree,
                "Prefer HEVC stream (Enhanced RTMP, H.264 fallback)",
                false,
            );
            button(&tree, "Choose folder…", false);
            button(&tree, "Cancel", true);
            assert!(form.checking.is_none());
        }
    }

    #[test]
    fn short_desk_keeps_output_footer_and_errors_accessible_with_audio() {
        use crate::accesskit_tests::{
            MIN_VIEWPORT, SAMPLE, button, checkbox, control, password, password_secret, within,
        };

        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        ctx.enable_accesskit();
        let screen = Rect::from_min_size(Pos2::ZERO, MIN_VIEWPORT);
        let mut desk = Camera::new(true);
        let timeout = Instant::now() + Duration::from_secs(8);
        while !desk.demo_ready()
            || !soundcheck::programme_ready(
                desk.status.has_audio(),
                desk.session
                    .as_ref()
                    .map(Session::mix_status)
                    .unwrap_or_default(),
            )
        {
            assert!(Instant::now() < timeout);
            std::thread::sleep(Duration::from_millis(15));
            let _ = paint_output(&ctx, &mut desk, screen, vec![], &[]);
        }
        assert!(desk.status.has_audio());

        desk.server = Some(ServerForm::default());
        for _ in 0..2 {
            let _ = paint_output(&ctx, &mut desk, screen, vec![], &[]);
        }
        let (labels, tree) = paint_output(&ctx, &mut desk, screen, vec![], &[]);
        let secondary = "Also send audio to a separate SRT receiver";
        for expected in [
            "Import V4V event…",
            secondary,
            "Use a Sapflow link or https://host/live-programme/event/stereo.m3u8",
            "Choose folder…",
            "Cancel",
        ] {
            assert!(
                labels.iter().any(|(text, _)| text == expected),
                "{expected} clipped or missing before scrolling"
            );
        }
        within(checkbox(&tree, secondary, false), MIN_VIEWPORT, secondary);

        let path_error = "Use a different event path for the secondary receiver.";
        let next_step = "Next, check your recording folders with a temporary file. You’ll confirm before sending.";
        desk.server = Some(ServerForm {
            extra: connections::Extra::enabled_for_test(
                "127.0.0.1:9000",
                "live/event-backup",
                SECOND_SECRET,
            ),
            import_message: Some("Check both addresses against the event before entering a key."),
            key: "event-backup".into(),
            viewer: "http://example.invalid/live/show/index.m3u8".into(),
            address: "rtmps://example.invalid/live".into(),
            checked: Some((
                Instant::now(),
                Err("Could not reach the server. Check the address and try again."),
            )),
            ..Default::default()
        });
        for _ in 0..2 {
            let _ = paint_output(&ctx, &mut desk, screen, vec![], &[SECOND_SECRET]);
        }
        let (labels, tree) = paint_output(&ctx, &mut desk, screen, vec![], &[SECOND_SECRET]);
        for expected in [
            "Stream setup",
            path_error,
            next_step,
            "Choose folder…",
            "Cancel",
        ] {
            assert!(
                labels.iter().any(|(text, _)| text == expected),
                "{expected} clipped or missing at minimum viewport: {labels:?}"
            );
        }
        let key_mask = "•".repeat("event-backup".chars().count());
        let key_node = control(&tree, accesskit::Role::PasswordInput, "Stream key");
        assert_eq!(key_node.value(), Some(key_mask.as_str()));
        let key_runs: String = tree
            .nodes
            .iter()
            .filter(|(id, child)| {
                key_node.children().contains(id) && child.role() == accesskit::Role::TextRun
            })
            .filter_map(|(_, child)| child.value())
            .collect();
        assert_eq!(key_runs, key_mask);
        password_secret(&tree, "SRT passphrase", SECOND_SECRET);
        within(
            button(&tree, "Choose folder…", false),
            MIN_VIEWPORT,
            "Choose folder…",
        );
        within(button(&tree, "Cancel", true), MIN_VIEWPORT, "Cancel");

        let prepare_error = "Choose a backup folder on a different drive from the main recording.";
        let form = desk.server.as_mut().unwrap();
        form.preferred = Some(std::env::temp_dir());
        form.prepare_error = Some(prepare_error);
        for _ in 0..2 {
            let _ = paint_output(&ctx, &mut desk, screen, vec![], &[SECOND_SECRET]);
        }
        let (labels, tree) = paint_output(&ctx, &mut desk, screen, vec![], &[SECOND_SECRET]);
        for expected in [path_error, prepare_error, "Review gig check", "Cancel"] {
            assert!(
                labels.iter().any(|(text, _)| text == expected),
                "{expected} clipped or missing with both errors: {labels:?}"
            );
        }
        within(
            button(&tree, "Review gig check", false),
            MIN_VIEWPORT,
            "Review gig check",
        );
        within(button(&tree, "Cancel", true), MIN_VIEWPORT, "Cancel");

        let form = desk.server.as_mut().unwrap();
        form.key = SAMPLE.into();
        form.viewer = "https://example.invalid/live/show/index.m3u8".into();
        assert!(form.target().is_ok(), "{:?}", form.target().err());
        assert!(form.listener().is_ok());
        for _ in 0..2 {
            let _ = paint_output(&ctx, &mut desk, screen, vec![], &[SAMPLE, SECOND_SECRET]);
        }
        let (labels, tree) =
            paint_output(&ctx, &mut desk, screen, vec![], &[SAMPLE, SECOND_SECRET]);
        password(&tree, "Stream key");
        password_secret(&tree, "SRT passphrase", SECOND_SECRET);
        within(
            button(&tree, "Review gig check", true),
            MIN_VIEWPORT,
            "Review gig check",
        );
        within(button(&tree, "Cancel", true), MIN_VIEWPORT, "Cancel");

        ctx.data_mut(|data| {
            data.insert_temp(
                Id::new("studio-output-key"),
                text_edit::TextEditState::default(),
            );
            data.insert_temp(
                Id::new("studio-output-viewer"),
                text_edit::TextEditState::default(),
            );
            data.insert_temp(
                Id::new(connections::PASSWORD),
                text_edit::TextEditState::default(),
            );
        });
        let cancel_pos = labels
            .iter()
            .rev()
            .find(|(text, _)| text == "Cancel")
            .expect("Cancel visible at minimum viewport")
            .1
            .center();
        let _ = paint_output(
            &ctx,
            &mut desk,
            screen,
            vec![Event::PointerMoved(cancel_pos)],
            &[SAMPLE, SECOND_SECRET],
        );
        for pressed in [true, false] {
            let _ = paint_output(
                &ctx,
                &mut desk,
                screen,
                vec![Event::PointerButton {
                    pos: cancel_pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
                &[SAMPLE, SECOND_SECRET],
            );
        }
        assert!(desk.server.is_none());
        assert!(!desk.has_take() && !desk.busy());
        for id in [
            Id::new("studio-output-key"),
            Id::new("studio-output-viewer"),
            Id::new(connections::PASSWORD),
        ] {
            assert!(
                ctx.data_mut(|d| d.get_temp::<text_edit::TextEditState>(id))
                    .is_none()
            );
        }
    }

    #[test]
    fn only_preparation_failure_keeps_the_current_masked_form_for_retry() {
        use crate::accesskit_tests::MIN_VIEWPORT;

        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        ctx.enable_accesskit();
        let screen = Rect::from_min_size(Pos2::ZERO, MIN_VIEWPORT);
        let mut desk = Camera::new(true);
        let timeout = Instant::now() + Duration::from_secs(8);
        while !desk.demo_ready()
            || !soundcheck::programme_ready(
                desk.status.has_audio(),
                desk.session
                    .as_ref()
                    .map(Session::mix_status)
                    .unwrap_or_default(),
            )
        {
            assert!(Instant::now() < timeout);
            std::thread::sleep(Duration::from_millis(15));
            let _ = paint_output(&ctx, &mut desk, screen, vec![], &[]);
        }
        let invalid = std::env::current_exe().unwrap();
        desk.server = Some(ServerForm {
            local: true,
            key: "private-demo-key".into(),
            ..Default::default()
        });
        desk.send_confirmed(&ctx, &invalid);
        let form = desk.server.as_ref().unwrap();
        assert!(form.prepare_error.is_some());
        assert_eq!(form.key, "private-demo-key");
        assert_eq!(form.preferred.as_ref(), Some(&invalid));
        assert!(!desk.has_take() && desk.destination.is_none());
        assert!(desk.session.as_ref().unwrap().stream_status().is_none());
        for _ in 0..2 {
            let _ = paint_output(&ctx, &mut desk, screen, vec![], &["private-demo-key"]);
        }
        let (labels, _) = paint_output(&ctx, &mut desk, screen, vec![], &["private-demo-key"]);
        for expected in ["Review gig check", "Cancel"] {
            assert!(
                labels.iter().any(|(text, _)| text == expected),
                "{expected} clipped after preparation failure: {labels:?}"
            );
        }
        desk.cancel_server(&ctx);
        assert!(desk.server.is_none());
        assert!(
            ctx.data_mut(|d| d.get_temp::<text_edit::TextEditState>(Id::new("studio-output-key")))
                .is_none()
        );
        desk.server = Some(ServerForm {
            key: "private-demo-key".into(),
            ..Default::default()
        });
        desk.send_confirmed(&ctx, &invalid);
        assert!(desk.server.is_none() && desk.message.is_some());
        assert!(!desk.has_take());
    }

    #[test]
    fn setup_separates_a_recent_connection_check_from_permission_to_publish() {
        let mut form = ServerForm::default();
        assert_eq!(form.connection().0, DIM);
        form.checked = Some((Instant::now(), Ok(())));
        assert_eq!(form.connection(), (TEAL, "TLS verified · key untested"));
        assert!(form.target().is_err());
        form.checked = Some((Instant::now() - Duration::from_secs(121), Ok(())));
        assert_eq!(form.connection().0, DIM);
        form.checked = Some((Instant::now(), Err("offline")));
        assert_eq!(form.connection().0, GOLD);
        form.local = true;
        assert_eq!(form.connection().0, DIM);
    }

    #[test]
    fn public_return_is_optional_and_never_derived_from_the_publish_key() {
        let mut form = ServerForm {
            key: "fixture".into(),
            ..Default::default()
        };
        assert!(form.listener().unwrap().is_none());
        form.viewer = "https://example.invalid/live-programme/show/stereo.m3u8".into();
        assert!(form.listener().unwrap().unwrap().is_public_programme());
        form.viewer.push_str("?key=fixture");
        assert!(form.listener().is_err());
    }

    #[test]
    fn destination_is_explicit_and_modes_do_not_fall_back() {
        let mut form = ServerForm {
            key: "fixture".into(),
            ..Default::default()
        };
        assert!(form.target().is_err());
        form.address = "rtmp://example.invalid/live".into();
        assert!(form.target().is_err());
        form.address = "rtmps://example.invalid/live".into();
        assert!(matches!(form.target(), Ok(Stream::Remote(_))));
        form.viewer = "https://example.invalid/live/event/index.m3u8".into();
        form.audio_fallback = true;
        assert!(form.listener().unwrap().is_some());
        let Stream::Remote(server) = form.target().unwrap() else {
            panic!()
        };
        assert!(server.audio_fallback);
        form.forget_key(&Context::default());
        assert!(form.listener().unwrap().is_none());
        assert!(!form.audio_fallback);
        assert!(form.target().is_err());
    }
}
