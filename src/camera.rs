//! Single-camera desk. A movie is deliberately isolated from rehearsal
//! cards, the independent WAV recorder and the OBS control connection.
use super::*;
use studio_video::{Device, Input, MasterStatus, PREVIEW_BYTES, PREVIEW_SIZE, Session, Status};
mod bundle;
mod cards;
mod connections;
mod continuity;
mod gig;
mod mix;
mod output;
#[path = "remote.rs"]
mod remote;
mod soundcheck;
mod sources;
mod titles;
mod venue;
use output::ServerForm;
use studio_video::{LocalServer, Stream, StreamStatus};
pub use venue::Mode;

pub const VIDEO_LABEL: &str = "Video & stream…";
pub const VIDEO_HINT: &str =
    "Record video or rehearse a stream with Sapflow. Finish any WAV first.";

#[derive(Clone, Copy, PartialEq)]
enum Discard {
    Leave,
    ChangeInputs,
}

// A queued change can begin retaining audio before the next repaint.
fn custom_programme(status: studio_audio::programme::Status) -> bool {
    status.pending
        || status.preroll_frames > 0
        || status
            .mix
            .is_some_and(|mix| studio_audio::programme::Mix::new(status.input_channels) != Ok(mix))
}

pub struct Camera {
    remote: remote::Remote,
    titles: titles::Titles,
    mode: Mode,
    cards: cards::Cards,
    incidents: continuity::Incidents,
    venue_note: Option<&'static str>,
    offer_check: bool,
    cameras: Vec<Device>,
    mics: Vec<Device>,
    video: Option<usize>,
    sound: Option<usize>,
    profile: studio_video::VideoProfile,
    record_config: studio_video::RecordConfig,
    session: Option<Session>,
    backup: backup::Backup,
    status: Status,
    health: soundcheck::Monitor,
    audio_mix: mix::Panel,
    frame: Option<TextureHandle>,
    pixels: Vec<u8>,
    cue: String,
    marks: Vec<(u64, String)>,
    recovery: Option<std::thread::JoinHandle<Result<u64, &'static str>>>,
    recovered_ms: Option<u64>,
    chapter_note: Option<(String, Color32)>,
    calibrator: Option<studio_video::sync_cal::SyncCalibrator>,
    calibrator_started: Instant,
    bundle_note: Option<(&'static str, Color32)>,
    pending_bundle_mix: Option<(u16, u32, studio_audio::programme::Mix)>,
    message: Option<&'static str>,
    confirm: bool,
    discard: Option<Discard>,
    gig: Option<gig::Gig>,
    server: Option<ServerForm>,
    destination: Option<String>,
    viewer: Option<studio_video::Viewer>,
    listener: Option<studio_video::Listener>,
    #[cfg(target_os = "macos")]
    playback: Option<std::thread::JoinHandle<Result<studio_video::Playback, &'static str>>>,
    #[cfg(target_os = "macos")]
    playback_note: Option<(&'static str, Color32)>,
    last_image: Instant,
    demo_setup: bool,
    demo_mix: bool,
    demo_long: bool,
}

impl Camera {
    pub fn for_mode(mode: Mode) -> Self {
        Self {
            mode,
            ..Self::new(false)
        }
    }

    pub fn new(demo: bool) -> Self {
        let (mics, cameras): (Vec<_>, Vec<_>) = if demo {
            (vec![], vec![])
        } else {
            studio_video::devices().into_iter().partition(|d| d.audio)
        };
        let mut desk = Self {
            remote: Default::default(),
            titles: Default::default(),
            mode: Mode::Camera,
            cards: Default::default(),
            incidents: Default::default(),
            venue_note: None,
            offer_check: false,
            video: (!cameras.is_empty()).then_some(0),
            cameras,
            mics,
            sound: None,
            profile: studio_video::VideoProfile::default(),
            record_config: studio_video::RecordConfig::default(),
            session: None,
            backup: Default::default(),
            status: Status::default(),
            health: soundcheck::Monitor::default(),
            audio_mix: Default::default(),
            frame: None,
            pixels: vec![0; PREVIEW_BYTES],
            cue: String::new(),
            marks: vec![],
            recovery: None,
            recovered_ms: None,
            chapter_note: None,
            calibrator: None,
            calibrator_started: Instant::now(),
            bundle_note: None,
            pending_bundle_mix: None,
            message: None,
            confirm: false,
            discard: None,
            gig: None,
            server: None,
            destination: None,
            viewer: None,
            listener: None,
            #[cfg(target_os = "macos")]
            playback: None,
            #[cfg(target_os = "macos")]
            playback_note: None,
            last_image: Instant::now(),
            demo_setup: demo && std::env::var_os("STUDIO_DEMO_SETUP").is_some(),
            demo_mix: demo && std::env::var_os("STUDIO_DEMO_MIX").is_some(),
            demo_long: demo && std::env::var_os("STUDIO_DEMO_LONG").is_some(),
        };
        if desk.demo_setup {
            desk.mode = Mode::Broadcast;
        } else if demo {
            desk.start();
            if std::env::var_os("STUDIO_DEMO_CARDS").is_some() {
                desk.cards.demo();
            }
            if std::env::var_os("STUDIO_DEMO_GIG").is_some() {
                desk.gig = Some(gig::Gig::default());
            } else if std::env::var_os("STUDIO_DEMO_OUTPUT").is_some() {
                desk.server = Some(ServerForm::default());
            }
        }
        desk
    }

    fn start(&mut self) {
        let source = match self.video {
            None => Input::Pattern { tone: true },
            Some(i) => Input::Camera {
                camera: &self.cameras[i],
                microphone: self.sound.map(|j| &self.mics[j]),
            },
        };
        self.message = None;
        self.recovered_ms = None;
        self.chapter_note = None;
        self.bundle_note = None;
        self.cards.set_target(self.profile.dimensions());
        match Session::open_with_profile(source, self.profile) {
            Ok(s) => {
                self.session = Some(s);
                self.offer_check = self.mode != Mode::Camera;
            }
            Err(e) => self.message = Some(e),
        }
    }

    fn reset(&mut self) {
        self.discard = None;
        self.backup = Default::default();
        self.health.next(self.status, self.session.as_ref());
        if self.session.as_ref().is_some_and(|s| {
            let status = s.mix_status();
            status.mix.is_some_and(|mix| {
                mix.route
                    != studio_audio::ChannelRoute::default_for(status.input_channels)
                        .unwrap_or(mix.route)
                    || mix.tracks.active()
            })
        }) {
            // A new preview starts on the first input pair. Never carry
            // rehearsal credit across an explicit programme change.
            self.health.rehearsal = None;
        }
        self.cards.finish();
        self.audio_mix = Default::default();
        self.session = None;
        self.status = Status::default();
        self.frame = None;
        self.pixels.fill(0);
        self.cue.clear();
        self.marks.clear();
        self.incidents = Default::default();
        self.remote = Default::default();
        self.titles = Default::default();
        #[cfg(target_os = "macos")]
        {
            self.playback = None;
            self.playback_note = None;
        }
        self.gig = None;
        self.offer_check = false;
        self.server = None;
        self.destination = None;
        self.viewer = None;
        self.listener = None;
        self.confirm = false;
        self.chapter_note = None;
        self.calibrator = None;
        self.bundle_note = None;
        self.pending_bundle_mix = None;
        self.message = None;
    }

    fn recover(&mut self) {
        let Some(source) = rfd::FileDialog::new()
            .set_title("Choose an interrupted Studio recording")
            .add_filter("Studio video", &["mp4", "mov", "mkv"])
            .pick_file()
        else {
            return;
        };
        let ext = source
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        let (default_name, filter_label, filter_ext) = match ext.as_deref() {
            Some("mkv") => ("Recovered.mkv", "MKV", "mkv"),
            Some("mov") => ("Recovered.mov", "MOV", "mov"),
            _ => ("Recovered.mp4", "MP4", "mp4"),
        };
        let Some(destination) = rfd::FileDialog::new()
            .set_title("Save recovered video as a new file")
            .set_file_name(default_name)
            .add_filter(filter_label, &[filter_ext])
            .save_file()
        else {
            return;
        };
        self.message = None;
        self.recovered_ms = None;
        self.recovery = Some(std::thread::spawn(move || {
            studio_video::recover(&source, &destination)
        }));
    }

    #[cfg(target_os = "macos")]
    fn read_stream_copy(&mut self, ctx: &Context) {
        let Some(worker) = self.playback.as_ref() else {
            return;
        };
        if !worker.is_finished() {
            ctx.request_repaint_after(Duration::from_millis(50));
            return;
        }
        self.playback_note = Some(match self.playback.take().unwrap().join() {
            Ok(Ok(sample)) => {
                let image = ColorImage::from_rgba_unmultiplied(PREVIEW_SIZE, &sample.rgba);
                self.frame = Some(ctx.load_texture("Stream copy", image, TextureOptions::LINEAR));
                match sample.peak {
                    Some(value) if value < 33 => {
                        ("Opening sound is very quiet. Check your mixer.", GOLD)
                    }
                    Some(_) => ("Picture and sound found at the start.", TEAL),
                    None => ("Opening picture checked · no audio selected", DIM),
                }
            }
            _ => ("Could not check the stream copy. Try playing it.", GOLD),
        });
    }

    fn refresh(&mut self, ctx: &Context) {
        if let Some(worker) = self.recovery.as_ref() {
            if !worker.is_finished() {
                ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            match self
                .recovery
                .take()
                .unwrap()
                .join()
                .unwrap_or(Err("Could not finish recovery."))
            {
                Ok(ms) => self.recovered_ms = Some(ms),
                Err(e) => self.message = Some(e),
            }
        }
        let Some(s) = &self.session else { return };
        if self.status.finished() {
            #[cfg(target_os = "macos")]
            self.read_stream_copy(ctx);
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(33));
        let old = self.status.preview;
        self.status = s.preview(&mut self.pixels, old);
        self.health.update(self.status, s);
        match s.stream_status() {
            Some(StreamStatus::Sending | StreamStatus::AudioOnly) => {
                if let Some(viewer) = self.viewer.take() {
                    match viewer.start() {
                        Ok(listener) => self.listener = Some(listener),
                        Err(e) => self.message = Some(e),
                    }
                }
            }
            Some(StreamStatus::Starting | StreamStatus::Reconnecting { .. }) => (),
            _ => {
                self.viewer = None;
                self.listener = None;
            }
        }
        if self.status.finished() {
            self.cards.finish();
            self.audio_mix = Default::default();
            self.frame = None;
            self.pixels.fill(0);
            self.confirm = false;
            #[cfg(target_os = "macos")]
            if let Some(StreamStatus::Saved(_)) = s.stream_status()
                && let Some(dir) = s.folder()
            {
                let path = dir.join("Stream.mp4");
                let audio = self.status.has_audio();
                self.playback = Some(std::thread::spawn(move || {
                    studio_video::readback(&path, audio)
                }));
            }
        } else if self.status.preview > old {
            self.last_image = Instant::now();
            if !self.has_take()
                && !self.status.finished()
                && let Some(cal) = &mut self.calibrator
            {
                let audio_peak = self.status.peak.max(self.status.peak_right);
                cal.observe(
                    self.calibrator_started.elapsed().as_millis() as u64,
                    &self.pixels,
                    audio_peak,
                );
            }
            let image = ColorImage::from_rgba_unmultiplied(PREVIEW_SIZE, &self.pixels);
            if let Some(t) = &mut self.frame {
                t.set(image, TextureOptions::LINEAR);
            } else {
                self.frame =
                    Some(ctx.load_texture("Camera preview", image, TextureOptions::LINEAR));
            }
        }
        self.try_stage_pending_bundle_mix();
    }

    pub fn demo_ready(&self) -> bool {
        self.demo_setup
            || self.video.is_none()
                && self.status.preview >= 6
                && self.status.soundcheck.frames >= 16000
                && self.frame.is_some()
                && !self.has_take()
    }

    fn has_take(&self) -> bool {
        self.session.as_ref().and_then(Session::folder).is_some()
    }
    pub(super) fn begin_graceful_shutdown(&mut self, ctx: &Context) -> bool {
        if let Some(session) = self.session.as_mut()
            && !session.stopping()
            && !self.status.finished()
        {
            session.stop();
        }
        self.refresh(ctx);
        self.busy()
    }

    pub fn busy(&self) -> bool {
        self.recovery.is_some() || (self.has_take() && !self.status.finished())
    }
    fn stopping(&self) -> bool {
        self.session.as_ref().is_some_and(Session::stopping)
    }
    fn can_mark(&self) -> bool {
        self.status.active()
            && (self.status.frames > 0 || self.status.milliseconds > 0)
            && !self.stopping()
    }

    // The native switch can be preparing before the holding picture is
    // visible. Check both stages, including after returning from a picker.
    fn camera_ready(&mut self) -> bool {
        if let Some(session) = self.session.as_mut() {
            let state = session.camera_switch();
            let changed = !matches!(
                state,
                studio_video::CameraSwitch::Idle | studio_video::CameraSwitch::Stayed { .. }
            );
            return self.switch_ready(
                self.status.camera_switching(),
                state.is_switching(),
                changed || self.status.camera_absent(),
            );
        }
        true
    }

    fn switch_ready(&mut self, holding_switch: bool, pending: bool, changed: bool) -> bool {
        if holding_switch || pending || changed {
            self.health.rehearsal = None;
        }
        !holding_switch && !pending
    }

    fn source_name(&self) -> &str {
        if !self.status.finished() {
            if self.status.camera_switching() {
                return "Holding picture · switching camera";
            }
            if self.status.camera_absent() {
                return "Holding picture · camera unavailable";
            }
        }
        if self.demo_long {
            return "Test pattern · stage left · wide camera · unobstructed audience return · festival control";
        }
        self.video
            .map_or("Test pattern", |idx| self.cameras[idx].name.as_str())
    }
    fn audio_name(&self) -> &str {
        if self.demo_long {
            return "Test tone · front of house · main stereo matrix · USB audio interface · channels 31 and 32";
        }
        if self.video.is_none() {
            "Test tone"
        } else {
            self.sound
                .map_or("No audio", |idx| self.mics[idx].name.as_str())
        }
    }

    fn mark(&mut self) {
        if !self.can_mark() {
            return;
        }
        let label = if self.cue.trim().is_empty() {
            format!("Cue {}", self.marks.len() + 1)
        } else {
            self.cue.trim().into()
        };
        match self.session.as_mut().unwrap().mark(&label) {
            Ok(ms) => {
                self.marks.push((ms, label));
                self.cue.clear();
                self.message = None;
            }
            Err(e) => self.message = Some(e),
        }
    }

    fn setup(&mut self, ui: &mut Ui) {
        if self.recovery.is_some() {
            ui.heading("Recovering video…");
            ui.label("Keep Studio open while it saves the new MP4.");
            return;
        }
        let before = (self.video, self.sound, self.profile, self.record_config);
        ScrollArea::vertical()
            .id_salt("camera-setup")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                self.setup_controls(ui, before);
            });
    }

    fn setup_controls(
        &mut self,
        ui: &mut Ui,
        before: (
            Option<usize>,
            Option<usize>,
            studio_video::VideoProfile,
            studio_video::RecordConfig,
        ),
    ) {
        ui.heading(format!("{} setup", self.mode.name()));
        self.venue_controls(ui);
        self.bundle_setup_controls(ui);
        ui.add_space(12.);
        ui.strong("Picture");
        ComboBox::from_id_salt("video")
            .width(ui.available_width())
            .truncate()
            .selected_text(self.source_name())
            .show_ui(ui, |ui| {
                for (i, d) in self.cameras.iter().enumerate() {
                    ui.selectable_value(&mut self.video, Some(i), &d.name);
                }
                ui.selectable_value(&mut self.video, None, "Test pattern");
            })
            .response
            .spoken("Picture input")
            .on_hover_text(self.source_name());
        ui.add_space(7.);
        ui.strong("Sound");
        if self.video.is_some() {
            ComboBox::from_id_salt("mic")
                .width(ui.available_width())
                .truncate()
                .selected_text(self.audio_name())
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.sound, None, "No audio");
                    for (i, d) in self.mics.iter().enumerate() {
                        ui.selectable_value(&mut self.sound, Some(i), &d.name);
                    }
                })
                .response
                .spoken("Sound input")
                .on_hover_text(self.audio_name());
            ui.label(RichText::new("Preview opens only the selected devices. No file is saved until you start recording.").color(DIM));
        } else {
            ui.label("Test tone");
            ui.label(
                RichText::new(
                    "Generated picture and sound. Your camera, microphone and speakers stay off.",
                )
                .color(DIM),
            );
        }
        ui.add_space(7.);
        ui.strong("Video format");
        let prev_profile = self.profile;
        let format_label = self.profile.label();
        ComboBox::from_id_salt("video-profile")
            .width(ui.available_width())
            .truncate()
            .selected_text(&format_label)
            .show_ui(ui, |ui| {
                for (name, preset) in studio_video::VideoProfile::PRESETS {
                    ui.selectable_value(&mut self.profile, *preset, *name);
                }
            })
            .response
            .spoken("Video format")
            .on_hover_text(format_label);
        if self.profile != prev_profile {
            if self.profile.is_hdr() && !self.record_config.codec.is_10bit() {
                self.record_config.codec = studio_video::ArchiveCodec::Hevc10;
            }
            let prev_default = studio_video::RecordConfig::for_profile(prev_profile);
            if self.record_config.preset() != studio_video::StreamPreset::VenueFibre {
                self.record_config
                    .set_preset(self.record_config.preset(), self.profile);
            } else if self.record_config.stream_profile == prev_default.stream_profile {
                self.record_config.stream_profile =
                    studio_video::RecordConfig::for_profile(self.profile).stream_profile;
            }
        }
        ui.add_space(5.);
        ui.strong("Archive codec");
        let codec_name = self.record_config.codec.name();
        ComboBox::from_id_salt("archive-codec")
            .width(ui.available_width())
            .truncate()
            .selected_text(codec_name)
            .show_ui(ui, |ui| {
                for &codec in studio_video::ArchiveCodec::ALL {
                    let allowed = if cfg!(target_os = "macos") {
                        !self.profile.is_hdr() || codec.is_10bit()
                    } else {
                        !codec.is_prores() && (!self.profile.is_hdr() || codec.is_10bit())
                    };
                    if allowed {
                        ui.selectable_value(&mut self.record_config.codec, codec, codec.name());
                    }
                }
            })
            .response
            .spoken("Archive codec")
            .on_hover_text(codec_name);
        ui.add_space(5.);
        ui.strong("Stream preset");
        let mut preset = self.record_config.preset();
        let prev_preset = preset;
        ComboBox::from_id_salt("stream-preset")
            .width(ui.available_width())
            .truncate()
            .selected_text(preset.name())
            .show_ui(ui, |ui| {
                for &choice in studio_video::StreamPreset::ALL {
                    ui.selectable_value(&mut preset, choice, choice.name());
                }
            })
            .response
            .spoken("Stream preset")
            .on_hover_text(preset.summary());
        if preset != prev_preset {
            self.record_config.set_preset(preset, self.profile);
        }
        ui.colored_label(DIM, preset.summary());
        ui.add_space(5.);
        ui.strong("Stream output");
        let stream_label = if self.record_config.stream_profile == self.profile {
            "Match capture".to_owned()
        } else {
            self.record_config.stream_profile.label()
        };
        ComboBox::from_id_salt("stream-profile")
            .width(ui.available_width())
            .truncate()
            .selected_text(&stream_label)
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut self.record_config.stream_profile,
                    self.profile,
                    "Match capture",
                );
                ui.selectable_value(
                    &mut self.record_config.stream_profile,
                    studio_video::VideoProfile::UHD4K60,
                    "4K UHD · 60 fps (NV12 SDR)",
                );
                ui.selectable_value(
                    &mut self.record_config.stream_profile,
                    studio_video::VideoProfile::FHD1080P60,
                    "1080p · 60 fps (NV12 SDR)",
                );
                ui.selectable_value(
                    &mut self.record_config.stream_profile,
                    studio_video::VideoProfile::FHD1080P30,
                    "1080p · 30 fps (NV12 SDR)",
                );
                ui.selectable_value(
                    &mut self.record_config.stream_profile,
                    studio_video::VideoProfile::HD720P30,
                    "720p · 30 fps (NV12 SDR)",
                );
            })
            .response
            .spoken("Stream output")
            .on_hover_text(stream_label);
        ui.add_space(5.);
        ui.strong("Stream audio");
        let mut aac_bps = self.record_config.audio_bitrate_pref();
        ComboBox::from_id_salt("stream-audio")
            .width(ui.available_width())
            .truncate()
            .selected_text(aac_bps.name())
            .show_ui(ui, |ui| {
                for &choice in studio_video::AacBitrate::ALL {
                    ui.selectable_value(&mut aac_bps, choice, choice.name());
                }
            })
            .response
            .spoken("Stream audio")
            .on_hover_text(aac_bps.name());
        self.record_config.stream_audio_bitrate_bps = aac_bps.bps();
        ui.add_space(5.);
        ui.strong("Stream codec");
        let mut stream_codec = self.record_config.stream_codec_pref();
        ComboBox::from_id_salt("stream-codec")
            .width(ui.available_width())
            .truncate()
            .selected_text(stream_codec.name())
            .show_ui(ui, |ui| {
                for &choice in studio_video::StreamCodec::ALL {
                    ui.selectable_value(&mut stream_codec, choice, choice.name());
                }
            })
            .response
            .spoken("Stream codec")
            .on_hover_text(stream_codec.name());
        self.record_config.stream_codec = stream_codec as u32;
        ui.add_space(5.);
        ui.horizontal(|ui| {
            ui.strong("A/V sync offset");
            ui.add(
                DragValue::new(&mut self.record_config.av_sync_offset_ms)
                    .range(-500..=500)
                    .suffix(" ms"),
            )
            .spoken("A/V sync offset");
        });
        ui.colored_label(
            DIM,
            "Locked once recording starts. Calibrate in preview with flash + pulse.",
        );
        ui.add_space(8.);
        if before != (self.video, self.sound, self.profile, self.record_config) {
            self.health.rehearsal = None;
            self.cards.set_target(self.profile.dimensions());
        }
        let needs_mixer = self.mode == Mode::Gig && self.video.is_some() && self.sound.is_none();
        if needs_mixer {
            ui.colored_label(GOLD, "Select your mixer for Gig mode.");
        }
        if primary(ui, "Start preview", !needs_mixer).clicked() {
            self.start();
        }
        if ui.button("Refresh inputs").clicked() {
            self.refresh_inputs();
        }
        ui.add_space(8.);
        ui.separator();
        if ui.button("Recover video…").clicked() {
            self.recover();
        }
        ui.colored_label(
            DIM,
            "Save a playable copy of an interrupted Studio take. The original stays intact.",
        );
        #[cfg(not(target_os = "macos"))]
        if self.cameras.is_empty() {
            ui.colored_label(GOLD, "No camera found. Connect one and refresh inputs.");
        }
    }

    fn choose_folder(&mut self, rehearsal: bool) {
        let title = if rehearsal {
            "Choose a folder for the original and stream copy"
        } else {
            "Choose a folder to start recording"
        };
        let Some(parent) = rfd::FileDialog::new().set_title(title).pick_folder() else {
            return;
        };
        self.start_take(&parent, rehearsal.then_some(Stream::Rehearsal));
    }

    fn start_take(&mut self, parent: &std::path::Path, stream: Option<Stream>) {
        if !self.camera_ready() {
            self.message = Some("Wait for the camera switch to finish before recording.");
            return;
        }
        self.message = self
            .session
            .as_mut()
            .unwrap()
            .record_take_with_config(
                parent,
                stream,
                self.backup.folder.as_ref(),
                self.record_config,
                self.backup.mirror_video,
            )
            .err();
        if self.message.is_none() {
            self.calibrator = None;
            self.pending_bundle_mix = None;
            self.audio_mix.lock_for_take();
        }
    }

    fn meters(&self, ui: &mut Ui) {
        let status = self.status;
        let mono = status.audio_format().is_some_and(|f| f.channels == 1);
        let stalled = self.health.stalled();
        for (name, peak) in [
            (if mono { "M" } else { "L" }, status.peak),
            ("R", status.peak_right),
        ]
        .into_iter()
        .take(if mono { 1 } else { 2 })
        {
            let db = 20. * (if stalled { 0. } else { peak as f32 / 32768. }).log10();
            ui.horizontal(|ui| {
                ui.monospace(name);
                let width = ui.available_width() - 80.;
                ui.add(
                    ProgressBar::new(((db + 60.) / 60.).clamp(0., 1.))
                        .desired_width(width)
                        .desired_height(7.)
                        .fill(if db > -3. { GOLD } else { TEAL }),
                );
                ui.monospace(if stalled {
                    "—".into()
                } else if db < -60. {
                    "quiet".into()
                } else {
                    format!("{db:.0} dBFS")
                });
            });
        }
        self.held_peaks(ui);
    }

    fn held_peaks(&self, ui: &mut Ui) {
        let [l, r] = self.status.soundcheck.peaks;
        let level = |v: i64| {
            if v >= 32768 {
                "CLIP".to_owned()
            } else if v == 0 {
                "—".to_owned()
            } else {
                format!("{:.1}", 20. * (v as f32 / 32768.).log10())
            }
        };
        let label = if self.status.audio_format().is_some_and(|f| f.channels == 1) {
            format!("Peak   M {} dBFS", level(l))
        } else {
            format!("Peaks   L {}   R {} dBFS", level(l), level(r))
        };
        ui.colored_label(
            if l.max(r) >= 32768 || (self.video.is_some() && l.max(r) >= soundcheck::HEADROOM) {
                GOLD
            } else {
                DIM
            },
            label,
        );
    }

    fn viewer_sound(&self, ui: &mut Ui) {
        if let Some(listener) = &self.listener {
            use studio_video::ListenState::*;
            let source = if listener.is_public_programme() {
                "Public programme"
            } else {
                "Source return"
            };
            let (colour, text) = match listener.state() {
                Checking => (DIM, "checking…"),
                Unavailable => (GOLD, "unavailable"),
                Stalled => (GOLD, "no fresh audio"),
                Quiet => (GOLD, "both quiet"),
                LeftQuiet => (GOLD, "left quiet"),
                RightQuiet => (GOLD, "right quiet"),
                Stereo => (TEAL, "sound on L and R"),
            };
            ui.colored_label(colour, format!("{source} · {text}")).on_hover_text(
                "Samples the selected playlist here. This cannot confirm uninterrupted playback on other devices.",
            );
        }
    }

    fn stream_info(&mut self, ui: &mut Ui) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let Some(status) = session.stream_status() else {
            return;
        };
        ui.add_space(3.);
        let delivery = session.stream_delivery();
        let missing = delivery.expired.saturating_add(delivery.outside_tail);
        if missing > 0 {
            ui.colored_label(
                GOLD,
                format!(
                    "Primary audio gap · {} encoded frames per channel",
                    missing.saturating_mul(1024)
                ),
            );
        }
        if delivery.unverified > 0 {
            ui.colored_label(
                GOLD,
                format!("Unverified audio handovers · {}", delivery.unverified),
            );
        }
        if delivery.report_failed {
            ui.colored_label(GOLD, "Could not save the stream check.");
        }
        if let Some(extra) = session.secondary_status() {
            let (colour, label) = match extra {
                StreamStatus::Starting => (DIM, "SRT audio · connecting"),
                StreamStatus::AudioOnly => (TEAL, "SRT audio · receiver acknowledged"),
                StreamStatus::Failed(msg) => (GOLD, msg),
                StreamStatus::Stopping => (DIM, "SRT audio · stopping"),
                _ => (DIM, "SRT audio · stopped"),
            };
            ui.colored_label(colour, label);
            if status.finished()
                && !extra.finished()
                && !self.stopping()
                && ui.button("Stop SRT audio").clicked()
            {
                session.stop_sending();
            }
        }
        match status {
            StreamStatus::Starting => {
                ui.colored_label(DIM, "Starting stream…");
                if self.destination.is_some()
                    && !self.stopping()
                    && ui.button("Cancel sending").clicked()
                {
                    session.stop_sending();
                }
            }
            StreamStatus::Reconnecting {
                attempt,
                limit,
                audio_only,
            } => {
                let kind = if audio_only { "audio" } else { "stream" };
                ui.colored_label(
                    GOLD,
                    format!("Reconnecting {kind} · try {attempt} of {limit}"),
                );
                self.viewer_sound(ui);
                if self.main_running() {
                    ui.label("Local WAV recording continues.");
                }
                if !self.stopping() && ui.button("Stop sending only").clicked() {
                    session.stop_sending();
                }
            }
            StreamStatus::Sending | StreamStatus::AudioOnly => {
                let host = self.destination.as_deref().unwrap_or("server");
                ui.add(
                    Label::new(RichText::new(format!("Destination · {host}")).color(GOLD))
                        .truncate(),
                )
                .on_hover_text(host);
                self.viewer_sound(ui);
                let aac_kbps = self.record_config.audio_bitrate_pref().bps() / 1000;
                if status == StreamStatus::AudioOnly {
                    ui.colored_label(GOLD, format!("Audio only · {aac_kbps} kb/s target"));
                    let wait = session.restore_wait();
                    if !wait.is_zero() {
                        ui.label(format!(
                            "Restore in {} s · protecting recording",
                            wait.as_secs_f32().ceil() as u64
                        ));
                    } else if !self.stopping()
                        && ui
                            .button("Restore video")
                            .on_hover_text("Reconnect with a picture. Sound may pause briefly.")
                            .clicked()
                    {
                        session.restore_video();
                    }
                } else if let Some(rate) = session.video_target()
                    && rate < self.record_config.initial_stream_bitrate_bps()
                {
                    ui.colored_label(
                        GOLD,
                        format!("Video reduced · {:.2} Mb/s target", rate as f32 / 1e6),
                    );
                    if self.status.has_audio() {
                        ui.label(format!("Audio target unchanged · {aac_kbps} kb/s"));
                    }
                }
                if !self.stopping() && ui.button("Stop sending only").clicked() {
                    session.stop_sending();
                }
            }
            StreamStatus::Stopping => {
                ui.label("Stopping stream…");
            }
            StreamStatus::Stopped => {
                ui.label("Sending stopped");
            }
            StreamStatus::Sent => {
                let count = session.stream_recoveries();
                if count == 0 {
                    ui.label("Stream sent · check the receiver");
                } else {
                    let label = if count == 1 {
                        "reconnection"
                    } else {
                        "reconnections"
                    };
                    ui.colored_label(GOLD, format!("Stream ended · {count} {label}"));
                    ui.label("Check the received recording for gaps.");
                }
            }
            StreamStatus::Receiving(count) => {
                ui.colored_label(
                    TEAL,
                    format!(
                        "Private rehearsal · {count} {}",
                        if count == 1 { "segment" } else { "segments" }
                    ),
                );
            }
            StreamStatus::Saved(count) => {
                if self.status.short_rehearsal(session.stream_status()) {
                    ui.colored_label(GOLD, "Rehearsal copy ended early");
                    if !self.status.finished() {
                        return;
                    }
                } else {
                    ui.strong("Received stream");
                }
                ui.colored_label(
                    DIM,
                    format!(
                        "Stream.mp4 · {count} {}",
                        if count == 1 { "segment" } else { "segments" }
                    ),
                );
                #[cfg(not(target_os = "macos"))]
                ui.label("Open Stream.mp4 in the take folder to check picture and sound.");
                #[cfg(target_os = "macos")]
                if let Some((note, colour)) = self.playback_note {
                    ui.colored_label(colour, note);
                } else {
                    ui.label("Checking playback…");
                }
                #[cfg(target_os = "macos")]
                if let Some(dir) = session.folder()
                    && ui.button("Play stream copy").clicked()
                    && std::process::Command::new("/usr/bin/open")
                        .arg(dir.join("Stream.mp4"))
                        .status()
                        .is_err()
                {
                    self.message = Some("Cannot play the stream copy. Check the take folder.");
                }
            }
            StreamStatus::Failed(reason) => {
                ui.colored_label(GOLD, reason);
                if self.can_mark() && self.status.error().is_none() && self.main_running() {
                    ui.label("Local WAV recording continues.");
                }
            }
        }
    }

    fn controls(&mut self, ui: &mut Ui) {
        if self.session.is_none() {
            return self.setup(ui);
        }
        let status = self.status;
        let finished = status.finished();
        let take = self.has_take();
        let stale = self.last_image.elapsed() > Duration::from_secs(1);
        if let Some(warning) = status.camera_notice() {
            ui.colored_label(GOLD, warning);
        }
        let failed_wav = self.main_failed();
        let copy = self.session.as_ref().and_then(Session::backup);
        let failed_backup = copy
            .as_ref()
            .is_some_and(|b| b.failed() || finished && !b.saved());
        let check_audio =
            self.audio_review().is_some() || copy.as_ref().is_some_and(|b| b.check_timing);
        let label = if finished
            && (failed_wav || failed_backup || check_audio || status.movie_error().is_some())
        {
            "CHECK FILES"
        } else if finished && (status.error().is_some() || status.frames == 0) {
            "INTERRUPTED"
        } else if finished && take {
            "SAVED"
        } else if self.stopping() {
            "SAVING"
        } else if status.preview == 0 {
            "OPENING"
        } else if stale {
            "INPUT STALE"
        } else if failed_wav && failed_backup {
            "BOTH WAVS FAILED"
        } else if failed_wav && copy.is_some() {
            "MAIN WAV FAILED"
        } else if failed_wav {
            "WAV FAILED"
        } else if failed_backup {
            "BACKUP FAILED"
        } else if status.movie_error().is_some() {
            "LOCAL VIDEO OFF"
        } else if self.can_mark() {
            "RECORDING"
        } else if take {
            "STARTING"
        } else {
            "PREVIEW"
        };
        ui.horizontal(|ui| {
            tag(
                ui,
                label,
                if failed_wav
                    || check_audio
                    || failed_backup
                    || status.movie_error().is_some()
                    || status.error().is_some()
                    || stale && !finished
                {
                    GOLD
                } else {
                    TEAL
                },
            );
            if take {
                ui.monospace(clock(status.milliseconds.max(0) as u64));
            }
        });
        ui.add_space(4.);
        ui.add(Label::new(RichText::new(self.source_name()).size(17.).strong()).truncate())
            .on_hover_text(self.source_name());
        ui.add(
            Label::new(RichText::new(self.audio_name()).color(
                if self.video.is_some() && self.sound.is_none() {
                    GOLD
                } else {
                    DIM
                },
            ))
            .truncate(),
        )
        .on_hover_text(self.audio_name());
        if !finished && status.has_audio() && status.preview > 0 {
            self.meters(ui);
            self.switcher(ui);
        }
        if finished && status.has_audio() {
            self.held_peaks(ui);
        }
        if status.has_audio() && status.preview > 0 {
            self.audio_mix
                .summary(ui, self.session.as_ref().unwrap(), finished);
        }
        if let Some(master) = self.session.as_ref().and_then(Session::master_status) {
            match master {
                MasterStatus::Writing | MasterStatus::Saved(_) => {}
                MasterStatus::CheckTiming(_) => {
                    ui.colored_label(
                        GOLD,
                        "WAV saved · check for gaps or drift against the video.",
                    );
                }
                MasterStatus::Failed(e) => {
                    if let Some(b) = &copy
                        && !failed_backup
                    {
                        let detail = if b.check_timing && b.saved() {
                            "Main WAV incomplete. Check backup timing before use."
                        } else if b.saved() {
                            "Main WAV incomplete. Backup saved."
                        } else {
                            "Main WAV incomplete. Watch the backup indicator."
                        };
                        ui.colored_label(GOLD, detail).on_hover_text(e);
                    } else {
                        ui.colored_label(GOLD, e);
                    }
                }
            }
        } else if !take && status.has_audio() {
            #[cfg(target_os = "macos")]
            ui.colored_label(DIM, "Includes 24-bit WAV · 1 GB/hour extra");
            #[cfg(not(target_os = "macos"))]
            ui.colored_label(DIM, "Includes a separate 24-bit WAV");
            if !finished {
                self.backup.choose(ui);
            }
        }
        if let Some(b) = &copy {
            if failed_backup {
                let detail = if failed_wav {
                    "Both WAVs incomplete. Check the movie and receiver."
                } else {
                    "Backup WAV incomplete. Check the main WAV."
                };
                ui.colored_label(GOLD, detail);
            }
            if finished && b.saved() && b.check_timing {
                ui.colored_label(
                    GOLD,
                    "Backup WAV saved. Check its timing report and listen through the take.",
                );
            }
            if finished
                && ui
                    .button("Copy backup folder path")
                    .on_hover_text(b.directory.display().to_string())
                    .clicked()
            {
                ui.ctx().copy_text(b.directory.display().to_string());
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if !finished && let Some(e) = status.video_error {
                ui.colored_label(GOLD, e);
                if self.main_running() {
                    ui.strong("WAV recording continues");
                }
            }
            if status.milliseconds >= 1500
                && status.video_error.is_none()
                && status.movie_error().is_none()
            {
                let gb = status.video_bytes as f64 * 0.0036 / status.milliseconds as f64;
                ui.colored_label(DIM, format!("MKV · about {gb:.1} GB/hour so far"));
            }
        }
        ui.separator();
        if take
            && status.has_audio()
            && let Some(session) = self.session.as_ref()
        {
            let measurement = session.measurements();
            if measurement.true_peak_dbtp.is_some() {
                let colour = if measurement.mono_warning
                    || measurement.true_peak_dbtp.is_some_and(|v| v >= 0.)
                {
                    GOLD
                } else {
                    DIM
                };
                ui.colored_label(colour, audio::loudness(measurement))
                   .on_hover_text("WAV estimates · momentary, short-term, integrated loudness and maximum true peak");
            }
        }
        self.stream_info(ui);
        if self.session.as_ref().is_some_and(Session::cue_error) {
            ui.colored_label(
                GOLD,
                "Cue log incomplete. Keep a separate note of act changes.",
            );
        }
        if take && let Some(e) = self.message {
            ui.colored_label(GOLD, e);
        }
        if finished {
            if let Some(e) = status.error().filter(|&e| Some(e) != status.movie_error()) {
                ui.colored_label(GOLD, e);
            }
            if let Some(dir) = self.session.as_ref().and_then(Session::folder) {
                ui.add(Label::new(dir.display().to_string()).truncate())
                    .on_hover_text(dir.display().to_string());
                #[cfg(target_os = "macos")]
                if ui.button("Show in Finder").clicked()
                    && std::process::Command::new("/usr/bin/open")
                        .arg(dir)
                        .status()
                        .is_err()
                {
                    self.message = Some("Could not open the folder.");
                }
                #[cfg(not(target_os = "macos"))]
                if ui.button("Copy folder path").clicked() {
                    ui.ctx().copy_text(dir.display().to_string());
                }
                if dir.join("Cues.jsonl").is_file()
                    && ui.button("Export chapters…").clicked()
                    && let Some(dest) = rfd::FileDialog::new()
                        .set_title("Choose a new folder name for chapter exports")
                        .set_file_name("Chapters")
                        .save_file()
                {
                    match studio_video::chapters::export_take_chapters(dir, &dest) {
                        Ok(summary) => {
                            self.chapter_note = Some((
                                format!("Exported {} cues and chapters.", summary.cues),
                                TEAL,
                            ));
                        }
                        Err(err) => {
                            self.chapter_note = Some((err.to_owned(), GOLD));
                        }
                    }
                }
                if let Some((note, colour)) = &self.chapter_note {
                    ui.colored_label(*colour, note);
                }
            }
            if ui.button("New take").clicked() {
                self.reset();
                return;
            }
        } else if !take {
            let audio = self.session.as_ref().unwrap().mix_status();
            let ready = self.camera_ready()
                && self.frame.is_some()
                && !stale
                && soundcheck::programme_ready(status.has_audio(), audio);
            #[cfg(target_os = "macos")]
            let (record, issue) = ("Record MP4…", None::<&str>);
            #[cfg(not(target_os = "macos"))]
            let (record, issue) = ("Record MKV…", status.stream_issue());
            #[cfg(not(target_os = "macos"))]
            let ready = ready && status.ready();
            if primary(ui, record, ready).clicked() {
                self.choose_folder(false);
            }
            #[cfg(not(target_os = "macos"))]
            ui.colored_label(DIM, "MKV · uses hardware H.264/HEVC when available.");
            if let Some(reason) = issue {
                ui.colored_label(GOLD, reason);
            }
            let can_stream = ready && issue.is_none();
            if ui
                .add_enabled(can_stream, Button::new("Rehearse stream…"))
                .clicked()
            {
                self.choose_folder(true);
            }
            ui.colored_label(DIM, "Private · saves both copies here.");
            if ui
                .add_enabled(can_stream, Button::new("Stream to server…"))
                .clicked()
            {
                self.server = Some(ServerForm::for_record_config(self.record_config));
            }
            ui.add_space(4.);
            if self.record_config.av_sync_offset_ms != 0 {
                ui.colored_label(
                    TEAL,
                    format!(
                        "A/V sync offset · {:+} ms",
                        self.record_config.av_sync_offset_ms
                    ),
                );
            }
            let calibrating = self.calibrator.is_some();
            if ui
                .button(if calibrating {
                    "Stop calibration"
                } else {
                    "Calibrate A/V sync"
                })
                .clicked()
            {
                if calibrating {
                    self.calibrator = None;
                } else {
                    self.calibrator = Some(studio_video::sync_cal::SyncCalibrator::new());
                    self.calibrator_started = Instant::now();
                }
            }
            if let Some(cal) = &self.calibrator {
                if let Some(ms) = cal.measured_offset_ms() {
                    ui.colored_label(
                        TEAL,
                        format!("Measured {:+} ms ({} pairs)", ms, cal.sample_count()),
                    );
                    if ui.button(format!("Apply {:+} ms", ms)).clicked() {
                        self.record_config.av_sync_offset_ms = ms;
                        self.calibrator = None;
                    }
                } else {
                    ui.colored_label(
                        DIM,
                        format!(
                            "Listening for flash + pulse… ({}/{})",
                            cal.sample_count(),
                            studio_video::sync_cal::SyncCalibrator::REQUIRED_SAMPLES
                        ),
                    );
                }
            }
            ui.add_space(4.);
            self.bundle_export_button(ui);
            ui.separator();
            if ui.button("Change inputs").clicked() {
                if self.protected_mix() {
                    self.discard = Some(Discard::ChangeInputs);
                } else {
                    self.reset();
                }
                return;
            }
        }
        if status.movie_skipped > 0 {
            ui.colored_label(
                GOLD,
                format!("Local frames skipped · {}", status.movie_skipped),
            );
        }
        if status.stream_skipped > 0 {
            ui.colored_label(
                GOLD,
                format!("Stream frames skipped · {}", status.stream_skipped),
            );
        }
        if status.dropped > 0 {
            ui.colored_label(GOLD, format!("{} camera frames dropped", status.dropped));
        }
        if take {
            ui.separator();
            ui.strong("Take cues");
            if self.can_mark() {
                if !self.cards.on_card() {
                    self.titles.controls(ui, self.session.as_ref().unwrap());
                }
                self.remote.controls(ui);
                if self.marks.is_empty() {
                    ui.label(
                        RichText::new(
                            "Shortcuts: M mark · H phones mute · 1–3 cards A–C · 0 camera",
                        )
                        .color(DIM),
                    );
                }
            }
            ScrollArea::vertical().id_salt("movie-cues").show(ui, |ui| {
                for (ms, title) in self.marks.iter().rev() {
                    ui.horizontal(|ui| {
                        ui.colored_label(TEAL, RichText::new(clock(*ms)).monospace());
                        ui.add(Label::new(title).truncate()).on_hover_text(title);
                    });
                }
            });
        }
    }

    fn take_actions(&mut self, ui: &mut Ui) {
        ui.separator();
        ui.add_enabled_ui(self.can_mark(), |ui| {
            ui.horizontal(|ui| {
                let entry = ui
                    .add(
                        TextEdit::singleline(&mut self.cue)
                            .desired_width(ui.available_width() - 88.)
                            .hint_text("Act or cue name")
                            .char_limit(128),
                    )
                    .spoken("Act or cue name");
                let submit = ui.is_enabled()
                    && entry.lost_focus()
                    && ui.input(|i| i.key_pressed(Key::Enter));
                if ui.button("Mark   M").clicked() || submit {
                    self.mark();
                }
            });
        });
        if ui
            .add_enabled(!self.stopping(), Button::new("Stop recording…"))
            .clicked()
        {
            self.confirm = true;
        }
    }

    fn protected_mix(&self) -> bool {
        !self.has_take()
            && !self.status.finished()
            && (self.audio_mix.open() || custom_programme(self.programme()))
    }

    pub fn has_preview_work(&self) -> bool {
        self.protected_mix() || self.cards.has_work()
    }

    #[cfg(test)]
    fn update(&mut self, ctx: &Context) -> bool {
        self.show(ctx, false)
    }

    // True returns to the rehearsal desk. Never discard a writing session.
    pub fn show(&mut self, ctx: &Context, covered: bool) -> bool {
        let close = ctx.input(|i| i.viewport().close_requested());
        // A worker can finish during refresh, after the outer window has
        // deferred this close to us. Never let that event bypass both guards.
        let busy_close = close && self.busy();
        if busy_close {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        self.refresh(ctx);
        if self.demo_mix
            && let Some(mix) = self.session.as_ref().and_then(|s| s.mix_status().mix)
        {
            self.audio_mix.demo(mix);
            self.demo_mix = false;
        }
        let camera_ready = self.camera_ready();
        self.note_incidents();
        if busy_close {
            self.confirm = self.busy() && self.has_take() && !self.stopping();
        }
        self.poll_remote();
        let blocked = covered || close || self.confirm || self.discard.is_some();
        let shortcuts_ready = !blocked
            && !self.cards.open
            && !self.audio_mix.open()
            && self.gig.is_none()
            && self.server.is_none()
            && !ctx.wants_keyboard_input();
        if shortcuts_ready {
            if single_key_press(ctx, Key::M) {
                self.mark();
            }
            if single_key_press(ctx, Key::H) {
                let _ = self.audio_mix.toggle_headphone_mute();
            }
            if self.can_mark() {
                for (idx, key) in [(0usize, Key::Num1), (1, Key::Num2), (2, Key::Num3)] {
                    if single_key_press(ctx, key) && self.cards.slot_prepared(idx) {
                        self.cut_picture(Some(idx));
                    }
                }
                if single_key_press(ctx, Key::Num0) && self.cards.on_card() {
                    self.cut_picture(None);
                }
            }
        }
        let mut leave = false;
        let band = Frame::NONE
            .fill(PANEL)
            .inner_margin(Margin::symmetric(15, 0));
        TopBottomPanel::top("camera-top")
            .exact_height(56.)
            .frame(band)
            .show(ctx, |ui| {
                if blocked {
                    ui.disable();
                }
                ui.horizontal_centered(|ui| {
                    logo(ui);
                    ui.label(RichText::new("Sapflow Studio").size(20.).strong());
                    tag(ui, &self.mode.name().to_uppercase(), BLUE);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        leave = ui
                            .add_enabled(!self.busy(), Button::new("Back to desk"))
                            .clicked();
                        if self.session.is_some()
                            && !self.has_take()
                            && !self.status.finished()
                            && ui
                                .add_enabled(
                                    camera_ready && self.frame.is_some(),
                                    Button::new("Gig check…"),
                                )
                                .clicked()
                        {
                            self.gig = Some(gig::Gig::default());
                        }
                        self.cards_header(ui);
                    });
                });
            });
        TopBottomPanel::bottom("camera-bottom")
            .exact_height(35.)
            .frame(band)
            .show(ctx, |ui| {
                if blocked {
                    ui.disable();
                }
                ui.horizontal_centered(|ui| {
                    if let Some(e) = self.message.filter(|_| !self.has_take()) {
                        ui.colored_label(GOLD, e);
                    } else if let Some(ms) = self.recovered_ms {
                        ui.colored_label(
                            TEAL,
                            format!(
                                "Saved {:.2} seconds to a new copy. Check the end before using it.",
                                ms as f64 / 1000.
                            ),
                        );
                    } else {
                        if self.has_take()
                            && let Some(format) = self.status.audio_format()
                        {
                            let ms = self.health.wav_ms(format);
                            let stalled = self.health.stalled() && !self.stopping();
                            if !self.status.finished()
                                && let Some(s) = &self.session
                                && (s.drive().overflow
                                    || !stalled && s.master_status() == Some(MasterStatus::Writing))
                                && alerts::drive(ui, s.drive())
                            {
                                return;
                            }
                            if self.health.banner.show(
                                ui,
                                self.health.alerts,
                                ms,
                                stalled,
                                self.status.finished(),
                            ) {
                                return;
                            }
                        }
                        if self.status.movie_error().is_some() {
                            ui.colored_label(
                                DIM,
                                format!("Local video   ·   {} frames", self.status.frames),
                            );
                            ui.separator();
                            ui.label("Cues follow the take clock.");
                            return;
                        }
                        #[cfg(target_os = "macos")]
                        {
                            let (w, h) = self.profile.dimensions();
                            let fps = if self.profile.fps_den == 1 {
                                format!("{}", self.profile.fps_num)
                            } else {
                                format!("{:.2}", self.profile.fps())
                            };
                            let container = if self.record_config.codec.is_prores() {
                                "MOV"
                            } else {
                                "MP4"
                            };
                            ui.colored_label(
                                DIM,
                                format!(
                                    "Local {container} · {} · {w} × {h} · {fps} fps",
                                    self.record_config.codec.name()
                                ),
                            );
                            if self.record_config.stream_profile.dimensions() != (w, h) {
                                let (sw, sh) = self.record_config.stream_profile.dimensions();
                                ui.colored_label(DIM, format!("Stream scaled · {sw} × {sh}"));
                            }
                            if self.status.hardware() && !self.record_config.codec.is_prores() {
                                ui.colored_label(
                                    TEAL,
                                    if matches!(
                                        self.record_config.codec,
                                        studio_video::ArchiveCodec::Hevc
                                            | studio_video::ArchiveCodec::Hevc10
                                    ) {
                                        "Hardware HEVC"
                                    } else {
                                        "Hardware H.264"
                                    },
                                );
                            }
                            if self.status.has_audio() {
                                ui.colored_label(DIM, "Stereo · 48 kHz · AAC 320 kb/s target");
                            }
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let (w, h) = self.profile.dimensions();
                            let fps = if self.profile.fps_den == 1 {
                                format!("{}", self.profile.fps_num)
                            } else {
                                format!("{:.2}", self.profile.fps())
                            };
                            ui.colored_label(
                                DIM,
                                format!(
                                    "Local MKV · {} · {w} × {h} · {fps} fps",
                                    self.record_config.codec.name()
                                ),
                            );
                            if self.record_config.stream_profile.dimensions() != (w, h) {
                                let (sw, sh) = self.record_config.stream_profile.dimensions();
                                ui.colored_label(DIM, format!("Stream scaled · {sw} × {sh}"));
                            }
                            if self.status.hardware() {
                                ui.colored_label(
                                    TEAL,
                                    if matches!(
                                        self.record_config.codec,
                                        studio_video::ArchiveCodec::Hevc
                                            | studio_video::ArchiveCodec::Hevc10
                                    ) {
                                        "Hardware HEVC"
                                    } else {
                                        "Hardware H.264"
                                    },
                                );
                            }
                            if let Some(f) = self.status.format {
                                let channels = if f.channels == 1 { "Mono" } else { "Stereo" };
                                ui.colored_label(
                                    DIM,
                                    format!("{channels} · {} Hz · 24-bit PCM", f.rate),
                                );
                                if self.status.stream_issue().is_none() {
                                    ui.colored_label(
                                        DIM,
                                        if f.channels == 1 {
                                            "Stream · mono on both channels · AAC 320 kb/s target"
                                        } else {
                                            "Stream · stereo · AAC 320 kb/s target"
                                        },
                                    );
                                }
                            }
                        }
                        if self.status.frames > 0 {
                            ui.monospace(format!("{} frames", self.status.frames));
                        }
                    }
                });
            });
        SidePanel::right("camera-right")
            .exact_width(295.)
            .resizable(false)
            .frame(Frame::NONE.fill(PANEL).inner_margin(15))
            .show(ctx, |ui| {
                if blocked {
                    ui.disable();
                }
                if ui.ctx().content_rect().height() < 640. {
                    ui.spacing_mut().item_spacing.y = 4.;
                }
                // Opening a title or adding a warning must never push Stop
                // or the current cue field below the scrollable panel.
                let live = self.has_take() && !self.status.finished();
                let mut height = ui.available_height();
                if live {
                    ui.spacing_mut().scroll = style::ScrollStyle {
                        foreground_color: true,
                        ..style::ScrollStyle::solid()
                    };
                    let spacing = ui.spacing();
                    height -= 2. * spacing.interact_size.y + 3. * spacing.item_spacing.y + 6.;
                }
                ScrollArea::vertical()
                    .id_salt("camera-controls")
                    .max_height(height)
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.controls(ui));
                if live {
                    self.take_actions(ui);
                }
            });
        CentralPanel::default()
            .frame(Frame::NONE.fill(INK).inner_margin(15))
            .show(ctx, |ui| {
                let mut area = ui.available_rect_before_wrap();
                if self.session.is_some() && (self.status.preview > 0 || self.has_take()) {
                    let top = area.bottom() - if self.has_take() { 148. } else { 118. };
                    let panel = Rect::from_min_max(pos2(area.left(), top), area.right_bottom());
                    ui.scope_builder(UiBuilder::new().max_rect(panel), |ui| {
                        if blocked {
                            ui.disable();
                        }
                        self.check_panel(ui);
                    });
                    area.max.y = top - 10.;
                }
                let width = area.width().min(area.height() * 16. / 9.);
                let screen = Rect::from_center_size(area.center(), vec2(width, width * 9. / 16.));
                #[cfg(target_os = "macos")]
                let checking = self.playback.is_some();
                #[cfg(not(target_os = "macos"))]
                let checking = false;
                let label = if self.recovery.is_some() {
                    "Saving a new copy…"
                } else if self.status.movie_error().is_some() {
                    "Local video incomplete"
                } else if self.status.error().is_some() {
                    "Check the selected inputs"
                } else if checking {
                    "Checking stream copy…"
                } else if self.status.finished() && self.audio_review().is_some() {
                    "Check take audio"
                } else if self.status.finished() {
                    "Take finished"
                } else if self.session.is_some() {
                    "Opening preview…"
                } else {
                    self.mode.guidance()
                };
                picture(ui, self.frame.as_ref(), label, DIM, screen);
                if self.cards.on_card() {
                    let pos = screen.left_top() + vec2(9., 9.);
                    ui.painter()
                        .rect_filled(Rect::from_min_size(pos, vec2(158., 24.)), 3., INK);
                    ui.painter().text(
                        pos + vec2(8., 12.),
                        Align2::LEFT_CENTER,
                        "CAMERA PREVIEW",
                        FontId::monospace(14.),
                        GOLD,
                    );
                }
                if self.status.finished() && self.frame.is_some() {
                    ui.painter().text(
                        screen.left_top() - vec2(0., 7.),
                        Align2::LEFT_BOTTOM,
                        "Stream copy   ·   First frame",
                        FontId::proportional(14.),
                        DIM,
                    );
                }
                ui.painter()
                    .rect_stroke(screen, 4, Stroke::new(1., EDGE), StrokeKind::Inside);
            });
        // An outer exit confirmation owns Escape and all backdrop clicks.
        // Keep the underlying draft and its transient credentials intact.
        if covered || (close && !self.confirm) {
            return false;
        }
        if leave && self.has_preview_work() {
            self.discard = Some(Discard::Leave);
        }
        if let Some(action) = self.discard {
            if self.busy() {
                self.discard = None;
                return false;
            }
            let mut accept = false;
            let mut cancel = false;
            let modal = Modal::new(Id::new("discard-preview")).show(ctx, |ui| {
                ui.set_width(360.);
                if action == Discard::Leave {
                    ui.heading("Return to the desk?");
                    ui.label("Any preview mix changes, private pre-roll and local programme cards will be lost.");
                } else {
                    ui.heading("Change inputs?");
                    ui.label("This resets the programme mix and discards private pre-roll. Programme cards stay on this desk.");
                }
                ui.horizontal(|ui| {
                    cancel = primary(ui, "Keep preview", true).clicked();
                    accept = ui.button(if action == Discard::Leave { "Discard and return" } else { "Discard and change" }).clicked();
                });
            });
            if accept || cancel || modal.should_close() {
                self.discard = None;
            }
            if accept && action == Discard::ChangeInputs {
                self.reset();
            }
            return accept && action == Discard::Leave;
        }
        if self.offer_check
            && !self.cards.open
            && !self.audio_mix.open()
            && self.session.is_some()
            && self.frame.is_some()
            && !self.has_take()
            && !self.status.finished()
            && self.gig.is_none()
            && self.server.is_none()
            && (!self.status.has_audio() || self.status.soundcheck.frames >= 48000)
        {
            self.offer_check = false;
            match self.mode {
                Mode::Gig => self.gig = Some(gig::Gig::default()),
                Mode::Broadcast => {
                    self.server = Some(ServerForm::for_record_config(self.record_config))
                }
                Mode::Camera => (),
            }
        }
        if !self.confirm {
            if self.cards.open {
                self.cards_dialog(ctx);
            } else if self.audio_mix.open() {
                self.mix_dialog(ctx);
            } else if self.gig.is_some() {
                self.gig_dialog(ctx);
            } else {
                self.server_dialog(ctx);
            }
        } else {
            let modal = Modal::new(Id::new("finish-movie")).show(ctx, |ui| {
                ui.set_width(340.);
                ui.heading("Finish recording?");
                let sending = self.session.as_ref().is_some_and(|s| {
                    [s.stream_status(), s.secondary_status()]
                        .into_iter()
                        .flatten()
                        .any(|state| !state.finished())
                });
                if sending {
                    ui.label("End the stream, save the recording and close the inputs.");
                } else {
                    ui.label("Finish saving the take and close the selected inputs.");
                }
                ui.horizontal(|ui| {
                    if primary(ui, "Stop and save", true).clicked() {
                        self.confirm = false;
                        self.session.as_mut().unwrap().stop();
                    }
                    if ui.button("Keep recording").clicked() {
                        self.confirm = false;
                    }
                });
            });
            if modal.should_close() {
                self.confirm = false;
            }
        }
        leave && !self.busy()
    }
}

