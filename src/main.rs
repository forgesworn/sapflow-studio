#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(test)]
mod accesskit_tests;
mod alerts;
mod art;
mod audio;
mod backup;
mod camera;
mod headphones;
mod monitor;
mod repair;
mod shutdown;
mod start;
use art::*;
use eframe::egui::*;
use monitor::Monitor;
use sapflow_studio::obs::Switch;
use std::time::{Duration, Instant};
use studio_core::{Kind, Log, Show, clock};

/// Keep the accessible name after a hint disappears during editing.
/// Use a static name even when the field contains a private destination.
trait NamedControl {
    fn spoken(self, label: &'static str) -> Self;
}

impl NamedControl for Response {
    fn spoken(self, label: &'static str) -> Self {
        self.ctx
            .accesskit_node_builder(self.id, |node| node.set_label(label));
        self
    }
}

enum Dialog {
    Start,
    Repair,
    Audio,
    StopAudio,
    New,
    Add,
    Connect,
    Confirm(Switch),
    Replace(Show),
    Exit,
    Clear,
    Message(String),
}

struct Studio {
    repair: repair::Repair,
    local: Show,
    audio: audio::Audio,
    camera: Option<camera::Camera>,
    monitor: Option<Monitor>,
    log: Log,
    started: Option<Instant>,
    dirty: bool,
    log_dirty: bool,
    dialog: Option<Dialog>,
    field: String,
    port: String,
    cue: String,
    fade: Option<(usize, Instant)>,
    notice: String,
    closing: bool,
    shutdown_started: Option<Instant>,
    capture: Option<String>,
    opened: Instant,
}

impl Studio {
    fn new(ctx: &Context) -> Self {
        // The desk has a fixed dark palette, including its painted panels.
        ctx.set_theme(Theme::Dark);
        let mut style = (*ctx.style()).clone();
        style.visuals = Visuals::dark();
        style.visuals.override_text_color = Some(TEXT);
        style.visuals.panel_fill = INK;
        style.visuals.window_fill = PANEL;
        style.visuals.extreme_bg_color = INK;
        style.visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(39, 46, 62);
        style.visuals.widgets.hovered.weak_bg_fill = EDGE;
        style.visuals.widgets.active.weak_bg_fill = EDGE;
        style.visuals.selection.bg_fill = Color32::from_rgb(57, 80, 114);
        style.spacing.item_spacing = vec2(8., 6.);
        style.spacing.interact_size.y = 28.;
        style.spacing.button_padding = vec2(11., 6.);
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(14.));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(14.));
        ctx.set_style(style);
        let mut studio = Self {
            repair: Default::default(),
            local: Show::demo(),
            audio: audio::Audio::default(),
            camera: None,
            monitor: None,
            log: Log::default(),
            started: None,
            dirty: false,
            log_dirty: false,
            dialog: None,
            field: String::new(),
            port: "4455".into(),
            cue: String::new(),
            fade: None,
            notice: "Select a scene to preview. Space cuts locally. M marks a cue.".into(),
            closing: false,
            shutdown_started: None,
            opened: Instant::now(),
            capture: std::env::var("STUDIO_DEMO_SCREENSHOT").ok(),
        };
        if studio.capture.is_some() && std::env::var_os("STUDIO_DEMO_LEVELS").is_some() {
            studio.demo_levels();
        }
        if studio.capture.is_some() && std::env::var_os("STUDIO_DEMO_CAMERA").is_some() {
            studio.camera = Some(camera::Camera::new(true));
        }
        if studio.capture.is_some() {
            for (screen, dialog) in [
                ("START", Dialog::Start),
                ("REPAIR", Dialog::Repair),
                ("CONNECT", Dialog::Connect),
                ("NEW", Dialog::New),
                ("ADD", Dialog::Add),
                ("CLEAR", Dialog::Clear),
                ("EXIT", Dialog::Exit),
            ] {
                if std::env::var_os(format!("STUDIO_DEMO_{screen}")).is_some() {
                    studio.dialog = Some(dialog);
                }
            }
        }
        studio
    }

    fn show(&self) -> &Show {
        self.monitor
            .as_ref()
            .and_then(|m| m.model.as_ref())
            .map_or(&self.local, |v| &v.show)
    }

    fn replace(&mut self, show: Show) {
        self.local = show;
        self.dirty = false;
        self.fade = None;
        let flagged = self
            .local
            .scenes
            .iter()
            .flat_map(|s| &s.layers)
            .filter(|l| matches!(l.kind, Kind::Missing | Kind::Other))
            .count();
        self.notice = format!(
            "Rehearsal cards only. {flagged} missing or unsupported source entries. Media and settings stay in OBS."
        );
    }

    fn open(&mut self) {
        if let Some(file) = rfd::FileDialog::new()
            .add_filter("Show or OBS collection", &["json"])
            .pick_file()
        {
            match Show::open(&file) {
                Ok(show) if self.dirty => self.dialog = Some(Dialog::Replace(show)),
                Ok(show) => self.replace(show),
                Err(e) => self.message(e),
            }
        }
    }

    fn save(&mut self, marks: bool) {
        let (filename, bytes) = if marks {
            ("show-cues.json", self.log.export())
        } else {
            match self.local.save() {
                Ok(data) => ("rehearsal.sapflow.json", data),
                Err(e) => return self.message(e),
            }
        };
        let Some(file) = rfd::FileDialog::new()
            .set_file_name(filename)
            .add_filter("JSON", &["json"])
            .save_file()
        else {
            return;
        };
        // Never overwrite the collection used for import, even through an alias.
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let Ok(mut out) = options.open(&file) else {
            return self.message(
                "Choose an unused file name in a writable folder. Existing files are protected.",
            );
        };
        if out.write_all(&bytes).and_then(|_| out.sync_all()).is_err() {
            drop(out);
            let _ = std::fs::remove_file(file);
            return self.message("Could not finish writing. Check your disk space and try again.");
        }
        if marks {
            self.log_dirty = false;
            self.notice = "Cue log exported. Recording times are sampled from OBS.".into();
        } else {
            self.dirty = false;
            self.notice = "Show saved. Use Open to rehearse it again.".into();
        }
    }

    fn message(&mut self, e: &str) {
        self.dialog = Some(Dialog::Message(e.into()));
    }

    fn scene_is_current(&self) -> bool {
        self.monitor
            .as_ref()
            .is_none_or(|m| m.fresh() && !m.switching)
    }

    fn mark(&mut self) {
        let current = self.scene_is_current();
        let scene = if current {
            self.show().scenes[self.show().programme].name.clone()
        } else if self.audio.armed() {
            "OBS unconfirmed".to_owned()
        } else {
            return;
        };
        let title = if self.cue.trim().is_empty() {
            &scene
        } else {
            &self.cue
        };
        let time = self
            .started
            .get_or_insert_with(Instant::now)
            .elapsed()
            .as_millis() as u64;
        let recording = self
            .monitor
            .as_ref()
            .filter(|_| current)
            .and_then(|m| m.model.as_ref())
            .and_then(|s| s.recording_ms);
        if let Err(e) = self.log.mark(time, title, &scene, recording) {
            return self.message(e);
        }
        let saved = self
            .audio
            .session
            .as_ref()
            .filter(|s| s.armed() && !s.stopping())
            .map(|s| s.cue(title.trim(), &scene, recording));
        self.cue.clear();
        self.log_dirty = true;
        if let Some(result) = saved {
            match result {
                Ok(()) => {
                    self.notice = format!(
                        "Cue {} marked and queued for the audio take.",
                        self.log.marks.len()
                    )
                }
                Err(e) => self.message(e),
            }
            return;
        }
        self.notice = format!(
            "Cue {} marked at {}. Export to keep the log.",
            self.log.marks.len(),
            clock(time)
        );
    }

    fn select(&mut self, i: usize) {
        if let Some(m) = &mut self.monitor {
            if let Some(s) = m.model.as_ref().and_then(|d| d.show.scenes.get(i)) {
                m.preview(s.name.clone());
            }
        } else {
            self.local.select(i);
        }
    }

    fn cut(&mut self, fade: bool) {
        if self.monitor.is_some() || self.local.programme == self.local.preview {
            return;
        }
        self.fade = fade.then(|| (self.local.programme, Instant::now()));
        self.local.take();
        self.notice = format!(
            "Rehearsing {}. The picture stays local.",
            self.local.scenes[self.local.programme].name
        );
    }

    fn shortcuts(&mut self, ctx: &Context) {
        if self.dialog.is_some() || ctx.wants_keyboard_input() {
            return;
        }
        let key = |key| {
            ctx.input(|i| i.events.iter().any(|e| matches!(e,
            Event::Key{ key:k, pressed:true, repeat:false,modifiers,.. } if *k==key && modifiers.is_none())))
        };
        if key(Key::M) {
            self.mark();
        }
        if key(Key::H) {
            let _ = self.audio.headphones.toggle_mute();
        }
        if key(Key::Space) {
            self.cut(false);
        }
        let keys = [
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num8,
            Key::Num9,
        ];
        if let Some(i) = keys.iter().position(|k| key(*k)) {
            self.select(i);
        }
    }

    fn header(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            logo(ui);
            ui.label(RichText::new("Sapflow Studio").size(20.).strong());
            ui.add_space(8.);
            let attached = self.monitor.is_some();
            if attached {
                tag(ui, "OBS LINK", TEAL);
            } else {
                if primary(
                    ui,
                    "Start a session",
                    self.audio.session.is_none()
                        && !self.audio.recovering()
                        && self.capture.is_none(),
                )
                .clicked()
                {
                    self.dialog = Some(Dialog::Start);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if attached {
                    let pending = self.monitor.as_ref().is_some_and(|m| m.model.is_none());
                    if ui
                        .button(if pending { "Cancel" } else { "Disconnect" })
                        .clicked()
                    {
                        self.monitor = None;
                        self.notice =
                            "Disconnected. OBS and any local audio continue independently.".into();
                    }
                } else {
                    if ui.button("Connect OBS").clicked() {
                        self.field.clear();
                        self.dialog = Some(Dialog::Connect);
                    }
                    if ui.button("Save copy").clicked() {
                        self.save(false);
                    }
                    if ui.button("Open / Import OBS").clicked() {
                        self.open();
                    }
                    if ui.button("+  New show").clicked() {
                        self.field.clear();
                        self.dialog = Some(Dialog::New);
                    }
                }
                ui.add_space(6.);
                ui.add_sized(
                    [ui.available_width().min(320.), 26.],
                    Label::new(RichText::new(&self.show().title).color(DIM)).truncate(),
                );
            });
        });
    }

    fn screens(&mut self, ui: &mut Ui, height: f32) {
        let show = self.show();
        ui.columns(2, |cols| {
            for (i, ui) in cols.iter_mut().enumerate() {
                let (index, caption, tint) = if i == 0 {
                    (show.preview, "PREVIEW", BLUE)
                } else {
                    (show.programme, "PROGRAMME", TEAL)
                };
                let scene = &show.scenes[index].name;
                let (r, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
                let p = ui.painter();
                p.rect_filled(r, 7, PANEL);
                p.circle_filled(r.left_top() + vec2(16., 18.), 3.6, tint);
                p.text(
                    r.left_top() + vec2(26., 18.),
                    Align2::LEFT_CENTER,
                    caption,
                    FontId::monospace(12.),
                    tint,
                );
                let right = if let Some(m) = &self.monitor {
                    if !m.fresh() {
                        "STALE"
                    } else if i == 0 && m.pending.is_some() {
                        "LOADING"
                    } else {
                        "OBS STILL"
                    }
                } else {
                    "LOCAL"
                };
                p.text(
                    r.right_top() + vec2(-14., 18.),
                    Align2::RIGHT_CENTER,
                    right,
                    FontId::monospace(11.),
                    DIM,
                );
                p.with_clip_rect(Rect::from_min_max(
                    r.min + vec2(123., 0.),
                    r.right_bottom() - vec2(86., 0.),
                ))
                .text(
                    r.left_top() + vec2(123., 18.),
                    Align2::LEFT_CENTER,
                    scene,
                    FontId::proportional(15.),
                    TEXT,
                );
                let body = Rect::from_min_max(r.min + vec2(1., 36.), r.max - vec2(1., 1.));
                p.rect_filled(body, 0, Color32::BLACK);
                if let Some(m) = &self.monitor {
                    picture(ui, m.images[i].as_ref(), "No picture available", DIM, body);
                } else {
                    let w = body.width().min(body.height() * 16. / 9.);
                    let canvas = Rect::from_center_size(body.center(), vec2(w, w * 9. / 16.));
                    let mut alpha = 1.;
                    if i == 1
                        && let Some((old, t)) = self.fade
                    {
                        alpha = (t.elapsed().as_secs_f32() / 0.35).min(1.);
                        if alpha < 1. {
                            card(p, canvas, old, &show.scenes[old].name, &show.title, 1.);
                            ui.ctx().request_repaint();
                        }
                    }
                    card(p, canvas, index, scene, &show.title, alpha);
                }
                p.rect_stroke(
                    r,
                    7,
                    Stroke::new(1., tint.gamma_multiply(0.65)),
                    StrokeKind::Inside,
                );
            }
        });
    }

    fn transport(&mut self, ui: &mut Ui, stacked: bool) {
        let width = ui.available_width();
        ui.allocate_ui(vec2(width, if stacked { 36. } else { 52. }), |ui| {
            ui.horizontal_centered(|ui| {
                if let Some(m) = &self.monitor {
                    if let Some(s) = m.model.as_ref() {
                        let fresh = m.fresh() && !m.switching;
                        tag(
                            ui,
                            if m.switching {
                                "SWITCHING"
                            } else if !fresh {
                                "OBS STALE"
                            } else if s.reconnecting {
                                "RECONNECTING"
                            } else if s.streaming {
                                "STREAMING"
                            } else {
                                "STREAM IDLE"
                            },
                            if fresh && s.streaming && !s.reconnecting {
                                TEAL
                            } else {
                                GOLD
                            },
                        );
                        let record = match (fresh, s.recording_ms, s.paused) {
                            (false, _, _) => "Recording unknown".into(),
                            (_, Some(ms), true) => format!("Paused   {}", clock(ms)),
                            (_, Some(ms), _) => format!("REC   {}", clock(ms)),
                            _ => "Recording off".into(),
                        };
                        ui.monospace(format!("OBS {record}"));
                        if primary(
                            ui,
                            "Switch in OBS…",
                            fresh
                                && s.switch.is_some()
                                && m.pending.is_none()
                                && m.images[0].is_some(),
                        )
                        .clicked()
                        {
                            self.dialog = s.switch.clone().map(Dialog::Confirm);
                        }
                    }
                } else {
                    if ui
                        .add_enabled(
                            self.audio.session.is_none()
                                && !self.audio.recovering()
                                && self.capture.is_none(),
                            Button::new(camera::VIDEO_LABEL),
                        )
                        .on_hover_text(camera::VIDEO_HINT)
                        .clicked()
                    {
                        self.camera = Some(camera::Camera::new(false));
                    }
                    let enabled = self.local.preview != self.local.programme;
                    ui.add_space((ui.available_width() * 0.5 - 208.).clamp(0., 125.));
                    if primary(ui, "Cut    SPACE", enabled).clicked() {
                        self.cut(false);
                    }
                    if ui
                        .add_enabled(enabled, Button::new("Fade    350 ms"))
                        .clicked()
                    {
                        self.cut(true);
                    }
                }
                if !stacked {
                    self.audio_controls(ui);
                }
            });
        });
        if stacked {
            ui.allocate_ui(vec2(width, 36.), |ui| {
                ui.horizontal_centered(|ui| self.audio_controls(ui));
            });
        }
    }

    fn scenes(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.strong("Scenes");
            ui.label(RichText::new(self.show().scenes.len().to_string()).color(DIM));
            if self.monitor.is_none() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("+  Add").clicked() {
                        self.field.clear();
                        self.dialog = Some(Dialog::Add);
                    }
                });
            }
        });
        ui.separator();
        ScrollArea::vertical().id_salt("scenes").show(ui, |ui| {
            let mut pick = None;
            let s = self.show();
            for (i, scene) in s.scenes.iter().enumerate() {
                let selected = i == s.preview;
                let colour = if i == s.programme {
                    TEAL
                } else if selected {
                    BLUE
                } else {
                    DIM
                };
                let width = ui.available_width();
                let (r, res) = ui.allocate_exact_size(vec2(width, 30.), Sense::click());
                let p = ui.painter();
                if selected || res.hovered() {
                    p.rect_filled(
                        r,
                        5,
                        if selected {
                            Color32::from_rgb(47, 59, 88)
                        } else {
                            EDGE
                        },
                    );
                }
                p.text(
                    r.left_center() + vec2(8., 0.),
                    Align2::LEFT_CENTER,
                    format!("{:02}", i + 1),
                    FontId::monospace(12.),
                    colour,
                );
                p.with_clip_rect(r.intersect(ui.clip_rect()).shrink2(vec2(34., 0.)))
                    .text(
                        r.left_center() + vec2(35., 0.),
                        Align2::LEFT_CENTER,
                        &scene.name,
                        FontId::proportional(14.),
                        TEXT,
                    );
                if i == s.programme || selected {
                    p.circle_filled(r.right_center() - vec2(15., 0.), 4., colour);
                }
                if res.on_hover_text(&scene.name).clicked() {
                    pick = Some(i);
                }
            }
            if let Some(i) = pick {
                self.select(i);
            }
        });
    }

    fn sources(&self, ui: &mut Ui) {
        let s = self.show();
        let layers = &s.scenes[s.preview].layers;
        ui.horizontal(|ui| {
            ui.strong("Sources");
            ui.label(RichText::new("Preview").color(DIM));
        });
        ui.separator();
        ScrollArea::vertical().id_salt("sources").show(ui, |ui| {
            if layers.is_empty() {
                if self.monitor.is_some() { ui.label("No sources in this scene."); }
                else {
                    ui.strong("Local title card");
                    ui.label(RichText::new("Open a collection to check its source list, or connect to OBS to see the picture.").color(DIM));
                }
            }
            for layer in layers {
                let c=match layer.kind { Kind::Other | Kind::Missing => GOLD, _ => DIM };
                ui.horizontal(|ui| {
                    ui.add_sized([ui.available_width()*0.57,25.],Label::new(RichText::new(&layer.name).color(if layer.visible {TEXT} else {DIM})).truncate())
                        .on_hover_text(&layer.name);
                    let status = if layer.visible { layer.kind.label().to_string() } else { format!("{} · hidden",layer.kind.label()) };
                    ui.add(Label::new(RichText::new(&status).small().color(c)).truncate()).on_hover_text(status);
                });
            }
        });
    }

    fn cues(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.strong("Cue log");
            ui.monospace(clock(
                self.started.map_or(0, |s| s.elapsed().as_millis() as u64),
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(!self.log.marks.is_empty(), Button::new("Export").small())
                    .clicked()
                {
                    self.save(true);
                }
                if ui
                    .add_enabled(!self.log.marks.is_empty(), Button::new("Clear").small())
                    .clicked()
                {
                    self.dialog = Some(Dialog::Clear);
                }
            });
        });
        ui.separator();
        ui.horizontal(|ui| {
            let enter = ui
                .add(
                    TextEdit::singleline(&mut self.cue)
                        .char_limit(128)
                        .desired_width((ui.available_width() - 102.).max(70.))
                        .hint_text("Act or cue name"),
                )
                .spoken("Act or cue name")
                .lost_focus()
                && ui.input(|i| i.key_pressed(Key::Enter));
            let ready = self.scene_is_current() || self.audio.armed();
            if primary(ui, "Mark    M", ready).clicked() || enter {
                self.mark();
            }
        });
        if self.log.marks.is_empty() {
            ui.label(RichText::new("Mark the first cue to start the clock. Leave the name blank to use the programme scene.").color(DIM));
        } else {
            if ui
                .small_button("Copy timecodes")
                .on_hover_text(
                    "Elapsed from the first cue. Export JSON for sampled OBS recording times.",
                )
                .clicked()
            {
                ui.ctx().copy_text(self.log.notes());
                self.notice = "Copied elapsed timecodes and cue names.".into();
            }
            ScrollArea::vertical().id_salt("log").show(ui, |ui| {
                for cue in self.log.marks.iter().rev() {
                    ui.horizontal(|ui| {
                        ui.colored_label(TEAL, RichText::new(clock(cue.elapsed_ms)).monospace());
                        let extra = cue.recording_ms.map_or_else(
                            || "No recording time".to_owned(),
                            |t| format!("OBS sample {}", clock(t)),
                        );
                        ui.add(Label::new(&cue.title).truncate())
                            .on_hover_text(format!("{} · {} · {extra}", cue.title, cue.scene));
                    });
                }
            });
        }
    }

    fn modal(&mut self, ctx: &Context) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        if matches!(dialog, Dialog::Start) {
            return self.choose_session(ctx);
        }
        if matches!(dialog, Dialog::Repair) {
            if !self.repair.show(ctx) {
                self.dialog = Some(Dialog::Repair);
            }
            return;
        }
        if matches!(dialog, Dialog::Audio) {
            return self.audio_dialog(ctx);
        }
        let mut go = false;
        let mut cancel = false;
        let res=Modal::new(Id::new("modal")).show(ctx,|ui| {
            ui.set_width(390.);
            let (heading,explain,action) = match &dialog {
                Dialog::Start | Dialog::Audio | Dialog::Repair => unreachable!(),
                Dialog::StopAudio => ("Finish the audio take?", "Studio will save the WAV and its cues, then close the audio input. OBS will continue independently.","Stop and save"),
                Dialog::Connect => ("Connect to OBS","On this laptop open OBS → Tools → WebSocket Server Settings. Enable the server and enter its password. Studio reads scene names, sources, stills and output status. Each programme switch needs confirmation.","Connect"),
                Dialog::New => ("New rehearsal","Name your show. Start with a local opening card and add more scenes from the desk.","Create show"),
                Dialog::Add => ("Add a scene","Choose a name for the new rehearsal card.","Add scene"),
                Dialog::Confirm(_) => ("Switch the OBS programme?","This changes the picture and potentially the sound in OBS, including any active streams, recordings or virtual camera. Check your audience before switching.","Switch now"),
                Dialog::Clear => ("Clear the cue log?","This clears the desk and resets the clock. Export first to keep a copy. Cues saved with a WAV stay in the take folder.","Clear log"),
                Dialog::Replace(_) => ("Replace your rehearsal?","Unsaved scenes will be lost. Cancel and choose Save copy to keep them. The cue log will stay open.","Replace"),
                Dialog::Exit => (
                    "Leave Studio?",
                    if self
                        .camera
                        .as_ref()
                        .is_some_and(camera::Camera::has_preview_work)
                    {
                        if self.dirty || self.log_dirty {
                            "Preview mix changes, private pre-roll, local programme cards and unsaved scenes or cues will be lost. Cancel to keep them."
                        } else {
                            "Any preview mix changes, private pre-roll and local programme cards will be lost. Cancel to keep the preview open."
                        }
                    } else {
                        "Unsaved scene edits or cues will be lost. Cancel to save your show and export the cue log."
                    },
                    "Discard and exit",
                ),
                Dialog::Message(msg) => ("Sapflow Studio",msg.as_str(),"OK"),
            };
            ui.heading(heading);
            ui.add_space(5.);
            ui.label(explain);
            ui.add_space(5.);
            match &dialog {
                Dialog::Connect => {
                    ui.horizontal(|ui| {
                        ui.label("Port");
                        ui.add(TextEdit::singleline(&mut self.port).char_limit(5).desired_width(72.)).spoken("OBS WebSocket port");
                    });
                    ui.add(TextEdit::singleline(&mut self.field).password(true).hint_text("WebSocket password").desired_width(f32::INFINITY)).spoken("OBS WebSocket password");
                }
                Dialog::Add | Dialog::New => {
                    ui.add(TextEdit::singleline(&mut self.field).char_limit(96).hint_text("Name").desired_width(f32::INFINITY)).spoken("Name");
                }
                Dialog::Confirm(target) => { ui.strong(target.label()); }
                _ => {}
            }
            ui.add_space(8.);
            ui.horizontal(|ui| {
                let enabled=match &dialog {
                    Dialog::New | Dialog::Add => !self.field.trim().is_empty(),
                    Dialog::Connect => self.port.parse::<u16>().is_ok_and(|p|p>0),
                    Dialog::Confirm(t) => self.monitor.as_ref().is_some_and(|m|m.fresh() && m.model.as_ref().and_then(|s|s.switch.as_ref())==Some(t)),
                    _ => true,
                };
                go = primary(ui,action,enabled).clicked();
                if !matches!(dialog,Dialog::Message(_)) { cancel=ui.button("Cancel").clicked(); }
            });
        });
        if go {
            match dialog {
                Dialog::Start | Dialog::Audio | Dialog::Repair => unreachable!(),
                Dialog::StopAudio => {
                    if let Some(s) = &mut self.audio.session
                        && let Err(e) = s.stop()
                    {
                        self.message(e);
                    }
                }
                Dialog::New => {
                    let mut show = Show::blank(self.field.trim());
                    show.add("Opening").unwrap();
                    if self.dirty {
                        self.dialog = Some(Dialog::Replace(show));
                    } else {
                        self.replace(show);
                    }
                }
                Dialog::Add => match self.local.add(&self.field) {
                    Err(e) => self.message(e),
                    Ok(()) => self.dirty = true,
                },
                Dialog::Replace(show) => self.replace(show),
                Dialog::Clear => {
                    self.started = None;
                    self.log_dirty = false;
                    self.log.marks.clear();
                    self.cue.clear();
                    self.notice = "Log cleared.".into();
                }
                Dialog::Exit => {
                    // Revalidate at acceptance. An older exit prompt must
                    // never tear down an active take or a recovery job.
                    if self.camera.as_ref().is_some_and(camera::Camera::busy)
                        || self.audio.armed()
                        || self.audio.recovering()
                        || self.repair.busy()
                    {
                        ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                        ctx.request_repaint();
                        return;
                    }
                    self.closing = true;
                    self.camera = None;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                Dialog::Connect => {
                    self.monitor = Some(Monitor::start(
                        ctx.clone(),
                        self.port.parse().unwrap(),
                        std::mem::take(&mut self.field),
                    ));
                    self.notice="OBS stills refresh about once a second. Streaming status comes from OBS only.".into();
                }
                Dialog::Confirm(target) => {
                    if let Some(m) = &mut self.monitor {
                        match m.take(target) {
                            Ok(()) => {
                                self.notice =
                                    "Switch requested. Check the programme picture in OBS.".into()
                            }
                            Err(e) => self.message(e),
                        }
                    }
                }
                Dialog::Message(_) => (),
            }
        } else if !cancel && !res.should_close() {
            self.dialog = Some(dialog);
            return;
        }
        self.field.clear();
    }
}

