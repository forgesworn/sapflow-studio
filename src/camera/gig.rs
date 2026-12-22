//! Review live input, a disposable write test and previous rehearsal evidence.
//! Opening this panel never starts a publisher or a take.
use super::*;
use std::{
    path::{Path, PathBuf},
    thread::JoinHandle,
};
use studio_audio::{
    BackupFolder, ChannelRoute, DriveQualification, FolderCheck, Format,
    programme::{Mix, Status as MixStatus},
};
const DRIVE_FRESH: Duration = Duration::from_secs(60);

type Probe = Result<FolderCheck, &'static str>;
type SpeedProbe = Result<DriveQualification, &'static str>;

/// The programme master is stereo, even for intentional dual mono.
/// Dry inputs add one channel each. Private pre-roll is a single stereo
/// file, budgeted to its configured limit while the operator reviews.
#[derive(Clone, Copy, Default)]
struct MainWavs {
    dry: u64,
    preroll: u64,
}

impl MainWavs {
    fn for_mix(mix: Option<Mix>) -> Self {
        mix.map_or_else(Self::default, |m| Self {
            dry: m.tracks.dry.iter().filter(|&&ch| ch != 0).count() as u64,
            preroll: m.preroll.seconds(),
        })
    }

    fn check(self, probe: Probe) -> Probe {
        // Reuse the drive probe's own safety margin and low-space threshold.
        // It reports available whole seconds of the master alone.
        probe.map(|mut check| {
            check.wav_seconds = check.wav_seconds.map(|seconds| {
                seconds.saturating_sub(self.preroll).saturating_mul(2) / (2 + self.dry)
            });
            check
        })
    }

    fn hourly_gb(self, rate: u32) -> f64 {
        f64::from(rate) * (2 + self.dry) as f64 * 3. * 3600. / 1e9
    }

    fn combined_hourly_gb(self, rate: u32, video_bps: u32) -> f64 {
        (f64::from(video_bps) / 8. + f64::from(rate) * (2 + self.dry) as f64 * 3.) * 3600. / 1e9
    }
}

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

    fn usable(&self, wavs: MainWavs) -> bool {
        wavs.check(self.main).is_ok_and(|c| !c.low())
            && self
                .backup
                .is_none_or(|probe| probe.is_ok_and(|c| !c.low()))
    }
}

