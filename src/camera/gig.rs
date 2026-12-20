//! Review live input, a disposable write test and previous rehearsal evidence.
//! Opening this panel never starts a publisher or a take.
use super::*;
use std::{
    path::{Path, PathBuf},
    thread::JoinHandle,
};
use studio_audio::{BackupFolder, FolderCheck, Format};
const DRIVE_FRESH: Duration = Duration::from_secs(60);

type Probe = Result<FolderCheck, &'static str>;

struct Report {
    main: Probe,
    backup: Option<Probe>,
    started: Instant,
}

impl Report {
    fn check(path: &Path, backup: Option<&BackupFolder>, format: Option<Format>) -> Self {
        let started = Instant::now();
        let main = studio_audio::check_folder(path, format);
        let backup = backup.map(|b| {
            b.check(path)?;
            studio_audio::check_folder(b.path(), format)
        });
        Self {
            main,
            backup,
            started,
        }
    }

    fn usable(&self) -> bool {
        self.main.is_ok_and(|c| !c.low()) && !matches!(self.backup, Some(Err(_)))
    }
}

#[derive(Default)]
pub(super) struct Gig {
    pub folder: Option<PathBuf>,
    pending: Option<JoinHandle<Report>>,
    report: Option<Report>,
}

impl Gig {
    pub fn for_folder(
        folder: PathBuf,
        backup: Option<&BackupFolder>,
        format: Option<Format>,
    ) -> Self {
        let mut check = Self {
            folder: Some(folder),
            ..Default::default()
        };
        check.run(backup, format);
        check
    }

    fn run(&mut self, backup: Option<&BackupFolder>, format: Option<Format>) {
        let Some(path) = self.folder.clone() else {
            return;
        };
        let backup = backup.cloned();
        self.report = None;
        self.pending = std::thread::Builder::new()
            .name("Studio drive check".into())
            .spawn(move || Report::check(&path, backup.as_ref(), format))
            .ok();
    }

    fn poll(&mut self) {
        if self.pending.as_ref().is_some_and(|j| j.is_finished()) {
            self.report = self.pending.take().unwrap().join().ok();
        }
    }

    fn can_start(&self) -> bool {
        self.report.as_ref().is_some_and(Report::usable)
    }

    fn mounted(&self) -> bool {
        self.folder
            .as_ref()
            .zip(self.report.as_ref())
            .is_some_and(|(dir, report)| report.main.is_ok_and(|c| c.still_mounted(dir)))
    }

    fn drives(&mut self, ui: &mut Ui, backup: &mut backup::Backup, format: Option<Format>) {
        self.poll();
        let mut again = false;
        ui.horizontal(|ui| {
            ui.strong("Recording drives");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.folder.is_some() && self.pending.is_none() {
                    again = ui.small_button("Recheck drives").clicked();
                }
                let label = if self.folder.is_some() {
                    "Change folder…"
                } else {
                    "Choose main folder…"
                };
                if ui.button(label).clicked()
                    && let Some(dir) = rfd::FileDialog::new()
                        .set_title("Check a folder for the main recording")
                        .pick_folder()
                {
                    self.folder = Some(dir);
                    again = true;
                }
            });
        });
        let before = backup.folder.clone();
        if format.is_some() {
            backup.choose(ui);
        }
        if again || backup.folder != before {
            self.run(backup.folder.as_ref(), format);
        }
        if let Some(path) = &self.folder {
            let stale = self
                .report
                .as_ref()
                .is_some_and(|r| r.started.elapsed() >= DRIVE_FRESH);
            let status = |result| drive_status(result, self.pending.is_some(), stale);
            let (colour, text) = status(self.report.as_ref().map(|r| r.main));
            line(ui, "Main", colour, &text);
            path_label(ui, path);
            if backup.folder.is_some() {
                let (colour, text) = status(self.report.as_ref().and_then(|r| r.backup));
                line(ui, "Backup", colour, &text);
            }
        } else {
            ui.colored_label(
                DIM,
                "Studio tests each folder with a small file, then removes it.",
            );
        }
    }
}