fn tag(ui: &mut Ui, text: &str, colour: Color32) {
    let font = FontId::monospace(11.5);
    let width = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), colour)
        .size()
        .x;
    let (r, _) = ui.allocate_exact_size(vec2(width + 16., 23.), Sense::hover());
    ui.painter().rect_filled(r, 5, colour.gamma_multiply(0.13));
    ui.painter()
        .text(r.center(), Align2::CENTER_CENTER, text, font, colour);
}
fn primary(ui: &mut Ui, caption: &str, enabled: bool) -> Response {
    ui.add_enabled(
        enabled,
        Button::new(RichText::new(caption).color(INK).strong())
            .fill(TEAL)
            .corner_radius(5),
    )
}

impl eframe::App for Studio {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        if shutdown::requested() && !self.closing {
            let started = *self.shutdown_started.get_or_insert_with(Instant::now);
            let mut busy = false;
            if let Some(cam) = &mut self.camera {
                busy |= cam.begin_graceful_shutdown(ctx);
            }
            if self.audio.armed() || self.audio.recovering() {
                busy |= self.audio.begin_graceful_shutdown();
            }
            if busy && started.elapsed() < Duration::from_secs(8) {
                if ctx.input(|i| i.viewport().close_requested()) {
                    ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                }
                self.notice = "Finishing active take before exit…".into();
                ctx.request_repaint_after(Duration::from_millis(33));
            } else {
                self.camera = None;
                self.audio.session = None;
                self.closing = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }
        if self.camera.is_some() {
            let close = ctx.input(|i| i.viewport().close_requested());
            let camera = self.camera.as_mut().unwrap();
            if close
                && !self.closing
                && (self.dialog.is_some()
                    || !camera.busy()
                        && (self.dirty || self.log_dirty || camera.has_preview_work()))
            {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                if self.dialog.is_none() {
                    self.dialog = Some(Dialog::Exit);
                }
                ctx.request_repaint();
            }
            if camera.show(ctx, self.dialog.is_some()) {
                self.camera = None;
                ctx.request_repaint();
                return;
            }
            if self.dialog.is_some() {
                self.modal(ctx);
            }
            if self.capture.is_some()
                && self.camera.as_ref().is_some_and(camera::Camera::demo_ready)
            {
                self.demo_image(ctx);
            }
            return;
        }
        let close = ctx.input(|i| i.viewport().close_requested());
        let audio_preroll =
            matches!(self.dialog, Some(Dialog::Audio)) && self.audio.protected_check();
        if (self.repair.busy() || audio_preroll) && close {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            if audio_preroll {
                self.audio.guard_close();
                ctx.request_repaint();
            }
        } else if close
            && !self.closing
            && (self.dirty || self.log_dirty || self.audio.armed() || self.audio.recovering())
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            if self.audio.armed() {
                self.dialog = Some(Dialog::StopAudio);
            } else if self.audio.recovering() {
                self.message("Wait for WAV recovery to finish before closing Studio.");
            } else {
                self.dialog = Some(Dialog::Exit);
            }
        }
        if let Some(m) = &mut self.monitor
            && let Err(e) = m.refresh(ctx)
        {
            self.monitor = None;
            self.notice = "Disconnected. Back in local rehearsal.".into();
            self.message(e);
        }
        if self.started.is_some() || self.monitor.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.refresh_audio(ctx);
        self.shortcuts(ctx);
        let band = |fill| {
            Frame::NONE
                .fill(fill)
                .inner_margin(Margin::symmetric(15, 0))
        };
        TopBottomPanel::top("tools")
            .exact_height(56.)
            .frame(band(PANEL))
            .show(ctx, |ui| self.header(ui));
        TopBottomPanel::bottom("info")
            .exact_height(30.)
            .frame(band(INK))
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    if self.audio.show_alert(ui) {
                        return;
                    }
                    ui.add(
                        Label::new(RichText::new(&self.notice).color(DIM).size(12.5)).truncate(),
                    )
                    .on_hover_text(&self.notice);
                });
            });
        CentralPanel::default()
            .frame(
                Frame::NONE
                    .fill(INK)
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                let stacked = self.audio.armed() && ui.available_width() < 1200.;
                ui.spacing_mut().item_spacing = vec2(12., 0.);
                if self.monitor.as_ref().is_some_and(|m| m.model.is_none()) {
                    self.transport(ui, stacked);
                    ui.centered_and_justified(|ui| ui.heading("Connecting to local OBS…"));
                    return;
                }
                let tall = (ui.available_height() - if stacked { 302. } else { 282. })
                    .clamp(174., (ui.available_width() * 9. / 32. + 32.).max(174.));
                self.screens(ui, tall);
                self.transport(ui, stacked);
                let (r, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
                let width = (r.width() - 24.) / 10.;
                for (i, (x, w)) in [(0., 3.), (3., 3.), (6., 4.)].into_iter().enumerate() {
                    let rect = Rect::from_min_size(
                        r.min + vec2(x * width + i as f32 * 12., 0.),
                        vec2(w * width, r.height()),
                    );
                    ui.painter().rect_filled(rect, 7, PANEL);
                    let body = rect.shrink2(vec2(12., 9.));
                    let mut dock = ui.new_child(UiBuilder::new().id_salt(i).max_rect(body));
                    dock.set_clip_rect(body);
                    dock.spacing_mut().item_spacing = vec2(6., 4.);
                    match i {
                        0 => self.scenes(&mut dock),
                        1 => self.sources(&mut dock),
                        _ => self.cues(&mut dock),
                    }
                }
            });
        self.modal(ctx);
        self.demo_image(ctx);
    }
}