#[derive(Default)]
pub(super) struct Gig {
    pub folder: Option<PathBuf>,
    pending: Option<JoinHandle<Report>>,
    report: Option<Report>,
    speed_pending: Option<JoinHandle<SpeedProbe>>,
    speed_report: Option<SpeedProbe>,
    checked_format: Option<Format>,
    checked_backup: Option<BackupFolder>,
    main_wavs: MainWavs,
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
        self.checked_format = format;
        self.checked_backup = backup.clone();
        self.pending = std::thread::Builder::new()
            .name("Studio drive check".into())
            .spawn(move || Report::check(&path, backup.as_ref(), format))
            .ok();
    }

    fn run_speed_test(&mut self, total_bytes_per_sec: u64) {
        let Some(path) = self.folder.clone() else {
            return;
        };
        self.speed_report = None;
        self.speed_pending = std::thread::Builder::new()
            .name("Studio speed check".into())
            .spawn(move || studio_audio::qualify_drive(&path, total_bytes_per_sec))
            .ok();
    }

    fn poll(&mut self) {
        if self.pending.as_ref().is_some_and(|j| j.is_finished()) {
            self.report = self.pending.take().unwrap().join().ok();
        }
        if self.speed_pending.as_ref().is_some_and(|j| j.is_finished()) {
            self.speed_report = self.speed_pending.take().unwrap().join().ok();
        }
    }

    fn can_start(&self) -> bool {
        !self.needs_refresh()
            && self.report.as_ref().is_some_and(|r| {
                r.usable(self.main_wavs)
                    && (self.checked_backup.is_none() || matches!(r.backup, Some(Ok(_))))
            })
    }

    fn needs_refresh(&self) -> bool {
        self.report
            .as_ref()
            .is_some_and(|r| r.started.elapsed() >= DRIVE_FRESH)
    }

    fn verify_volumes(&mut self, backup: Option<&BackupFolder>) -> bool {
        let (Some(dir), Some(report)) = (self.folder.as_deref(), self.report.as_mut()) else {
            return false;
        };
        let mut ok = true;
        if !report.main.is_ok_and(|c| c.still_mounted(dir)) {
            report.main = Err("Drive changed. Choose the main folder again.");
            ok = false;
        }
        if let Some(backup) = backup {
            let checked = self.checked_backup.as_ref() == Some(backup);
            let mounted = report
                .backup
                .is_some_and(|probe| probe.is_ok_and(|c| c.still_mounted(backup.path())));
            if !checked || !mounted {
                report.backup = Some(Err("Backup drive changed. Choose the backup folder again."));
                ok = false;
            } else if ok && let Err(reason) = backup.check(dir) {
                report.backup = Some(Err(reason));
                ok = false;
            }
        }
        ok
    }

    fn drives(
        &mut self,
        ui: &mut Ui,
        backup: &mut backup::Backup,
        format: Option<Format>,
        video_bps: u32,
    ) {
        self.poll();
        let mut again = false;
        let combined_bps =
            studio_audio::combined_bytes_per_sec(video_bps, format, self.main_wavs.dry as u32);
        ui.horizontal(|ui| {
            ui.strong("Recording drives");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.folder.is_some() && self.pending.is_none() {
                    again = ui.small_button("Recheck drives").clicked();
                }
                if self.folder.is_some()
                    && self.speed_pending.is_none()
                    && ui
                        .small_button("Test card speed")
                        .on_hover_text("Write and remove a 64 MB probe to check sustained speed.")
                        .clicked()
                {
                    self.run_speed_test(combined_bps);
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
                    self.speed_pending = None;
                    self.speed_report = None;
                    again = true;
                }
            });
        });
        if format.is_some() || backup.folder.is_some() {
            backup.choose(ui);
        }
        if again || self.checked_backup != backup.folder || self.checked_format != format {
            self.run(backup.folder.as_ref(), format);
        }
        if let Some(path) = &self.folder {
            let stale = self.needs_refresh();
            let status = |result| drive_status(result, self.pending.is_some(), stale);
            let (colour, mut text) =
                status(self.report.as_ref().map(|r| self.main_wavs.check(r.main)));
            if let Some(Ok(c)) = self.report.as_ref().map(|r| r.main)
                && !stale
                && let Some(mins) = c
                    .combined_seconds(video_bps, format, self.main_wavs.dry as u32)
                    .map(|s| s / 60)
            {
                text.push_str(&format!("   ·   ~{mins} min video+WAV"));
            }
            line(ui, "Main", colour, &text);
            path_label(ui, path);
            if self.speed_pending.is_some() {
                line(ui, "Card speed", DIM, "Testing card speed (64 MB)…");
            } else if let Some(speed) = self.speed_report {
                let (scol, stext) = match speed {
                    Ok(q) if q.meets_target => (
                        TEAL,
                        format!(
                            "{:.1} MB/s · {} · Ready",
                            q.sustained_mb_per_sec,
                            q.speed_class.name()
                        ),
                    ),
                    Ok(q) => (
                        GOLD,
                        format!(
                            "{:.1} MB/s · {} · Too slow (needs {:.1} MB/s)",
                            q.sustained_mb_per_sec,
                            q.speed_class.name(),
                            q.required_mb_per_sec
                        ),
                    ),
                    Err(e) => (GOLD, e.into()),
                };
                line(ui, "Card speed", scol, &stext);
            }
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
    Recheck,
    Rehearse,
    Send,
}

fn match_unique<T>(list: &[T], matches: impl Fn(&T) -> bool) -> Option<usize> {
    let mut found = list.iter().enumerate().filter(|(_, item)| matches(item));
    let (index, _) = found.next()?;
    found.next().is_none().then_some(index)
}

fn same_device(a: &Device, b: &Device) -> bool {
    if !a.id().is_empty() || !b.id().is_empty() {
        return a.id() == b.id();
    }
    a.name == b.name
}

