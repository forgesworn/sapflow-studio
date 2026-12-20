//! An event file can only prefill the two public addresses. No credential,
//! publish action, audio routing, recording path or second destination.
use super::*;
use std::{fs::File, io::Read, path::Path};

const INVALID: &str = "Choose an unmodified Studio connection file from your event.";
pub(super) const PASSWORD: &str = "srt-audio-passphrase";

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
    #[cfg(test)]
    pub(super) fn enabled_for_test(address: &str, path: &str, passphrase: &str) -> Self {
        Self {
            enabled: true,
            address: address.into(),
            path: path.into(),
            passphrase: passphrase.into(),
        }
    }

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
            ui.label("Check failover at the receiver. Studio cannot switch the audience.");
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
            .spoken("Secondary receiver IP address and port")
            .changed();
        if ui
            .add(
                TextEdit::singleline(&mut self.path)
                    .hint_text("live/event-backup")
                    .desired_width(f32::INFINITY),
            )
            .spoken("Public SRT stream path")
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
        )
        .spoken("SRT passphrase");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accesskit_secondary_controls_mask_the_srt_passphrase() {
        use crate::accesskit_tests::{SAMPLE, checkbox, control, field, password, render};

        let mut extra = Extra::default();
        let collapsed = render(|ctx| {
            CentralPanel::default().show(ctx, |ui| extra.edit(ui));
        });
        checkbox(
            &collapsed,
            "Also send audio to a separate SRT receiver",
            false,
        );
        assert!(
            !collapsed
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some("SRT passphrase"))
        );

        extra.enabled = true;
        let empty = render(|ctx| {
            CentralPanel::default().show(ctx, |ui| extra.edit(ui));
        });
        checkbox(&empty, "Also send audio to a separate SRT receiver", true);
        control(
            &empty,
            accesskit::Role::TextInput,
            "Secondary receiver IP address and port",
        );
        control(&empty, accesskit::Role::TextInput, "Public SRT stream path");
        control(&empty, accesskit::Role::PasswordInput, "SRT passphrase");

        extra.address = "127.0.0.1:9000".into();
        extra.path = "live/backup".into();
        extra.passphrase = SAMPLE.into();
        let tree = render(|ctx| {
            CentralPanel::default().show(ctx, |ui| extra.edit(ui));
        });
        checkbox(&tree, "Also send audio to a separate SRT receiver", true);
        field(
            &tree,
            "Secondary receiver IP address and port",
            &extra.address,
        );
        field(&tree, "Public SRT stream path", &extra.path);
        password(&tree, "SRT passphrase");

        let review = render(|ctx| {
            CentralPanel::default().show(ctx, |ui| extra.review(ui));
        });
        let dump = format!("{review:?}");
        assert!(dump.contains("Second audio feed · SRT to 127.0.0.1:9000"));
        assert!(dump.contains("Public path · live/backup"));
        assert!(!dump.contains(SAMPLE));
    }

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
        let ctx = Context::default();
        ctx.data_mut(|data| {
            data.insert_temp(Id::new(PASSWORD), text_edit::TextEditState::default())
        });
        extra.passphrase = "srtpassphrase12345".into();
        extra.clear(&ctx);
        assert!(extra.destination("event-main").unwrap().is_none());
        assert!(extra.passphrase.is_empty());
        assert!(
            ctx.data_mut(|data| data.get_temp::<text_edit::TextEditState>(Id::new(PASSWORD)))
                .is_none()
        );
    }
}