fn drive_status(result: Option<Probe>, pending: bool, stale: bool) -> (Color32, String) {
    match result {
        None if pending => (DIM, "Checking…".into()),
        None => (GOLD, "Check unavailable. Try again.".into()),
        Some(Err(e)) => (GOLD, e.into()),
        Some(Ok(c)) if c.low() => (GOLD, "Low space · 15 min of WAV or less".into()),
        Some(Ok(_)) if stale => (
            DIM,
            "Last checked over a minute ago. Recheck drives.".into(),
        ),
        Some(Ok(c)) => match c.free_bytes {
            Some(bytes) => (
                TEAL,
                format!("Write passed   ·   {:.2} GB free", bytes as f64 / 1e9),
            ),
            None => (GOLD, "Write passed · free space unknown".into()),
        },
    }
}

fn line(ui: &mut Ui, label: &str, colour: Color32, text: &str) {
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(vec2(88., 16.), Layout::left_to_right(Align::Center), |ui| {
            ui.colored_label(DIM, label);
        });
        ui.colored_label(colour, text);
    });
}

fn path_label(ui: &mut Ui, path: &Path) {
    let label = path.display().to_string();
    ui.add(Label::new(RichText::new(&label).color(DIM)).truncate())
        .on_hover_text(label);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Stay,
    Close,
    Setup,
    Back,
    Rehearse,
    Send,
}