fn reconcile_setup_inputs<T>(
    cameras: &mut Vec<T>,
    mics: &mut Vec<T>,
    video: &mut Option<usize>,
    sound: &mut Option<usize>,
    next_cameras: Vec<T>,
    next_mics: Vec<T>,
    same: impl Fn(&T, &T) -> bool,
) -> (bool, bool) {
    let had_cameras = !cameras.is_empty();
    let previous_video = (*video).and_then(|i| cameras.get(i));
    let previous_sound = (*sound).and_then(|i| mics.get(i));
    let mut missing = false;
    let mut changed = false;

    let next_video = match previous_video {
        Some(prev) => match match_unique(&next_cameras, |item| same(item, prev)) {
            Some(index) => Some(index),
            None => {
                missing = true;
                changed = true;
                (!next_cameras.is_empty()).then_some(0)
            }
        },
        None => {
            if !had_cameras && !next_cameras.is_empty() {
                changed = true;
                Some(0)
            } else {
                None
            }
        }
    };
    let next_sound = match previous_sound {
        Some(prev) => match match_unique(&next_mics, |item| same(item, prev)) {
            Some(index) => Some(index),
            None => {
                missing = true;
                changed = true;
                None
            }
        },
        None => None,
    };

    *cameras = next_cameras;
    *mics = next_mics;
    *video = next_video;
    *sound = next_sound;
    (changed, missing)
}

impl Camera {
    /// True when an unrecorded preview currently holds private pre-roll in memory.
    #[cfg(test)]
    pub fn has_preroll(&self) -> bool {
        !self.has_take() && !self.status.finished() && self.programme().preroll_frames > 0
    }

    #[cfg(test)]
    pub(crate) fn enable_test_preroll(&mut self) {
        let mix = studio_audio::programme::Mix {
            route: ChannelRoute::Pair { left: 1, right: 2 },
            tracks: studio_audio::Tracks::default(),
            preroll: studio_audio::PreRoll::Seconds60,
        };
        self.session.as_mut().unwrap().set_mix(mix).unwrap();
    }

    /// Re-enumerate setup devices without wiping prepared programme cards or
    /// valid rehearsal credit. Call from `Camera::setup` instead of rebuilding `self`.
    #[allow(dead_code)]
    pub(super) fn refresh_inputs(&mut self) {
        self.apply_refreshed_inputs(studio_video::devices());
    }

    fn apply_refreshed_inputs(&mut self, devices: Vec<Device>) {
        if self.session.is_some() || self.recovery.is_some() {
            return;
        }
        let (next_mics, next_cameras): (Vec<_>, Vec<_>) =
            devices.into_iter().partition(|d| d.audio);
        let (changed, missing) = reconcile_setup_inputs(
            &mut self.cameras,
            &mut self.mics,
            &mut self.video,
            &mut self.sound,
            next_cameras,
            next_mics,
            same_device,
        );
        self.venue_note = None;
        self.recovered_ms = None;
        self.message = missing
            .then_some("Previously selected input is no longer listed. Check the selected inputs.");
        if changed {
            self.health.rehearsal = None;
        }
    }