pub(crate) fn single_key_press(ctx: &Context, key: Key) -> bool {
    ctx.input(|i| {
        i.key_pressed(key)
            && i.modifiers.is_none()
            && i.num_presses(key) == 1
            && !i.events.iter().any(|e| {
                matches!(
                    e,
                    Event::Key {
                        key: ev_key,
                        repeat: true,
                        ..
                    } if *ev_key == key
                )
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_mix_or_configuration_without_frames_needs_confirmation() {
        use studio_audio::{
            ChannelRoute, PreRoll,
            programme::{Mix, Status as MixStatus},
        };
        let initial = Mix::new(4).unwrap();
        let mut status = MixStatus {
            input_channels: 4,
            mix: Some(initial),
            ..Default::default()
        };
        assert!(!custom_programme(status));
        status.pending = true;
        assert!(custom_programme(status));
        status.pending = false;
        status.mix.as_mut().unwrap().preroll = PreRoll::Seconds15;
        assert!(custom_programme(status));
        status.mix = Some(initial);
        status.mix.as_mut().unwrap().tracks.dry[0] = 3;
        assert!(custom_programme(status));
        status.mix = Some(initial);
        status.mix.as_mut().unwrap().route = ChannelRoute::Mono(4);
        assert!(custom_programme(status));
    }

    #[test]
    fn close_blocks_same_frame_controls_but_preview_and_busy_workers_survive() {
        use eframe::App;
        let ctx = Context::default();
        let mut app = Studio::new(&ctx);
        app.dialog = None;
        app.dirty = true;
        app.camera = Some(Camera::new(true));
        let step = |app: &mut Studio, events, close| {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(930., 580.))),
                events,
                ..Default::default()
            };
            if close {
                input
                    .viewports
                    .get_mut(&ViewportId::ROOT)
                    .unwrap()
                    .events
                    .push(ViewportEvent::Close);
            }
            ctx.run(input, |ctx| {
                app.update(ctx, &mut eframe::Frame::_new_kittest())
            })
        };
        let click = |app: &mut Studio, name: &str, close| {
            for _ in 0..3 {
                step(app, vec![], false);
            }
            let output = step(app, vec![], false);
            let pos = output
                .shapes
                .iter()
                .find_map(|shape| {
                    let Shape::Text(text) = &shape.shape else {
                        return None;
                    };
                    (text.galley.text() == name)
                        .then(|| Rect::from_min_size(text.pos, text.galley.size()).center())
                })
                .unwrap_or_else(|| panic!("Missing {name}"));
            let press = |pressed| {
                vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ]
            };
            step(app, press(true), false);
            step(app, press(false), close)
        };
        let deadline = Instant::now() + Duration::from_secs(8);
        while !app.camera.as_ref().unwrap().demo_ready() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(15));
            step(&mut app, vec![], false);
        }
        let out = click(&mut app, "Gig check…", true);
        assert!(
            out.viewport_output[&ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::CancelClose)
        );
        assert!(matches!(app.dialog, Some(Dialog::Exit)));
        assert!(app.camera.as_ref().unwrap().gig.is_none());
        let first = app.camera.as_ref().unwrap().status.preview;
        while app.camera.as_ref().unwrap().status.preview == first {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(15));
            step(&mut app, vec![], false);
        }
        // Simulate a busy job appearing after the dialog opened.
        let camera = app.camera.as_mut().unwrap();
        camera.reset();
        let (tx, rx) = std::sync::mpsc::channel();
        camera.recovery = Some(std::thread::spawn(move || rx.recv().unwrap()));
        let out = click(&mut app, "Discard and exit", false);
        assert!(
            out.viewport_output[&ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::CancelClose)
        );
        assert!(!app.closing && app.dialog.is_none() && app.camera.as_ref().unwrap().busy());
        tx.send(Ok(1000)).unwrap();
        // A close coinciding with the final refresh is still cancelled.
        let camera = app.camera.as_mut().unwrap();
        while !camera.recovery.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        close(&ctx, camera);
        assert!(!camera.busy() && camera.recovered_ms == Some(1000));
    }

    #[test]
    fn switches_block_record_before_and_during_holding_and_invalidate_old_rehearsals() {
        let mut desk = Camera::new(true);
        for (holding_switch, pending, changed, ready) in [
            (false, true, false, false),
            (true, false, false, false),
            (false, false, true, true),
            (false, false, false, true),
        ] {
            desk.health.rehearsal = Some(studio_audio::Format {
                rate: 48000,
                channels: 2,
            });
            assert_eq!(desk.switch_ready(holding_switch, pending, changed), ready);
            assert_eq!(desk.health.rehearsal.is_some(), ready && !changed);
        }
    }

    fn frame(ctx: &Context, desk: &mut Camera, input: RawInput) -> FullOutput {
        ctx.run(input, |ctx| assert!(!desk.update(ctx)))
    }

    fn close(ctx: &Context, desk: &mut Camera) {
        let mut input = RawInput::default();
        input
            .viewports
            .get_mut(&ViewportId::ROOT)
            .unwrap()
            .events
            .push(ViewportEvent::Close);
        let out = frame(ctx, desk, input);
        assert!(
            out.viewport_output[&ViewportId::ROOT]
                .commands
                .contains(&ViewportCommand::CancelClose)
        );
    }

    #[test]
    fn recovery_blocks_close_without_offering_to_stop_a_take() {
        let ctx = Context::default();
        let mut desk = Camera::new(true);
        desk.reset();
        let (tx, rx) = std::sync::mpsc::channel();
        desk.recovery = Some(std::thread::spawn(move || rx.recv().unwrap()));
        close(&ctx, &mut desk);
        assert!(desk.busy() && !desk.confirm);
        tx.send(Ok(4000)).unwrap();
        let end = Instant::now() + Duration::from_secs(3);
        while desk.busy() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(10));
            frame(&ctx, &mut desk, RawInput::default());
        }
        assert_eq!(desk.recovered_ms, Some(4000));
    }

    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "requires a hardware H.264 encoder on macOS"
    )]
    fn movie_shortcut_and_close_guard() {
        let ctx = Context::default();
        let mut desk = Camera::new(true);
        let end = Instant::now() + Duration::from_secs(15);
        let wait = |desk: &mut Camera, ready: fn(&Camera) -> bool| {
            while !ready(desk) {
                assert!(
                    Instant::now() < end && desk.status.error().is_none(),
                    "{:?}",
                    desk.status
                );
                std::thread::sleep(Duration::from_millis(25));
                frame(&ctx, desk, RawInput::default());
            }
        };
        wait(&mut desk, |d| d.frame.is_some());
        assert!(!desk.busy() && !desk.can_mark());
        desk.session
            .as_mut()
            .unwrap()
            .record(&std::env::temp_dir())
            .unwrap();
        wait(&mut desk, |d| d.can_mark() && d.status.milliseconds > 150);
        desk.cue = "First act".into();
        frame(
            &ctx,
            &mut desk,
            RawInput {
                events: vec![Event::Key {
                    key: Key::M,
                    physical_key: Some(Key::M),
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                }],
                ..Default::default()
            },
        );
        close(&ctx, &mut desk);
        assert!(desk.confirm && desk.busy());
        desk.confirm = false;
        desk.session.as_mut().unwrap().stop();
        assert!(!desk.can_mark());
        wait(&mut desk, |d| d.status.finished());
        assert!(!desk.busy());
        #[cfg(target_os = "macos")]
        assert!(desk.status.hardware());
        assert_eq!(desk.status.error(), None);
        let Some(MasterStatus::Saved(samples)) = desk.session.as_ref().unwrap().master_status()
        else {
            panic!("missing WAV")
        };
        #[cfg(target_os = "macos")]
        assert_eq!(samples, desk.status.frames as u64 * 1600);
        #[cfg(not(target_os = "macos"))]
        assert!(samples > 7200);
        let dir = desk.session.as_ref().unwrap().folder().unwrap().to_owned();
        let cues = std::fs::read_to_string(dir.join("Cues.jsonl")).unwrap();
        let bytes = std::fs::metadata(dir.join(if cfg!(target_os = "macos") {
            "Video-001.mp4"
        } else {
            "Video-001.mkv"
        }))
        .unwrap()
        .len();
        assert_eq!(
            std::fs::metadata(dir.join("Audio-001.wav")).unwrap().len(),
            60 + samples * 6
        );
        desk.reset();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(bytes > 1000 && cues.contains("First act"));
        assert_eq!(cues.lines().count(), 1);
    }

    #[test]
    fn selecting_a_folder_alone_does_not_publish_or_record() {
        let ctx = Context::default();
        let mut desk = Camera::new(true);
        desk.server = Some(ServerForm {
            address: "rtmps://example.invalid/live".into(),
            key: "synthetic".into(),
            ..Default::default()
        });
        desk.gig = Some(gig::Gig::for_folder(std::env::temp_dir(), None, None));
        let end = Instant::now() + Duration::from_secs(4);
        while desk.frame.is_none() {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(20));
            frame(&ctx, &mut desk, RawInput::default());
        }
        assert!(desk.server.is_some() && !desk.busy() && !desk.has_take());
        assert!(desk.session.unwrap().stream_status().is_none());
    }

    #[test]
    fn cancelling_server_setup_forgets_key_and_creates_no_take() {
        let ctx = Context::default();
        let mut desk = Camera::new(true);
        let form = ServerForm {
            local: true,
            key: "example".into(),
            ..Default::default()
        };
        assert!(form.target().is_ok());
        desk.server = Some(form);
        frame(&ctx, &mut desk, RawInput::default());
        frame(
            &ctx,
            &mut desk,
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
        assert!(desk.server.is_none());
        assert!(!desk.busy() && !desk.has_take());
        assert!(desk.session.unwrap().stream_status().is_none());
    }

    #[test]
    #[cfg(target_os = "macos")]
    #[ignore = "requires a hardware H.264 encoder on macOS"]
    fn private_rehearsal_shows_received_frame_after_stop() {
        use crate::accesskit_tests::{MIN_VIEWPORT, button, field, within};

        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        ctx.enable_accesskit();
        let mut desk = Camera::new(true);
        desk.demo_long = true;
        let end = Instant::now() + Duration::from_secs(14);
        let wait = |desk: &mut Camera, ready: fn(&Camera) -> bool| {
            while !ready(desk) {
                assert!(Instant::now() < end && desk.status.error().is_none());
                std::thread::sleep(Duration::from_millis(25));
                frame(&ctx, desk, RawInput::default());
            }
        };
        wait(&mut desk, |d| d.frame.is_some());
        desk.session
            .as_mut()
            .unwrap()
            .stream_and_record(&std::env::temp_dir(), Stream::Rehearsal)
            .unwrap();
        let dir = desk.session.as_ref().unwrap().folder().unwrap().to_owned();
        wait(&mut desk, |d| d.status.milliseconds >= 3200);
        assert!(desk.health.wav_running());
        assert!(!desk.rehearsed());
        let screen = Rect::from_min_size(Pos2::ZERO, MIN_VIEWPORT);
        ctx.style_mut(|style| style.animation_time = 0.);
        let paint = |desk: &mut Camera, events| {
            frame(
                &ctx,
                desk,
                RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
            )
        };
        desk.cue = "Encore".into();
        let click = |desk: &mut Camera, label: &str| {
            paint(desk, vec![]);
            let pos = paint(desk, vec![])
                .shapes
                .into_iter()
                .find_map(|shape| {
                    let Shape::Text(text) = shape.shape else {
                        return None;
                    };
                    let bounds = text.visual_bounding_rect();
                    (text.galley.text() == label
                        && screen.intersect(shape.clip_rect).contains_rect(bounds))
                    .then(|| bounds.center())
                })
                .unwrap_or_else(|| panic!("Missing or clipped {label}"));
            for pressed in [true, false] {
                paint(
                    desk,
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
        };
        click(&mut desk, "Programme title…");
        paint(&mut desk, vec![]);
        let live = paint(&mut desk, vec![]);
        click(&mut desk, "Mark   M");
        assert_eq!(desk.marks.last().unwrap().1, "Encore");
        click(&mut desk, "Stop recording…");
        assert!(desk.confirm && !desk.stopping());
        let received = desk.session.as_ref().unwrap().stream_status();
        click(&mut desk, "Stop and save");
        wait(&mut desk, |d| d.status.finished() && d.playback.is_none());
        let status = desk.session.as_ref().unwrap().stream_status();
        std::fs::remove_dir_all(dir).unwrap();
        let tree = live.platform_output.accesskit_update.unwrap();
        field(&tree, "Artist or speaker", "");
        field(&tree, "Act or cue name", "Encore");
        for label in ["Stop recording…", "Mark   M"] {
            within(button(&tree, label, true), MIN_VIEWPORT, label);
        }
        assert!(matches!(received, Some(StreamStatus::Receiving(_))));
        assert!(matches!(status, Some(StreamStatus::Saved(_))));
        assert!(desk.frame.is_some() && !desk.busy());
        assert_eq!(desk.playback_note.unwrap().1, TEAL);
        desk.reset();
        assert!(desk.frame.is_none() && desk.playback_note.is_none());
        desk.start();
        wait(&mut desk, |d| d.status.soundcheck.frames > 16000);
        assert!(desk.rehearsed());
        desk.health.rehearsal.as_mut().unwrap().rate = 44100;
        assert!(!desk.rehearsed());
    }

    #[test]
    fn check_again_resets_preview_without_starting_a_take() {
        let ctx = Context::default();
        let mut desk = Camera::new(true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(930., 580.));
        let render = |desk: &mut Camera, events| {
            frame(
                &ctx,
                desk,
                RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
            )
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let button = loop {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
            let out = render(&mut desk, vec![]);
            if desk.status.soundcheck.frames > 48000 {
                let mut button = None;
                for shape in out.shapes {
                    if let epaint::Shape::Text(text) = shape.shape {
                        let label = text.galley.text();
                        if ["Check again", "SOUNDCHECK", "24-bit WAV", "Untested"].contains(&label)
                        {
                            let bounds = Rect::from_min_size(text.pos, text.galley.size());
                            assert!(
                                screen.contains_rect(bounds)
                                    && shape.clip_rect.contains_rect(bounds),
                                "{label}: {bounds:?}"
                            );
                            if label == "Check again" {
                                button = Some(bounds.center());
                            }
                        }
                    }
                }
                break button.expect("soundcheck button visible");
            }
        };
        render(&mut desk, vec![Event::PointerMoved(button)]);
        for pressed in [true, false] {
            render(
                &mut desk,
                vec![Event::PointerButton {
                    pos: button,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        while desk.status.soundcheck.frames > 24000 {
            assert!(Instant::now() < deadline, "preview did not reset");
            std::thread::sleep(Duration::from_millis(15));
            render(&mut desk, vec![]);
        }
        assert!(!desk.has_take() && !desk.busy() && !desk.rehearsed());
        assert!(desk.session.as_ref().unwrap().stream_status().is_none());
    }

    #[test]
    fn idle_desk_opens_setup_without_starting_capture() {
        let ctx = Context::default();
        let mut app = Studio::new(&ctx);
        assert!(app.camera.is_none());
        let pos = pos2(55., 26.);
        let mut render = |events| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1024., 52.))),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                CentralPanel::default()
                    .frame(Frame::NONE)
                    .show(ctx, |ui| app.transport(ui, false));
            });
        };
        render(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            render(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        let setup = app.camera.unwrap();
        assert!(setup.sound.is_none() && setup.session.is_none() && !setup.busy());
    }

    #[test]
    fn accesskit_setup_stream_presets_and_codecs_default_safely() {
        let mut desk = Camera::for_mode(Mode::Gig);
        let tree = crate::accesskit_tests::render(|ctx| {
            CentralPanel::default().show(ctx, |ui| desk.setup(ui));
        });
        let dump = format!("{tree:?}");
        for label in [
            "Stream preset",
            "Stream output",
            "Stream audio",
            "Stream codec",
            "A/V sync offset",
        ] {
            assert!(
                dump.contains(label),
                "Missing AccessKit control label {label}"
            );
        }
        assert_eq!(desk.record_config.av_sync_offset_ms, 0);
        assert_eq!(
            desk.record_config.preset(),
            studio_video::StreamPreset::VenueFibre
        );
        assert_eq!(
            desk.record_config.stream_codec_pref(),
            studio_video::StreamCodec::H264
        );
        assert_eq!(
            desk.record_config.audio_bitrate_pref(),
            studio_video::AacBitrate::Kbps320
        );
    }

    #[test]
    fn shortcuts_for_cards_camera_and_text_input_guard_work_safely() {
        let ctx = Context::default();
        let mut desk = Camera::new(true);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(930., 580.));
        let press = |desk: &mut Camera, key: Key| {
            let events = vec![
                Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                },
                Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: false,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                },
            ];
            let _ = frame(
                &ctx,
                desk,
                RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
            );
        };
        let root = std::env::temp_dir().join(format!("studio-shortcuts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir(&root).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while desk.frame.is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(12));
            let _ = frame(
                &ctx,
                &mut desk,
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
            );
        }
        desk.demo_cards();
        while !desk.has_prepared_cards() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(12));
            let _ = frame(
                &ctx,
                &mut desk,
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
            );
        }
        desk.close_cards();
        desk.start_take(&root, None);
        assert!(desk.has_take());
        while !desk.can_mark() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(12));
            let _ = frame(
                &ctx,
                &mut desk,
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
            );
        }
        press(&mut desk, Key::Num1);
        assert!(desk.cards.on_card());
        let cut_frames = desk.status.frames;
        while desk.status.frames <= cut_frames + 1 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(12));
            let _ = frame(
                &ctx,
                &mut desk,
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
            );
        }
        press(&mut desk, Key::Num0);
        assert!(!desk.cards.on_card());
        // H without active monitor stays safe and never triggers unconsented monitoring.
        press(&mut desk, Key::H);
        assert!(!desk.audio_mix.headphones_muted());

        desk.session.as_mut().unwrap().stop();
        while !desk.status.finished() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(12));
            let _ = frame(
                &ctx,
                &mut desk,
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
            );
        }
        let dir = desk.session.as_ref().unwrap().folder().unwrap().to_owned();
        drop(desk);
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(root);
    }
}
