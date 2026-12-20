//! A venue recalls device names and the intended check. It never stores a
//! destination, credentials, a recording folder or consent to open devices.
use super::*;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::Path,
};

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    #[default]
    Camera,
    Gig,
    Broadcast,
}

impl Mode {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Gig => "Gig",
            Self::Broadcast => "Broadcast",
        }
    }
    pub(super) fn guidance(self) -> &'static str {
        match self {
            Self::Gig => "Choose the mixer, check the drives and rehearse before sending.",
            Self::Broadcast => {
                "Check the picture and sound, then review the server and audience return."
            }
            Self::Camera => "Select your inputs and start preview",
        }
    }
}

const INVALID: &str = "Choose a Studio venue file with a camera and mixer.";
const MISSING: &str = "Input missing or duplicated. Select the camera and mixer by hand.";

pub(super) fn unique<'a>(
    names: impl Iterator<Item = &'a str>,
    wanted: &str,
) -> Result<usize, &'static str> {
    let mut matches = names.enumerate().filter(|(_, name)| *name == wanted);
    let (index, _) = matches.next().ok_or(MISSING)?;
    matches.next().is_none().then_some(index).ok_or(MISSING)
}

pub(super) fn valid_name(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 512 && !s.chars().any(char::is_control)
}

pub(super) fn read_json(path: &Path) -> Option<serde_json::Value> {
    let bounded = |m: std::fs::Metadata| m.is_file() && m.len() <= 4096;
    if !path.metadata().is_ok_and(bounded) {
        return None;
    }
    let file = File::open(path).ok()?;
    if !file.metadata().is_ok_and(bounded) {
        return None;
    }
    let mut data = Vec::new();
    file.take(4097).read_to_end(&mut data).ok()?;
    if data.len() > 4096 {
        return None;
    }
    serde_json::from_slice(&data).ok()
}

fn read(path: &Path) -> Result<(Mode, String, String), &'static str> {
    let value = read_json(path).ok_or(INVALID)?;
    if value["version"] != 1 || value.as_object().is_none_or(|m| m.len() != 4) {
        return Err(INVALID);
    }
    let mode = match value["mode"].as_str() {
        Some("Gig") => Mode::Gig,
        Some("Broadcast") => Mode::Broadcast,
        Some("Camera") => Mode::Camera,
        _ => return Err(INVALID),
    };
    let name = |field: &str| {
        value[field]
            .as_str()
            .filter(|s| valid_name(s))
            .map(str::to_owned)
            .ok_or(INVALID)
    };
    Ok((mode, name("camera")?, name("mixer")?))
}

pub(super) fn write_json(path: &Path, json: &serde_json::Value) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut out = options.write(true).create_new(true).open(path)?;
    out.write_all(json.to_string().as_bytes())?;
    out.sync_all()
}

fn write(path: &Path, mode: Mode, camera: &str, mixer: &str) -> Result<(), &'static str> {
    let json = serde_json::json!({"version":1,"mode":mode.name(),"camera":camera,"mixer":mixer});
    write_json(path, &json)
        .map_err(|_| "Could not save. Choose a new venue filename in a writable folder.")
}

impl Camera {
    fn open_venue(&mut self, path: &Path) -> Result<(), &'static str> {
        let (mode, video, mic) = read(path)?;
        let camera = unique(self.cameras.iter().map(|d| d.name.as_str()), &video)?;
        let audio = unique(self.mics.iter().map(|d| d.name.as_str()), &mic)?;
        self.mode = mode;
        self.video = Some(camera);
        self.sound = Some(audio);
        self.health.rehearsal = None;
        Ok(())
    }

    pub(super) fn venue_controls(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            if ui.button("Open venue…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Studio venue", &["json"])
                    .pick_file()
            {
                self.venue_note = Some(
                    self.open_venue(&path)
                        .err()
                        .unwrap_or("Venue loaded. Check both inputs before preview."),
                );
            }
            if ui
                .add_enabled(
                    self.video.is_some() && self.sound.is_some(),
                    Button::new("Save venue…"),
                )
                .on_hover_text("Save only the camera and mixer names and the selected mode")
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_file_name("show.venue.json")
                    .save_file()
            {
                self.venue_note = Some(
                    write(&path, self.mode, self.source_name(), self.audio_name())
                        .err()
                        .unwrap_or("Venue saved with device names only."),
                );
            }
        });
        if let Some(message) = self.venue_note {
            ui.colored_label(GOLD, message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recalled_inputs_must_be_unambiguous_even_if_device_order_changes() {
        assert_eq!(unique(["mic", "desk"].into_iter(), "desk"), Ok(1));
        assert_eq!(unique(["desk", "desk"].into_iter(), "desk"), Err(MISSING));
        assert_eq!(unique(["mic"].into_iter(), "desk"), Err(MISSING));
    }

    #[test]
    fn venue_is_only_the_selected_devices_and_mode_and_never_replaces_a_file() {
        let path = std::env::temp_dir().join(format!("studio-venue-{}.json", std::process::id()));
        write(&path, Mode::Gig, "camera", "desk").unwrap();
        assert!(write(&path, Mode::Broadcast, "new", "new").is_err());
        let settings = read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(
            settings,
            (Mode::Gig, "camera".to_owned(), "desk".to_owned())
        );
    }
}