impl Studio {
    // Only the completed automated screenshot owns this disposable
    // preview. Never approve a close on behalf of a recording or a user.
    fn finish_demo_preview(&mut self) {
        if !self.dirty
            && !self.log_dirty
            && self.dialog.is_none()
            && self
                .camera
                .as_ref()
                .is_some_and(|c| c.demo_ready() && !c.busy())
        {
            self.camera = None;
        }
    }

    // Capture only the generated demonstration, never the desktop or OBS.
    fn demo_image(&mut self, ctx: &Context) {
        if self.capture.is_some() && self.opened.elapsed() < Duration::from_millis(750) {
            ctx.request_repaint_after(Duration::from_millis(40));
            return;
        }
        if self.monitor.is_none()
            && let Some(path) = self.capture.take()
        {
            if let Some(image) = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            }) {
                let rgba: Vec<_> = image.pixels.iter().flat_map(|c| c.to_array()).collect();
                let mut out = std::fs::File::create_new(path).expect("new screenshot file");
                use image::ImageEncoder;
                image::codecs::png::PngEncoder::new(&mut out)
                    .write_image(
                        &rgba,
                        image.width() as u32,
                        image.height() as u32,
                        image::ExtendedColorType::Rgba8,
                    )
                    .unwrap();
                self.finish_demo_preview();
                ctx.send_viewport_cmd(ViewportCommand::Close);
            } else {
                self.capture = Some(path);
                ctx.send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
                ctx.request_repaint();
            }
        }
    }
}