    pub(super) fn gig_dialog(&mut self, ctx: &Context) {
        let Some(mut gig) = self.gig.take() else {
            return;
        };
        let mut action = Action::Stay;
        let sending = self.server.is_some();
        let stale = self.frame.is_none() || self.last_image.elapsed() >= Duration::from_secs(1);
        let programme = self.programme();
        gig.main_wavs = MainWavs::for_mix(programme.mix);
        let ready = !stale
            && self.camera_ready()
            && !self.status.finished()
            && !self.stopping()
            && !self.has_take()
            && soundcheck::programme_ready(self.status.has_audio(), programme);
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
                    let preset = self.record_config.preset();
                    let (sw, sh) = self.record_config.stream_profile.dimensions();
                    let sfps = self.record_config.stream_profile.fps().round() as u32;
                    let codec = if form.prefer_hevc { "HEVC" } else { "H.264" };
                    let aac_kbps = if form.low_bitrate_audio { 192 } else { 320 };
                    let profile = format!(
                        "{} · {sw}×{sh}@{sfps} · {codec} · {aac_kbps} kb/s",
                        preset.name()
                    );
                    ui.horizontal(|ui| {
                        ui.add(Label::new(RichText::new(&destination).strong()).truncate())
                            .on_hover_text(&destination);
                        ui.add(Label::new(RichText::new(&profile).color(DIM)).truncate())
                            .on_hover_text(profile);
                    });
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
                        let video_bps = self.record_config.effective_bitrate_bps(self.profile);
                        self.gig_sound(ui, stale, programme, gig.main_wavs, video_bps);
                        ui.separator();
                        gig.drives(ui, &mut self.backup, self.status.audio_format(), video_bps);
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
                let can_start =
                    ready && gig.can_start() && gig.checked_backup == self.backup.folder;
                ui.horizontal(|ui| {
                    if sending {
                        if primary(ui, "Send and record", can_start).clicked() {
                            action = Action::Send;
                        }
                        if ui.button("Back").clicked() {
                            action = Action::Back;
                        }
                        if ui.button("Cancel").clicked() {
                            action = Action::Close;
                        }
                    } else {
                        if primary(ui, "Rehearse privately", can_start)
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
                    // Keep rechecking away from the Send button. A double click
                    // on a fast drive must never put the rehearsal on air.
                    if gig.needs_refresh() && ui.button("Recheck first").clicked() {
                        action = Action::Recheck;
                    }
                });
            });
        if modal.should_close() || self.status.finished() {
            action = Action::Close;
        }
        if matches!(action, Action::Rehearse | Action::Send) {
            if gig.needs_refresh() {
                // The result expired between painting and pressing Start.
                action = Action::Recheck;
            } else if !gig.verify_volumes(self.backup.folder.as_ref()) {
                // A different volume may have appeared under either path.
                // Require a fresh choice before writing to that location.
                action = Action::Stay;
            }
        }
        match action {
            Action::Stay => self.gig = Some(gig),
            Action::Recheck => {
                gig.run(self.backup.folder.as_ref(), self.status.audio_format());
                self.gig = Some(gig);
            }
            Action::Close => self.cancel_server(ctx),
            Action::Setup => {
                self.server = Some(ServerForm {
                    preferred: gig.folder,
                    ..ServerForm::for_record_config(self.record_config)
                })
            }
            Action::Back => self.server.as_mut().unwrap().preferred = gig.folder,
            Action::Rehearse => {
                self.start_take(gig.folder.as_deref().unwrap(), Some(Stream::Rehearsal))
            }
            Action::Send => self.send_confirmed(ctx, gig.folder.as_deref().unwrap()),
        }
    }

    fn gig_sound(
        &mut self,
        ui: &mut Ui,
        stale: bool,
        programme: MixStatus,
        wavs: MainWavs,
        video_bps: u32,
    ) {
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
            if let Some(mix) = programme.mix.filter(|_| !programme.pending) {
                let route = match mix.route {
                    ChannelRoute::Mono(n) => format!("Dual mono Ch {n}"),
                    ChannelRoute::Pair { left, right } => format!("L {left} · R {right}"),
                };
                let gb = wavs.hourly_gb(format.rate);
                let total_gb = wavs.combined_hourly_gb(format.rate, video_bps);
                ui.colored_label(
                    DIM,
                    format!(
                        "{route} · {} Hz · 24-bit WAVs · {gb:.2} GB/h main ({total_gb:.2} GB/h video+WAV)",
                        format.rate
                    ),
                );
                for channel in mix::clipped_inputs(mix, programme.raw_clips) {
                    ui.colored_label(
                        GOLD,
                        format!("Ch {channel} clipped before mixing. Check input gain."),
                    );
                }
                if let Some(mic) = mix.tracks.audience {
                    ui.colored_label(
                        GOLD,
                        format!(
                            "Audience mic Ch {} · {} dB in stream and master",
                            mic.channel, mic.db
                        ),
                    );
                    if programme.audience_error {
                        ui.colored_label(GOLD, "Invalid audience samples muted. Check the mix.");
                    }
                }
                if wavs.dry > 0 {
                    let channels = mix
                        .tracks
                        .dry
                        .iter()
                        .filter(|&&n| n != 0)
                        .map(u16::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    ui.colored_label(DIM, format!("Dry Ch {channels} · main drive only"));
                    if self.backup.folder.is_some() {
                        let backup = MainWavs::default().hourly_gb(format.rate);
                        ui.colored_label(
                            DIM,
                            format!("Backup · master WAV only · {backup:.2} GB/h"),
                        );
                    }
                }
                if mix.preroll.enabled() {
                    let seconds = programme.preroll_frames as f64 / f64::from(format.rate);
                    let mb = f64::from(format.rate) * 6. * wavs.preroll as f64 / 1e6;
                    ui.colored_label(GOLD, format!(
                        "Private pre-roll · {seconds:.1} of {} · main drive only · up to {mb:.1} MB",
                        mix.preroll.label()));
                }
            }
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
        if self.status.camera_switching() {
            ui.colored_label(GOLD, "Wait for the camera switch to finish.");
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
        assert!(!report.usable(MainWavs::default()));
        assert_eq!(drive_status(report.backup, false, false).0, GOLD);
        assert_eq!(drive_status(Some(report.main), false, true).0, DIM);
        assert_eq!(drive_status(None, true, false).0, DIM);
        let path = std::env::current_exe().unwrap();
        assert!(!Report::check(&path, None, Some(FORMAT)).usable(MainWavs::default()));
    }

    fn private_mix() -> Mix {
        Mix {
            route: ChannelRoute::Mono(1),
            tracks: studio_audio::Tracks {
                dry: [1, 2, 0, 0],
                dry_names: [studio_audio::StemName::EMPTY; studio_audio::STEMS],
                audience: Some(studio_audio::Audience {
                    channel: 2,
                    db: -12,
                }),
            },
            preroll: studio_audio::PreRoll::Seconds60,
        }
    }

    #[test]
    fn low_backup_requires_a_drive_change_or_explicit_single_drive_choice() {
        let mut report = Report::check(&std::env::temp_dir(), None, Some(FORMAT));
        let mut main = report.main.unwrap();
        main.wav_seconds = Some(7200);
        report.main = Ok(main);
        let mut backup = main;
        backup.wav_seconds = Some(900);
        report.backup = Some(Ok(backup));
        assert!(!report.usable(MainWavs::default()));
        backup.wav_seconds = Some(901);
        report.backup = Some(Ok(backup));
        assert!(report.usable(MainWavs::default()));
        report.backup = None;
        assert!(report.usable(MainWavs::default()));
    }

    #[test]
    fn main_budget_counts_dry_channels_and_private_preview_once_without_charging_backup() {
        let mut report = Report::check(&std::env::temp_dir(), None, Some(FORMAT));
        let plan = MainWavs::for_mix(Some(private_mix()));
        assert_eq!(format!("{:.2}", plan.hourly_gb(48000)), "2.07");
        let mut check = report.main.unwrap();
        check.wav_seconds = Some(1860);
        report.main = Ok(check);
        report.backup = Some(Ok(check));
        assert!(report.usable(MainWavs::default()));
        assert!(!report.usable(plan));
        assert_eq!(plan.check(report.main).unwrap().wav_seconds, Some(900));
        assert_eq!(report.backup.unwrap().unwrap().wav_seconds, Some(1860));
        assert_eq!(
            drive_status(Some(plan.check(report.main)), false, false).0,
            GOLD
        );
        check.wav_seconds = Some(1862);
        report.main = Ok(check);
        assert!(report.usable(plan));
        check.wav_seconds = None;
        check.free_bytes = None;
        assert_eq!(plan.check(Ok(check)).unwrap().wav_seconds, None);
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
    fn gig_shows_applied_private_mix_and_audience_before_confirming() {
        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        let mut desk = Camera::new(true);
        wait(&ctx, &mut desk, Camera::demo_ready);
        desk.session
            .as_mut()
            .unwrap()
            .set_mix(private_mix())
            .unwrap();
        wait(&ctx, &mut desk, |d| d.programme().preroll_frames > 0);
        desk.gig = Some(Gig::default());
        for _ in 0..3 {
            paint(&ctx, &mut desk, vec![]);
        }
        let labels = paint(&ctx, &mut desk, vec![]);
        for text in [
            "Dual mono Ch 1",
            "2.07 GB/h main",
            "Audience mic Ch 2 · -12 dB in stream and master",
            "Dry Ch 1, 2 · main drive only",
            "Private pre-roll",
            "of 60 s",
            "17.3 MB",
            "Rehearse privately",
        ] {
            assert!(
                labels.iter().any(|(label, _)| label.contains(text)),
                "{text} missing in {labels:?}"
            );
        }
        assert!(!desk.has_take() && desk.session.as_ref().unwrap().stream_status().is_none());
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
        // Expiry keeps the start control in place. Rechecking is separate
        // and must not start a take when the probe returns.
        let gig = desk.gig.as_mut().unwrap();
        gig.report.as_mut().unwrap().started = Instant::now() - DRIVE_FRESH;
        assert!(!gig.can_start());
        click(&ctx, &mut desk, "Rehearse privately");
        assert!(!desk.has_take() && desk.gig.as_ref().unwrap().needs_refresh());
        click(&ctx, &mut desk, "Recheck first");
        wait(&ctx, &mut desk, |d| d.gig.as_ref().unwrap().can_start());
        assert!(!desk.has_take());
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
        let gig = desk.gig.as_mut().unwrap();
        gig.report.as_mut().unwrap().started = Instant::now() - DRIVE_FRESH;
        assert!(!gig.can_start());
        click(&ctx, &mut desk, "Recheck first");
        wait(&ctx, &mut desk, |d| d.gig.as_ref().unwrap().can_start());
        assert!(!desk.has_take() && desk.server.is_some());
        assert!(desk.session.as_ref().unwrap().stream_status().is_none());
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

    #[test]
    fn losing_or_colliding_backup_volume_keeps_the_desk_in_preview() {
        let pid = std::process::id();
        let main_dir = std::env::temp_dir().join(format!("studio-check-backup-main-{pid}"));
        let backup_dir = std::env::temp_dir().join(format!("studio-check-backup-copy-{pid}"));
        fs::create_dir(&main_dir).unwrap();
        fs::create_dir(&backup_dir).unwrap();

        let mut main_check = studio_audio::check_folder(&main_dir, Some(FORMAT)).unwrap();
        main_check.wav_seconds = Some(3600);
        let backup_check = studio_audio::check_folder(&backup_dir, Some(FORMAT)).unwrap();
        let backup = BackupFolder::select(backup_dir.clone()).unwrap();

        // Unchecked backup folder cannot pass volume verification.
        let mut unchecked = Gig {
            folder: Some(main_dir.clone()),
            checked_format: Some(FORMAT),
            checked_backup: None,
            report: Some(Report {
                main: Ok(main_check),
                backup: None,
                started: Instant::now(),
            }),
            ..Default::default()
        };
        assert!(!unchecked.verify_volumes(Some(&backup)));
        assert!(matches!(
            unchecked.report.as_ref().unwrap().backup,
            Some(Err(_))
        ));

        // Same-volume backup fails backup.check(main) even when both folders exist.
        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        let mut desk = Camera::new(true);
        wait(&ctx, &mut desk, Camera::demo_ready);
        desk.backup.folder = Some(backup.clone());
        desk.gig = Some(Gig {
            folder: Some(main_dir.clone()),
            checked_format: desk.status.audio_format(),
            checked_backup: Some(backup.clone()),
            report: Some(Report {
                main: Ok(main_check),
                backup: Some(Ok(backup_check)),
                started: Instant::now(),
            }),
            ..Default::default()
        });
        click(&ctx, &mut desk, "Rehearse privately");
        assert!(!desk.gig.as_ref().unwrap().can_start());
        assert!(matches!(
            desk.gig.as_ref().unwrap().report.as_ref().unwrap().backup,
            Some(Err(_))
        ));
        assert!(desk.message.is_none() && !desk.has_take());
        assert_eq!(fs::read_dir(&main_dir).unwrap().count(), 0);

        // Removing the checked backup folder also blocks start without blaming main.
        desk.gig = Some(Gig {
            folder: Some(main_dir.clone()),
            checked_format: desk.status.audio_format(),
            checked_backup: Some(backup),
            report: Some(Report {
                main: Ok(main_check),
                backup: Some(Ok(backup_check)),
                started: Instant::now(),
            }),
            ..Default::default()
        });
        fs::remove_dir(&backup_dir).unwrap();
        click(&ctx, &mut desk, "Rehearse privately");
        let report = desk.gig.as_ref().unwrap().report.as_ref().unwrap();
        assert!(report.main.is_ok());
        assert!(matches!(
            report.backup,
            Some(Err("Backup drive changed. Choose the backup folder again."))
        ));
        assert!(!desk.gig.as_ref().unwrap().can_start());
        assert!(desk.message.is_none() && !desk.has_take());
        assert_eq!(fs::read_dir(&main_dir).unwrap().count(), 0);
        fs::remove_dir(&main_dir).unwrap();
    }

    #[test]
    fn refresh_inputs_preserves_prepared_cards_and_valid_rehearsal_credit() {
        #[derive(Clone, Debug, PartialEq, Eq)]
        struct Entry {
            id: &'static str,
        }

        let mut cameras = vec![Entry { id: "cam-a" }, Entry { id: "cam-b" }];
        let mut mics = vec![Entry { id: "mic-a" }];
        let mut video = Some(0);
        let mut sound = Some(0);

        // Reordered lists keep the same selected devices without invalidating rehearsal.
        let (changed, missing) = reconcile_setup_inputs(
            &mut cameras,
            &mut mics,
            &mut video,
            &mut sound,
            vec![Entry { id: "cam-b" }, Entry { id: "cam-a" }],
            vec![Entry { id: "mic-x" }, Entry { id: "mic-a" }],
            |a, b| a.id == b.id,
        );
        assert!(!changed && !missing);
        assert_eq!((video, sound), (Some(1), Some(1)));

        // Unplugging the selected mixer clears only the mixer and flags a change.
        let (changed, missing) = reconcile_setup_inputs(
            &mut cameras,
            &mut mics,
            &mut video,
            &mut sound,
            vec![Entry { id: "cam-a" }],
            vec![Entry { id: "mic-x" }],
            |a, b| a.id == b.id,
        );
        assert!(changed && missing);
        assert_eq!((video, sound), (Some(0), None));

        // Connecting the first camera when none were listed selects it and flags a change.
        cameras.clear();
        video = None;
        let (changed, missing) = reconcile_setup_inputs(
            &mut cameras,
            &mut mics,
            &mut video,
            &mut sound,
            vec![Entry { id: "cam-new" }],
            vec![],
            |a, b| a.id == b.id,
        );
        assert!(changed && !missing);
        assert_eq!(video, Some(0));

        // Ambiguous duplicate names do not silently bind to an arbitrary device.
        let (changed, missing) = reconcile_setup_inputs(
            &mut cameras,
            &mut mics,
            &mut video,
            &mut sound,
            vec![Entry { id: "cam-new" }, Entry { id: "cam-new" }],
            vec![],
            |a, b| a.id == b.id,
        );
        assert!(changed && missing);
        assert_eq!(video, Some(0));

        // Refreshing inputs on the setup desk preserves mode, prepared cards and rehearsal.
        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        let mut desk = Camera::new(true);
        desk.mode = Mode::Gig;
        desk.demo_cards();
        wait(&ctx, &mut desk, |d| {
            d.frame.is_some() && d.has_prepared_cards()
        });
        desk.reset();
        desk.health.rehearsal = Some(FORMAT);
        desk.apply_refreshed_inputs(Vec::new());
        assert_eq!(desk.mode, Mode::Gig);
        assert_eq!(desk.health.rehearsal, Some(FORMAT));
        assert!(desk.has_prepared_cards());
        assert!(desk.message.is_none());
    }
}
