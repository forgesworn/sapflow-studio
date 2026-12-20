//! An event file can only prefill the two public addresses. No credential,
//! publish action, audio routing, recording path or second destination.
use super::*;
use std::{fs::File, io::Read, path::Path};

const INVALID: &str = "Choose an unmodified Studio connection file from your event.";
const PASSWORD: &str = "srt-audio-passphrase";

pub(super) fn event(path: &Path) -> Result<(String, String), &'static str> {
    let mut data = Vec::new();
    let file = File::open(path).map_err(|_| INVALID)?;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 4096)
    {
        return Err(INVALID);
    }
    file.take(4097)
        .read_to_end(&mut data)
        .map_err(|_| INVALID)?;
    parse(&data)
}

fn parse(data: &[u8]) -> Result<(String, String), &'static str> {
    if data.len() > 4096 {
        return Err(INVALID);
    }
    let value: serde_json::Value = serde_json::from_slice(data).map_err(|_| INVALID)?;
    if value.as_object().is_none_or(|map| map.len() != 3) || value["version"] != 1 {
        return Err(INVALID);
    }
    let address = value["server"].as_str().ok_or(INVALID)?;
    let viewer = value["viewer"].as_str().ok_or(INVALID)?;
    if !address.ends_with("/live")
        || studio_video::Endpoint::parse(address).is_err()
        || !viewer.starts_with("https://")
        || !studio_video::Viewer::parse(viewer)?.is_public_programme()
    {
        return Err(INVALID);
    }
    Ok((address.into(), viewer.into()))
}

#[derive(Default)]
pub(super) struct Extra {
    enabled: bool,
    address: String,
    path: String,
    passphrase: String,
}

impl Extra {
    pub(super) fn clear(&mut self, ctx: &Context) {
        *self = Self::default();
        ctx.data_mut(|data| data.remove::<text_edit::TextEditState>(Id::new(PASSWORD)));
    }

    pub(super) fn destination(
        &self,
        key: &str,
    ) -> Result<Option<studio_video::Secondary>, &'static str> {
        if !self.enabled {
            return Ok(None);
        }
        let id = self.path.strip_prefix("live/").unwrap_or_default();
        if Some(id) == key.split('?').next() {
            return Err("Use a different event path for the secondary receiver.");
        }
        studio_video::Secondary::new(&self.address, &self.path, &self.passphrase).map(Some)
    }

    pub(super) fn review(&self, ui: &mut Ui) {
        if self.enabled {
            ui.colored_label(GOLD, format!("Second audio feed · SRT to {}", self.address));
            ui.label(format!("Public path · {}", self.path));
            ui.label("The receiver can publish this mix separately. No automatic audience switch.");
        }
    }
    pub(super) fn edit(&mut self, ui: &mut Ui) {
        if ui
            .checkbox(
                &mut self.enabled,
                "Also send audio to a separate SRT receiver",
            )
            .changed()
            && !self.enabled
        {
            self.clear(ui.ctx());
        }
        if !self.enabled {
            return;
        }
        ui.label("This adds a second destination. The path is public. Never enter a key in it.");
        let changed = ui
            .add(
                TextEdit::singleline(&mut self.address)
                    .hint_text("Receiver IP address and port")
                    .desired_width(f32::INFINITY),
            )
            .changed();
        if ui
            .add(
                TextEdit::singleline(&mut self.path)
                    .hint_text("live/event-backup")
                    .desired_width(f32::INFINITY),
            )
            .changed()
            || changed
        {
            self.passphrase.clear();
            ui.ctx()
                .data_mut(|data| data.remove::<text_edit::TextEditState>(Id::new(PASSWORD)));
        }
        ui.add(
            TextEdit::singleline(&mut self.passphrase)
                .id(Id::new(PASSWORD))
                .password(true)
                .hint_text("SRT passphrase · optional on loopback")
                .desired_width(f32::INFINITY),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_public_event_connection_can_be_imported() {
        let good = serde_json::json!({"version":1,"server":"rtmps://example.invalid/live","viewer":"https://example.invalid/live-programme/show/stereo.m3u8"});
        let parse_json = |value: &serde_json::Value| parse(value.to_string().as_bytes());
        assert!(parse_json(&good).is_ok());
        for (field, value) in [
            ("key", "secret"),
            ("version", "1"),
            ("viewer", "http://127.0.0.1/live-programme/show/stereo.m3u8"),
            ("viewer", "https://example.invalid/index.m3u8"),
            ("server", "rtmps://example.invalid/key/live"),
            ("server", "rtmps://example.invalid/publish"),
        ] {
            let mut bad = good.clone();
            bad[field] = value.into();
            assert!(parse_json(&bad).is_err());
        }
        assert!(parse(&[0; 4097]).is_err());
    }

    #[test]
    fn secondary_is_explicit_separate_and_resettable() {
        let mut extra = Extra::default();
        assert!(extra.destination("event-main").unwrap().is_none());
        extra.enabled = true;
        extra.address = "127.0.0.1:9000".into();
        extra.path = "live/event-backup".into();
        assert!(extra.destination("event-backup?token=x").is_err());
        assert!(extra.destination("event-main").unwrap().is_some());
        extra.clear(&Context::default());
        assert!(extra.destination("event-main").unwrap().is_none());
    }
}
