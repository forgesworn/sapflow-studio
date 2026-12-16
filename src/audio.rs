use super::*;
use std::path::PathBuf;
use studio_audio::{Session, Source, Status};

#[derive(Default)]
pub(super) struct Audio {
    inputs: Vec<Source>,
    selected: usize,
    pub session: Option<Session>,
    recovery: Option<std::thread::JoinHandle<std::io::Result<u64>>>,
    last_dir: Option<PathBuf>,
    backup: backup::Backup,
    last_backup: Option<PathBuf>,
    banner: alerts::Banner,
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

    pub(super) fn show_alert(&mut self, ui: &mut Ui) -> bool {
        let Some(s) = self.session.as_ref().filter(|s| s.armed()) else {
            return false;
        };
        let status = s.status();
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
            backup::show(ui, b, s.stopping());
            ui.separator();
        }
        if s.stopping() {
            ui.label("Saving audio. Keep the drives connected.");
            return true;
        }
        if !status.done
            && !status.primary_failed
            && (!stalled || status.drive.overflow)
            && alerts::drive(ui, status.drive)
        {
            return true;
        }
        !status.done
            && self
                .banner
                .show(ui, status.alerts, status.milliseconds(), stalled, false)
    }

    fn load(&mut self) {
        self.inputs = studio_audio::devices();
        self.inputs.push(Source::Tone);
        self.selected = 0;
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
                meter(ui, &status, 104.);
                let (info, c) = signal(&status);
                ui.colored_label(c, info);
                let kind = if status.frames == 0 {
                    "STARTING"
                } else if s.source == Source::Tone {
                    "TEST"
                } else {
                    "WAV REC"
                };
                ui.colored_label(
                    GOLD,
                    RichText::new(format!("{kind}  {}", clock(status.milliseconds()))).monospace(),
                )
                .on_hover_text(format!(
                    "{} · Part {}",
                    s.source.label(),
                    status.part.max(1)
                ));
            } else if ui
                .button("Record audio…")
                .on_hover_text("Check levels, record a local WAV or recover a take")
                .clicked()
            {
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
                    Ok(Ok(ms)) => self.message(&format!("Recovered {} of audio into a new file. Check the end of the take.",clock(ms))),
                    _ => self.message("Could not recover this WAV. Choose a Studio audio part and an unused file name on a drive with enough space."),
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
        self.audio.session = None;
        self.audio.banner = alerts::Banner::default();
        if armed {
            self.audio.last_backup = status.backup.as_ref().map(|b| b.directory.clone());
            self.audio.backup = Default::default();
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
            self.message(&format!(
                "{} of audio saved. {log}{review}\n\n{}{second}",
                clock(status.milliseconds()),
                dir.display()
            ));
        }
    }

    pub(super) fn audio_dialog(&mut self, ctx: &Context) {
        let mut dismiss = false;
        let mut arm = None;
        let response = Modal::new(Id::new("audio")).show(ctx, |ui| {
            ui.set_width(436.);
            ui.heading("Record audio");
            ui.label("Keep a local WAV and timed cues, even if OBS disconnects. Scene switches leave this input alone.");
            ui.add_space(7.);
            ui.strong("Audio input");
            let a = &mut self.audio;
            ui.add_enabled_ui(a.session.is_none(),|ui| {
                ComboBox::from_id_salt("inputs").width(432.).truncate()
                    .selected_text(a.inputs[a.selected].label()).show_ui(ui,|ui| {
                        for (i,source) in a.inputs.iter().enumerate() {
                            ui.selectable_value(&mut a.selected,i,source.label());
                        }
                    });
            });
            let source = a.inputs[a.selected].clone();
            let help = if source == Source::Tone && a.inputs.len() == 1 && self.capture.is_none() {
                "No input devices found. Use the test tone or connect a microphone or mixer and refresh the list."
            } else if source == Source::Tone {
                "Generated stereo tone only. No microphone or speaker access."
            } else {
                "Check levels opens the input. Studio uses channel 1 for mono or the first pair for stereo. Nothing is saved during the check."
            };
            ui.label(RichText::new(help).color(DIM));
            ui.add_space(4.);
            let status = a.session.as_ref().map(Session::status).unwrap_or_default();
            ui.horizontal(|ui| {
                meter(ui,&status,274.);
                if a.session.is_some() {
                    let (info,c) = signal(&status);
                    let peak = status.peaks[0].max(status.peaks[1]);
                    let label = if info == "Signal" { format!("{info}  {:.0} dBFS",20.*peak.log10()) } else {info.to_owned()};
                    ui.colored_label(c,label);
                } else { ui.colored_label(DIM,"Input off"); }
            });
            if let Some(f) = status.format {
                let channels = if f.channels == 1 { "Mono" } else { "Stereo" };
                let size = f64::from(f.rate)*f64::from(f.channels)*3.*3600./1e9;
                ui.label(format!("24-bit WAV · {} Hz · {channels} · {size:.2} GB per hour", f.rate));
            } else {
                ui.label(RichText::new("24-bit WAV · New file every 30 minutes").color(DIM));
            }
            a.backup.choose(ui);
            ui.horizontal(|ui| {
                if let Some(check) = a.session.as_mut() {
                    if primary(ui,"Record WAV…",status.format.is_some() && !check.stopping() && !status.done).clicked() {
                        arm = rfd::FileDialog::new().set_title("Choose a folder to start recording").pick_folder();
                    }
                    if ui.add_enabled(!check.stopping(),Button::new("Change input")).clicked() {
                        let _ = check.stop();
                    }
                } else {
                    if primary(ui,"Check levels",true).clicked() { a.session = Some(Session::check(source)); }
                    if ui.button("Refresh inputs").clicked() { a.load(); }
                }
                if ui.button("Cancel").clicked() { dismiss = true; }
            });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.add_enabled(a.session.is_none(), Button::new("Recover WAV…").small()).on_hover_text("Copy complete frames from an interrupted Studio WAV into a new file.").clicked() {
                    a.recover();
                    dismiss = a.recovering();
                }
                if let Some(dir) = &a.last_backup && ui.small_button("Copy backup path").clicked(){
                    ui.ctx().copy_text(dir.display().to_string());
                }
                if let Some(dir) = &a.last_dir && ui.small_button("Copy last folder path").clicked() {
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
                    self.notice = "Starting local audio. Press M to add cues to this take.".into()
                }
                Err(e) => {
                    self.audio.backup.error = Some(e);
                    self.dialog = Some(Dialog::Audio);
                }
            }
        } else if dismiss || response.should_close() {
            self.audio.backup = Default::default();
            if let Some(s) = &mut self.audio.session {
                let _ = s.stop();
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

    fn frame(ctx: &Context, app: &mut Studio, events: Vec<Event>) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(930., 580.))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest())
        });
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
}
