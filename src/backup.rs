//! The second destination is deliberately scoped to one take.
use super::*;
use studio_audio::{BackupFolder, BackupStatus};

#[derive(Default)]
pub(super) struct Backup {
    pub folder: Option<BackupFolder>,
    pub mirror_video: bool,
    pub error: Option<&'static str>,
}

impl Backup {
    pub fn choose(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if let Some(folder) = &self.folder {
                let path = folder.path().display().to_string();
                let remove = ui
                    .small_button("Remove")
                    .on_hover_text("Record to the main folder only")
                    .clicked();
                ui.add(
                    Label::new(RichText::new(format!("WAV backup · {path}")).color(TEAL))
                        .truncate(),
                )
                .on_hover_text(path);
                if remove {
                    *self = Self::default();
                }
            } else if ui
                .button("Back up WAV…")
                .on_hover_text("Save a second 24-bit WAV and cues on another drive for this take.")
                .clicked()
                && let Some(dir) = rfd::FileDialog::new()
                    .set_title("Choose a backup folder on another drive")
                    .pick_folder()
            {
                match BackupFolder::select(dir) {
                    Ok(folder) => {
                        self.folder = Some(folder);
                        self.error = None;
                    }
                    Err(e) => self.error = Some(e),
                }
            }
        });
        if self.folder.is_some() {
            ui.checkbox(&mut self.mirror_video, "Mirror video")
                .on_hover_text(
                    "Best-effort video mirror alongside the backup WAV. Never stalls the WAV or primary video.",
                );
        } else {
            self.mirror_video = false;
        }
        if let Some(e) = self.error {
            ui.colored_label(GOLD, e);
        }
    }
}

pub(super) fn show(ui: &mut Ui, b: &BackupStatus, stopping: bool) {
    let (label, colour) = state(b, stopping);
    ui.strong("Backup");
    ui.colored_label(colour, label)
        .on_hover_text(b.directory.display().to_string());
}

// A clock incident stays on the report. During capture, show a drive
// warning first while the operator can still act on it.
pub(super) fn drive_warning(b: &BackupStatus) -> Option<&'static str> {
    if b.result.is_some() {
        None
    } else if b.drive.failed || b.drive.overflow {
        Some("Failed")
    } else if b.drive.low_seconds.is_some() {
        Some("Low space")
    } else if b.drive.slow() {
        Some("Slow")
    } else if b.drive.pending_ms >= 1000 {
        Some("Behind")
    } else {
        None
    }
}

fn state(b: &BackupStatus, stopping: bool) -> (&'static str, Color32) {
    if b.failed() {
        ("Failed", GOLD)
    } else if let Some(warning) = drive_warning(b) {
        (warning, GOLD)
    } else if b.check_timing && (b.saved() || b.result.is_none()) {
        ("Check timing", GOLD)
    } else if b.saved() {
        ("Saved", TEAL)
    } else if b.result.is_some() {
        ("Interrupted", GOLD)
    } else if stopping {
        ("Saving…", DIM)
    } else if b.frames == 0 {
        ("Starting…", DIM)
    } else {
        ("Recording", TEAL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_timing_warning_never_masks_a_failed_wav() {
        let mut b = BackupStatus {
            directory: "backup".into(),
            frames: 48000,
            drive: Default::default(),
            result: Some(Ok(48000)),
            clean: true,
            cue_error: false,
            check_timing: true,
        };
        assert!(b.saved());
        assert_eq!(state(&b, true), ("Check timing", GOLD));
        b.result = None;
        assert_eq!(state(&b, false), ("Check timing", GOLD));
        b.drive.pending_ms = 1000;
        assert_eq!(state(&b, false), ("Behind", GOLD));
        b.drive.pending_ms = 5000;
        assert_eq!(state(&b, false), ("Slow", GOLD));
        b.drive.low_seconds = Some(30);
        assert_eq!(state(&b, true), ("Low space", GOLD));
        b.drive.failed = true;
        assert_eq!(state(&b, false), ("Failed", GOLD));
        b.drive.failed = false;
        b.result = Some(Ok(48000));
        assert_eq!(state(&b, true), ("Check timing", GOLD));
        b.result = Some(Err("full"));
        assert_eq!(state(&b, true), ("Failed", GOLD));
    }
}
