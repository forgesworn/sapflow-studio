//! Portable show plans. Never retain or re-serialise an OBS source configuration.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

pub const MAX_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_SCENES: usize = 256;
pub const MAX_SOURCES: usize = 4096;
const FORMAT: &str = "sapflow-show/1";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Show {
    format: String,
    pub title: String,
    pub scenes: Vec<Scene>,
    pub programme: usize,
    pub preview: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene {
    pub name: String,
    pub layers: Vec<Layer>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    pub name: String,
    pub kind: Kind,
    pub visible: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    Camera,
    Audio,
    Screen,
    Image,
    Media,
    Text,
    Browser,
    Colour,
    Nested,
    Other,
    Missing,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Camera => "Camera",
            Self::Audio => "Audio",
            Self::Screen => "Display",
            Self::Image => "Image",
            Self::Media => "Media",
            Self::Text => "Text",
            Self::Browser => "Browser",
            Self::Colour => "Colour",
            Self::Nested => "Scene / group",
            Self::Other => "Unsupported",
            Self::Missing => "Missing",
        }
    }
    pub fn recognise(id: &str) -> Self {
        match id {
            "av_capture_input"
            | "macos-avcapture"
            | "macos-avcapture-fast"
            | "dshow_input"
            | "v4l2_input"
            | "decklink-input" => Self::Camera,
            "monitor_capture"
            | "window_capture"
            | "screen_capture"
            | "game_capture"
            | "display_capture"
            | "xshm_input"
            | "xcomposite_input"
            | "pipewire-desktop-capture-source"
            | "pipewire-window-capture-source" => Self::Screen,
            "wasapi_input_capture"
            | "wasapi_output_capture"
            | "coreaudio_input_capture"
            | "coreaudio_output_capture"
            | "pulse_input_capture"
            | "pulse_output_capture"
            | "alsa_input_capture" => Self::Audio,
            "image_source" | "slideshow" => Self::Image,
            "ffmpeg_source" | "vlc_source" => Self::Media,
            "text_ft2_source" | "text_gdiplus" | "text_gdiplus_v2" | "text_ft2_source_v2" => {
                Self::Text
            }
            "browser_source" => Self::Browser,
            "color_source" | "color_source_v2" | "color_source_v3" => Self::Colour,
            "scene" | "group" => Self::Nested,
            _ => Self::Other,
        }
    }
}

fn valid(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 512 && !text.chars().any(char::is_control)
}
fn name(v: &Value) -> Result<&str, &'static str> {
    v["name"]
        .as_str()
        .filter(|s| valid(s))
        .ok_or("A scene or source name is missing or invalid.")
}

impl Show {
    pub fn blank(title: &str) -> Self {
        Self {
            format: FORMAT.into(),
            title: title.into(),
            scenes: vec![],
            programme: 0,
            preview: 0,
        }
    }

    pub fn demo() -> Self {
        let mut show = Self::blank("Riverside Sessions");
        for scene in [
            "Doors open",
            "Main stage",
            "Backstage",
            "Interval",
            "Closing credits",
        ] {
            show.add(scene).unwrap();
        }
        show.preview = 1;
        show
    }

    pub fn add(&mut self, title: &str) -> Result<(), &'static str> {
        if self.scenes.len() >= MAX_SCENES {
            return Err("This show is full.");
        }
        let title = title.trim();
        if !valid(title) || self.scenes.iter().any(|s| s.name == title) {
            return Err("Choose a short, unique scene name.");
        }
        self.preview = self.scenes.len();
        self.scenes.push(Scene {
            name: title.into(),
            layers: vec![],
        });
        Ok(())
    }

    pub fn take(&mut self) {
        std::mem::swap(&mut self.preview, &mut self.programme);
    }

    pub fn select(&mut self, index: usize) {
        if index < self.scenes.len() {
            self.preview = index;
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        let size = self.scenes.len();
        let mut names = HashSet::new();
        if self.format != FORMAT
            || !valid(&self.title)
            || size > MAX_SCENES
            || self.preview >= size
            || self.programme >= size
            || self.scenes.iter().any(|s| {
                !valid(&s.name)
                    || !names.insert(&s.name)
                    || s.layers.iter().any(|l| !valid(&l.name))
            })
            || self.scenes.iter().map(|s| s.layers.len()).sum::<usize>() > MAX_SOURCES
        {
            return Err("This show has invalid names, scene numbers or too many items.");
        }
        Ok(())
    }

    pub fn save(&self) -> Result<Vec<u8>, &'static str> {
        self.validate()?;
        serde_json::to_vec_pretty(self).map_err(|_| "Cannot encode show.")
    }

    pub fn open(path: &Path) -> Result<Self, &'static str> {
        if !path.is_file() {
            return Err("Choose a regular JSON file.");
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take((MAX_BYTES + 1) as u64).read_to_end(&mut bytes))
            .map_err(|_| "Cannot read the selected file.")?;
        Self::parse(&bytes)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() > MAX_BYTES {
            return Err("Choose a collection under 8 MiB.");
        }
        let data: Value =
            serde_json::from_slice(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(bytes))
                .map_err(|_| "Choose a Sapflow show or an OBS scene collection JSON file.")?;
        let show = if data.get("format").is_some() {
            serde_json::from_value(data).map_err(|_| "Unsupported Sapflow show.")?
        } else {
            from_obs(&data)?
        };
        show.validate()?;
        Ok(show)
    }
}