impl Camera {
    pub(super) fn gig_dialog(&mut self, ctx: &Context) {
        let Some(mut gig) = self.gig.take() else {
            return;
        };
        let mut action = Action::Stay;
        let sending = self.server.is_some();
        let stale = self.frame.is_none() || self.last_image.elapsed() >= Duration::from_secs(1);
        let ready = !stale && !self.status.finished() && !self.stopping() && !self.has_take();
        #[cfg(not(target_os = "macos"))]
        let ready = ready && self.status.ready() && self.status.stream_issue().is_none();
        let modal = Modal::new(Id::new("studio-gig-check"))
            .frame(Frame::popup(&ctx.style()).inner_margin(18))
            .show(ctx, |ui| {
                ui.set_width(508.);
                ui.spacing_mut().item_spacing.y = 4.;
                ui.horizontal(|ui| {
                    ui.heading("Gig check");
                    if self.video.is_none() {
                        tag(ui, "TEST PATTERN", BLUE);
                    }
                    if sending {
                        tag(ui, "BEFORE SENDING", GOLD);
                    }
                });
                let sources = format!("{}   ·   {}", self.source_name(), self.audio_name());
                ui.add(Label::new(&sources).truncate())
                    .on_hover_text(sources);
                if let Some(form) = &self.server {
                    let destination = if form.local {
                        format!("Local RTMP · port {}", form.port)
                    } else {
                        form.address.clone()
                    };
                    ui.add(Label::new(RichText::new(&destination).strong()).truncate())
                        .on_hover_text(destination);
                }
                ui.separator();
                ScrollArea::vertical()
                    .id_salt("gig-results")
                    // A centred modal starts with the previous frame's size.
                    // Let it grow immediately as the sound and drive rows appear.
                    .min_scrolled_height(370.)
                    .max_height(370.)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        self.gig_sound(ui, stale);
                        ui.separator();
                        gig.drives(ui, &mut self.backup, self.status.audio_format());
                        ui.separator();
                        self.gig_stream(ui);
                    });
                ui.separator();
                if sending {
                    ui.colored_label(
                        GOLD,
                        "Sending may put you live immediately or replace a live stream.",
                    );
                }
                ui.horizontal(|ui| {
                    if sending {
                        if primary(ui, "Send and record", ready && gig.can_start()).clicked() {
                            action = Action::Send;
                        }
                        if ui.button("Back").clicked() {
                            action = Action::Back;
                        }
                        if ui.button("Cancel").clicked() {
                            action = Action::Close;
                        }
                    } else {
                        if primary(ui, "Rehearse privately", ready && gig.can_start())
                            .on_hover_text(
                                "Record privately in the checked folder. Nothing goes to a server.",
                            )
                            .clicked()
                        {
                            action = Action::Rehearse;
                        }
                        if ui
                            .add_enabled(ready, Button::new("Stream setup…"))
                            .clicked()
                        {
                            action = Action::Setup;
                        }
                        if ui.button("Close").clicked() {
                            action = Action::Close;
                        }
                    }
                });
            });
        if modal.should_close() || self.status.finished() {
            action = Action::Close;
        }
        if matches!(action, Action::Rehearse | Action::Send) && !gig.mounted() {
            // A different volume may have appeared under the same path.
            // Require a fresh choice before writing to that location.
            gig.report.as_mut().unwrap().main = Err("Drive changed. Choose the main folder again.");
            action = Action::Stay;
        }
        match action {
            Action::Stay => self.gig = Some(gig),
            Action::Close => self.cancel_server(ctx),
            Action::Setup => {
                self.server = Some(ServerForm {
                    preferred: gig.folder,
                    ..Default::default()
                })
            }
            Action::Back => self.server.as_mut().unwrap().preferred = gig.folder,
            Action::Rehearse => {
                self.start_take(gig.folder.as_deref().unwrap(), Some(Stream::Rehearsal))
            }
            Action::Send => self.send_confirmed(ctx, gig.folder.as_deref().unwrap()),
        }
    }

    fn gig_sound(&mut self, ui: &mut Ui, stale: bool) {
        let advice = self.mix();
        ui.horizontal(|ui| {
            ui.strong("Sound");
            ui.colored_label(advice.colour, advice.title);
            if self.status.has_audio() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Reset peaks").clicked() {
                        self.reset_soundcheck();
                    }
                });
            }
        });
        if let Some(format) = self.status.audio_format() {
            ui.scope(|ui| {
                ui.spacing_mut().interact_size.y = 18.;
                self.meters(ui);
            });
            let gb = f64::from(format.rate) * f64::from(format.channels) * 3. * 3600. / 1e9;
            ui.colored_label(
                DIM,
                format!(
                    "24-bit WAV   ·   {} Hz   ·   {gb:.2} GB/hour per drive, plus video",
                    format.rate
                ),
            );
        }
        ui.colored_label(
            if self.status.has_audio() { DIM } else { GOLD },
            if self.status.has_audio() {
                advice.detail
            } else {
                "The stream will be silent. Choose your mixer under Change inputs."
            },
        );
        if stale {
            ui.colored_label(GOLD, "Waiting for a fresh picture.");
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(issue) = self.status.stream_issue() {
            ui.colored_label(GOLD, issue);
        }
    }

    fn gig_stream(&self, ui: &mut Ui) {
        ui.strong("Stream");
        if self.rehearsed() {
            line(
                ui,
                "Rehearsal",
                TEAL,
                "Last private stream received · WAV saved",
            );
        } else {
            line(
                ui,
                "Rehearsal",
                DIM,
                "Try a private rehearsal with these inputs.",
            );
        }
        if let Some(form) = &self.server {
            let (colour, text) = form.connection();
            line(ui, "Connection", colour, text);
            let mode = if form.audio_fallback {
                "Auto reconnect · audio-only fallback"
            } else {
                "Auto reconnect"
            };
            line(ui, "Recovery", DIM, mode);
            form.extra.review(ui);
            if !form.viewer.is_empty() {
                ui.add(Label::new(format!("Listen · {}", form.viewer)).truncate())
                    .on_hover_text(&form.viewer);
            }
        } else {
            line(
                ui,
                "Server",
                DIM,
                "Use Stream setup to check your connection.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, thread};

    const FORMAT: Format = Format {
        rate: 48000,
        channels: 2,
    };

    #[test]
    fn a_requested_backup_on_the_main_volume_stops_the_check() {
        let root = std::env::temp_dir();
        let backup = BackupFolder::select(root.clone()).unwrap();
        let report = Report::check(&root, Some(&backup), Some(FORMAT));
        assert!(report.main.is_ok() && matches!(report.backup, Some(Err(_))));
        assert!(!report.usable());
        assert_eq!(drive_status(report.backup, false, false).0, GOLD);
        assert_eq!(drive_status(Some(report.main), false, true).0, DIM);
        assert_eq!(drive_status(None, true, false).0, DIM);
        let path = std::env::current_exe().unwrap();
        assert!(!Report::check(&path, None, Some(FORMAT)).usable());
    }

    fn paint(ctx: &Context, desk: &mut Camera, events: Vec<Event>) -> Vec<(String, Rect)> {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(930., 580.));
        let output = ctx.run(
            RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            },
            |ctx| assert!(!desk.update(ctx)),
        );
        output
            .shapes
            .into_iter()
            .filter_map(|shape| {
                let epaint::Shape::Text(text) = shape.shape else {
                    return None;
                };
                let bounds = Rect::from_min_size(text.pos, text.galley.size());
                let label = text.galley.text();
                assert!(!label.contains("private-demo-key"));
                (screen.contains_rect(bounds) && shape.clip_rect.contains_rect(bounds))
                    .then(|| (label.to_owned(), bounds))
            })
            .collect()
    }

    fn wait(ctx: &Context, desk: &mut Camera, ready: impl Fn(&Camera) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !ready(desk) {
            assert!(Instant::now() < end, "{:?}", desk.status.error());
            thread::sleep(Duration::from_millis(15));
            paint(ctx, desk, vec![]);
        }
    }

    fn click(ctx: &Context, desk: &mut Camera, caption: &str) {
        for _ in 0..3 {
            paint(ctx, desk, vec![]);
        }
        let labels = paint(ctx, desk, vec![]);
        let pos = labels
            .iter()
            .rev()
            .find(|(label, _)| label == caption)
            .unwrap_or_else(|| panic!("{caption} not visible at minimum window size. {labels:?}"))
            .1
            .center();
        paint(ctx, desk, vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            paint(
                ctx,
                desk,
                vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "requires hardware H.264 encoders")]
    fn a_failed_connection_leaves_the_wav_advancing() {
        // Accept and immediately close the local connection during setup.
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        let mut desk = Camera::new(true);
        let deadline = Instant::now() + Duration::from_secs(15);
        let poll = |desk: &mut Camera| {
            assert!(Instant::now() < deadline, "{:?}", desk.status);
            drop(listener.accept());
            std::thread::sleep(Duration::from_millis(25));
            paint(&ctx, desk, vec![]);
            assert_eq!(desk.status.error(), None);
        };
        wait(&ctx, &mut desk, Camera::demo_ready);
        desk.server = Some(ServerForm {
            local: true,
            port: listener.local_addr().unwrap().port().to_string(),
            key: "rehearsal".into(),
            preferred: Some(std::env::temp_dir()),
            ..Default::default()
        });
        click(&ctx, &mut desk, "Review gig check");
        wait(&ctx, &mut desk, |d| d.gig.as_ref().unwrap().can_start());
        assert!(!desk.has_take());
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        click(&ctx, &mut desk, "Send and record");
        assert!(desk.server.is_none() && desk.gig.is_none() && desk.has_take());
        let written = loop {
            poll(&mut desk);
            let session = desk.session.as_ref().unwrap();
            if matches!(session.stream_status(), Some(StreamStatus::Failed(_)))
                && desk.health.wav_running()
            {
                assert!(session.last_sent().is_none());
                break session.wav_frames();
            }
        };
        while desk.session.as_ref().unwrap().wav_frames() < written + 24000 {
            poll(&mut desk);
        }
        assert!(desk.health.wav_running());
        desk.session.as_mut().unwrap().stop();
        while !desk.status.finished() {
            poll(&mut desk);
        }
        let session = desk.session.as_ref().unwrap();
        let dir = session.folder().unwrap().to_owned();
        let saved = session.master_status();
        let bytes = std::fs::metadata(dir.join("Audio-001.wav")).unwrap().len();
        desk.reset();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(desk.health.rehearsal.is_none());
        assert!(
            matches!(saved, Some(MasterStatus::Saved(n)) if n >= written + 24000 && bytes == 60 + 6 * n)
        );
    }

    #[test]
    fn losing_the_checked_folder_keeps_the_desk_in_preview() {
        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        let mut desk = Camera::new(true);
        wait(&ctx, &mut desk, Camera::demo_ready);
        let folder =
            std::env::temp_dir().join(format!("studio-check-missing-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        desk.gig = Some(Gig::for_folder(
            folder.clone(),
            None,
            desk.status.audio_format(),
        ));
        wait(&ctx, &mut desk, |d| d.gig.as_ref().unwrap().can_start());
        fs::remove_dir(&folder).unwrap();
        click(&ctx, &mut desk, "Rehearse privately");
        assert!(!desk.gig.as_ref().unwrap().can_start());
        assert!(desk.message.is_none() && !desk.has_take() && !folder.exists());
        assert!(desk.session.as_ref().unwrap().stream_status().is_none());
    }

    #[test]
    fn preview_and_server_review_never_arm_a_take_or_display_the_key() {
        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        let mut desk = Camera::new(true);
        wait(&ctx, &mut desk, Camera::demo_ready);
        click(&ctx, &mut desk, "Gig check…");
        assert!(desk.gig.is_some());
        let labels = paint(&ctx, &mut desk, vec![]);
        assert!(
            labels
                .iter()
                .any(|(label, _)| label == "Use Stream setup to check your connection."),
            "{labels:?}"
        );
        click(&ctx, &mut desk, "Rehearse privately");
        assert!(!desk.has_take());
        let folder = std::env::temp_dir().join(format!("studio-check-ui-{}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        desk.backup.folder = Some(BackupFolder::select(folder.clone()).unwrap());
        desk.gig = Some(Gig::for_folder(
            folder.clone(),
            desk.backup.folder.as_ref(),
            desk.status.audio_format(),
        ));
        wait(&ctx, &mut desk, |d| {
            d.gig.as_ref().unwrap().report.is_some()
        });
        assert!(!desk.gig.as_ref().unwrap().can_start());
        click(&ctx, &mut desk, "Remove");
        wait(&ctx, &mut desk, |d| d.gig.as_ref().unwrap().can_start());
        click(&ctx, &mut desk, "Stream setup…");
        assert!(desk.gig.is_none());
        let form = desk.server.as_mut().unwrap();
        assert_eq!(form.preferred.as_ref(), Some(&folder));
        form.key = "private-demo-key".into();
        form.address = "rtmps://example.invalid/live".into();
        form.viewer = "https://viewer.example.invalid/event/index.m3u8".into();
        click(
            &ctx,
            &mut desk,
            "Switch to audio only if the link struggles",
        );
        assert!(desk.server.as_ref().unwrap().audio_fallback);
        click(&ctx, &mut desk, "Review gig check");
        wait(&ctx, &mut desk, |d| d.gig.as_ref().unwrap().can_start());
        for _ in 0..4 {
            paint(&ctx, &mut desk, vec![]);
        }
        let labels = paint(&ctx, &mut desk, vec![]);
        for label in [
            "Send and record",
            "BEFORE SENDING",
            "Server and key untested",
            "Auto reconnect · audio-only fallback",
            "Listen · https://viewer.example.invalid/event/index.m3u8",
            "rtmps://example.invalid/live",
            "Both test tones active",
        ] {
            assert!(
                labels.iter().any(|(s, _)| s == label),
                "{label} missing in {labels:?}"
            );
        }
        click(&ctx, &mut desk, "Back");
        assert!(desk.gig.is_none() && desk.server.is_some());
        click(&ctx, &mut desk, "Review gig check");
        wait(&ctx, &mut desk, |d| d.gig.as_ref().unwrap().can_start());
        click(&ctx, &mut desk, "Cancel");
        assert!(desk.gig.is_none() && desk.server.is_none() && !desk.has_take());
        assert!(desk.viewer.is_none() && desk.listener.is_none());
        assert!(desk.session.as_ref().unwrap().stream_status().is_none());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        fs::remove_dir(folder).unwrap();
    }

    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "requires a hardware H.264 encoder on macOS"
    )]
    fn rehearsal_button_records_privately_and_saves_before_reusing_evidence() {
        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        let mut desk = Camera::new(true);
        wait(&ctx, &mut desk, Camera::demo_ready);
        let path = std::env::temp_dir();
        let check = Gig::for_folder(path, None, desk.status.audio_format());
        desk.gig = Some(check);
        wait(&ctx, &mut desk, |d| d.gig.as_ref().unwrap().can_start());
        click(&ctx, &mut desk, "Rehearse privately");
        assert!(desk.gig.is_none() && desk.server.is_none() && desk.destination.is_none());
        assert!(desk.has_take() && !desk.rehearsed());
        let dir = desk.session.as_ref().unwrap().folder().unwrap().to_owned();
        wait(&ctx, &mut desk, |d| d.status.milliseconds >= 5100);
        desk.session.as_mut().unwrap().stop();
        wait(&ctx, &mut desk, |d| d.status.finished());
        #[cfg(target_os = "macos")]
        wait(&ctx, &mut desk, |d| d.playback.is_none());
        let result = desk.session.as_ref().unwrap().stream_status();
        assert!(
            matches!(result, Some(StreamStatus::Saved(n)) if n > 0),
            "{result:?} / {:?}",
            desk.status
        );
        assert!(dir.join("Stream.mp4").metadata().unwrap().len() > 0);
        assert!(dir.join("Audio-001.wav").metadata().unwrap().len() > 48000 * 6 * 5);
        desk.reset();
        fs::remove_dir_all(dir).unwrap();
        desk.start();
        wait(&ctx, &mut desk, Camera::demo_ready);
        assert!(desk.rehearsed());
    }
}