fn main() -> eframe::Result {
    shutdown::install();
    let size = if std::env::var_os("STUDIO_DEMO_SCREENSHOT").is_some() {
        match std::env::var("STUDIO_DEMO_VIEWPORT").as_deref() {
            Ok("short") => [930., 580.],
            Ok("wide") => [1920., 1080.],
            _ => [1024., 640.],
        }
    } else {
        [1170., 736.]
    };
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_inner_size(size)
            .with_min_inner_size([930., 580.]),
        ..Default::default()
    };
    eframe::run_native(
        "Sapflow Studio",
        options,
        Box::new(|c| Ok(Box::new(Studio::new(&c.egui_ctx)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(ctx: &Context, app: &mut Studio, key: Key) {
        let input = RawInput {
            events: vec![Event::Key {
                key,
                physical_key: Some(key),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| app.shortcuts(ctx));
        let _ = ctx.run(
            RawInput {
                events: vec![Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: false,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }],
                ..Default::default()
            },
            |_| {},
        );
    }

    #[test]
    fn light_system_theme_keeps_the_dark_desk_legible() {
        let ctx = Context::default();
        let _studio = Studio::new(&ctx);
        let _ = ctx.run(
            RawInput {
                system_theme: Some(Theme::Light),
                ..Default::default()
            },
            |ctx| {
                assert_eq!(ctx.style().visuals.override_text_color, Some(TEXT));
                assert!(ctx.style().visuals.dark_mode);
                assert_eq!(ctx.style().spacing.interact_size.y, 28.);
            },
        );
    }

    #[test]
    fn operators_can_rehearse_and_copy_a_running_order() {
        let ctx = Context::default();
        let mut app = Studio::new(&ctx);
        send(&ctx, &mut app, Key::Num3);
        assert_eq!((app.local.programme, app.local.preview), (0, 2));
        send(&ctx, &mut app, Key::Space);
        send(&ctx, &mut app, Key::M);
        assert_eq!(app.log.notes(), "00:00:00  Backstage");
        assert_eq!(app.log.marks[0].recording_ms, None);
        assert!(app.log_dirty);
        app.dialog = Some(Dialog::Connect);
        send(&ctx, &mut app, Key::Space);
        send(&ctx, &mut app, Key::M);
        assert_eq!(app.local.programme, 2);
        assert_eq!(app.log.marks.len(), 1);
    }

    #[test]
    fn switching_collections_clears_the_local_fade() {
        let mut app = Studio::new(&Context::default());
        app.cut(true);
        assert!(app.fade.is_some());
        let mut show = Show::blank("Test");
        show.add("One").unwrap();
        app.replace(show);
        assert!(app.fade.is_none());
        app.cut(false);
        assert_eq!(app.local.programme, 0);
    }

    #[test]
    fn capture_can_release_its_generated_preview_only_on_an_untouched_desk() {
        use eframe::App;
        let ctx = Context::default();
        let mut app = Studio::new(&ctx);
        app.camera = Some(camera::Camera::new(true));
        app.camera.as_mut().unwrap().demo_cards();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !app
            .camera
            .as_ref()
            .is_some_and(|c| c.demo_ready() && c.has_prepared_cards())
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(15));
            let _ = ctx.run(RawInput::default(), |ctx| {
                app.update(ctx, &mut eframe::Frame::_new_kittest());
            });
        }
        app.log_dirty = true;
        app.finish_demo_preview();
        assert!(app.camera.as_ref().unwrap().has_preview_work());
        app.log_dirty = false;
        app.finish_demo_preview();
        assert!(app.camera.is_none());
        assert!(!app.closing);
    }

    #[test]
    fn cancelling_exit_from_camera_preserves_preroll_and_prepared_cards() {
        use eframe::App;

        let ctx = Context::default();
        let mut app = Studio::new(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(930., 580.));
        let step = |app: &mut Studio, mut input: RawInput| -> FullOutput {
            input.screen_rect = Some(screen);
            ctx.run(input, |ctx| {
                app.update(ctx, &mut eframe::Frame::_new_kittest());
            })
        };
        let close_input = || {
            let mut input = RawInput::default();
            input
                .viewports
                .get_mut(&ViewportId::ROOT)
                .unwrap()
                .events
                .push(ViewportEvent::Close);
            input
        };
        let click = |app: &mut Studio, caption: &str| -> FullOutput {
            for _ in 0..3 {
                let _ = step(app, RawInput::default());
            }
            let out = step(app, RawInput::default());
            let pos = out
                .shapes
                .iter()
                .rev()
                .find_map(|shape| {
                    let Shape::Text(text) = &shape.shape else {
                        return None;
                    };
                    (text.galley.text() == caption)
                        .then(|| Rect::from_min_size(text.pos, text.galley.size()).center())
                })
                .unwrap_or_else(|| panic!("Missing button {caption}"));
            let _ = step(
                app,
                RawInput {
                    events: vec![Event::PointerMoved(pos)],
                    ..Default::default()
                },
            );
            let _ = step(
                app,
                RawInput {
                    events: vec![Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    }],
                    ..Default::default()
                },
            );
            step(
                app,
                RawInput {
                    events: vec![Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: Modifiers::NONE,
                    }],
                    ..Default::default()
                },
            )
        };

        app.dirty = true;
        app.camera = Some(camera::Camera::new(true));
        app.camera.as_mut().unwrap().demo_cards();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !app
            .camera
            .as_ref()
            .is_some_and(|c| c.demo_ready() && c.has_prepared_cards())
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(15));
            let _ = step(&mut app, RawInput::default());
        }
        app.camera.as_mut().unwrap().close_cards();
        app.camera.as_mut().unwrap().enable_test_preroll();
        while !app.camera.as_ref().is_some_and(camera::Camera::has_preroll) {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(15));
            let _ = step(&mut app, RawInput::default());
        }

        let _ = click(&mut app, "Back to desk");
        let _ = click(&mut app, "Keep preview");
        assert!(app.camera.as_ref().unwrap().has_preroll());
        assert!(app.camera.as_ref().unwrap().has_prepared_cards());

        // Requesting close opens Dialog::Exit without dropping the camera first.
        let out = step(&mut app, close_input());
        assert!(
            out.viewport_output[&ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::CancelClose)
        );
        assert!(matches!(app.dialog, Some(Dialog::Exit)));
        assert!(app.camera.is_some());
        assert!(app.camera.as_ref().unwrap().has_preroll());
        assert!(app.camera.as_ref().unwrap().has_prepared_cards());

        // Cancelling keeps the camera session, pre-roll and prepared cards intact.
        let _ = click(&mut app, "Cancel");
        assert!(app.dialog.is_none());
        assert!(!app.closing);
        assert!(app.camera.is_some());
        assert!(app.camera.as_ref().unwrap().has_preroll());
        assert!(app.camera.as_ref().unwrap().has_prepared_cards());

        // Buffered private pre-roll alone also guards window close; Escape cancels safely.
        app.dirty = false;
        app.log_dirty = false;
        let out = step(&mut app, close_input());
        assert!(
            out.viewport_output[&ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::CancelClose)
        );
        assert!(matches!(app.dialog, Some(Dialog::Exit)));
        let _ = step(
            &mut app,
            RawInput {
                events: vec![Event::Key {
                    key: Key::Escape,
                    physical_key: Some(Key::Escape),
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }],
                ..Default::default()
            },
        );
        assert!(app.dialog.is_none());
        assert!(app.camera.is_some());
        assert!(app.camera.as_ref().unwrap().has_preroll());
        assert!(app.camera.as_ref().unwrap().has_prepared_cards());

        // Confirming exit drops the camera and closes the viewport.
        let _ = step(&mut app, close_input());
        assert!(matches!(app.dialog, Some(Dialog::Exit)));
        let out = click(&mut app, "Discard and exit");
        assert!(app.closing);
        assert!(app.camera.is_none());
        assert!(
            out.viewport_output[&ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::Close)
        );
    }

    #[test]
    fn closing_window_during_audio_preroll_cancels_close_without_stopping_session() {
        use eframe::App;

        let ctx = Context::default();
        let mut app = Studio::new(&ctx);
        app.dirty = true;
        app.demo_levels();
        app.audio
            .session
            .as_mut()
            .unwrap()
            .set_preroll(studio_audio::PreRoll::Seconds60)
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while app
            .audio
            .session
            .as_ref()
            .is_none_or(|s| s.status().preroll_frames == 0)
        {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(12));
        }
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(930., 580.))),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&ViewportId::ROOT)
            .unwrap()
            .events
            .push(ViewportEvent::Close);
        let out = ctx.run(input, |ctx| {
            app.update(ctx, &mut eframe::Frame::_new_kittest());
        });
        assert!(
            out.viewport_output[&ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::CancelClose)
        );
        assert!(matches!(app.dialog, Some(Dialog::Audio)));
        assert!(
            app.audio
                .session
                .as_ref()
                .is_some_and(|s| !s.stopping() && s.status().preroll_frames > 0)
        );
        let _ = app.audio.session.as_mut().unwrap().stop();
    }
}