fn from_obs(data: &Value) -> Result<Show, &'static str> {
    let sources = data["sources"]
        .as_array()
        .ok_or("Export a Scene Collection from OBS, not a profile.")?;
    let mut show = Show::blank(data["name"].as_str().unwrap_or("Imported show"));
    let mut by_name = HashMap::new();
    let mut by_uuid = HashMap::new();
    let mut scenes = vec![];
    let mut total = 0;
    for source in sources
        .iter()
        .chain(data["groups"].as_array().into_iter().flatten())
    {
        let key = name(source)?;
        if by_name.len() >= MAX_SOURCES || by_name.insert(key, source).is_some() {
            return Err("Too many sources or a duplicate source name.");
        }
        if let Some(uuid) = source["uuid"].as_str().filter(|s| !s.is_empty())
            && by_uuid.insert(uuid, source).is_some()
        {
            return Err("Two sources have the same identifier.");
        }
        if source["id"] == "scene" {
            scenes.push(source);
        }
    }
    if scenes.is_empty() || scenes.len() > MAX_SCENES {
        return Err("Choose a collection with 1–256 scenes.");
    }
    let mut order = HashMap::new();
    for (i, entry) in data["scene_order"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        order.insert(name(entry)?, i);
    }
    scenes.sort_by_key(|s| {
        order
            .get(s["name"].as_str().unwrap())
            .copied()
            .unwrap_or(usize::MAX)
    });
    for source in scenes {
        let mut scene = Scene {
            name: name(source)?.into(),
            layers: vec![],
        };
        let items = &source["settings"]["items"];
        if !items.is_null() && !items.is_array() {
            return Err("Invalid OBS scene items.");
        }
        // OBS serialises bottom first. The operator expects the top layer first.
        for item in items.as_array().into_iter().flatten().rev() {
            total += 1;
            if total > MAX_SOURCES {
                return Err("Too many scene items.");
            }
            let source = match item["source_uuid"].as_str().filter(|s| !s.is_empty()) {
                Some(uuid) => by_uuid.get(uuid),
                None => by_name.get(name(item)?),
            };
            let (label, kind) = match source {
                Some(s) => (name(s)?, Kind::recognise(s["id"].as_str().unwrap_or(""))),
                None => (name(item).unwrap_or("Missing source"), Kind::Missing),
            };
            scene.layers.push(Layer {
                name: label.to_owned(),
                kind,
                visible: item["visible"].as_bool().unwrap_or(true),
            });
        }
        show.scenes.push(scene);
    }
    let find = |field: &str| show.scenes.iter().position(|s| data[field] == s.name);
    show.programme = find("current_program_scene")
        .or_else(|| find("current_scene"))
        .unwrap_or(0);
    show.preview = find("current_scene").unwrap_or(show.programme);
    Ok(show)
}

#[derive(Default)]
pub struct Log {
    pub marks: Vec<Mark>,
}

#[derive(Serialize)]
pub struct Mark {
    pub elapsed_ms: u64,
    pub title: String,
    pub scene: String,
    pub recording_ms: Option<u64>,
}

impl Log {
    pub fn mark(
        &mut self,
        elapsed_ms: u64,
        title: &str,
        scene: &str,
        recording_ms: Option<u64>,
    ) -> Result<(), &'static str> {
        if !valid(title) || !valid(scene) || self.marks.len() >= 10000 {
            return Err("Check the cue name or export and clear the log.");
        }
        self.marks.push(Mark {
            elapsed_ms,
            title: title.trim().into(),
            scene: scene.into(),
            recording_ms,
        });
        Ok(())
    }
    /// An editor can paste these notes directly into a running order.
    /// Use a single elapsed clock. OBS recording time can reset between files.
    pub fn notes(&self) -> String {
        self.marks
            .iter()
            .map(|m| format!("{}  {}", clock(m.elapsed_ms), m.title))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn export(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(&self.marks).expect("finite integers and strings")
    }
}

pub fn clock(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        ms / 3600000,
        ms / 60000 % 60,
        ms / 1000 % 60
    )
}

#[cfg(test)]
mod tests;
