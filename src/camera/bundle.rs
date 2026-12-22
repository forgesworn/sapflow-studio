//! Portable touring bundle: venue device names, mix routing/stem names, and
//! prepared interval card drafts. Never contains keys, passphrases, URLs,
//! local folders, device IDs, or hardware-opening consent.
use super::*;
use serde_json::{Value, json};
use std::{fs::File, io::Read, path::Path};
use studio_audio::programme::Mix;

const FORMAT: &str = "studio-tour-bundle-1";
const INVALID: &str = "Choose a valid Studio touring bundle file.";
const MAX_BUNDLE_BYTES: u64 = 64 * 1024;
const SLOT_NAMES: [&str; 3] = ["A", "B", "C"];

#[derive(Debug, PartialEq)]
struct Bundle {
    venue: Option<(venue::Mode, String, String)>,
    mix: Option<(u16, u32, Mix)>,
    cards: Vec<(usize, String, String, usize)>,
}

fn valid_card_text(s: &str, max_chars: usize, required: bool) -> bool {
    if required && s.trim().is_empty() {
        return false;
    }
    s.chars().count() <= max_chars
        && !s.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '\u{2028}' | '\u{2029}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
}

fn read_bundle_json(path: &Path) -> Option<Value> {
    let bounded = |m: std::fs::Metadata| m.is_file() && m.len() <= MAX_BUNDLE_BYTES;
    if !path.metadata().is_ok_and(bounded) {
        return None;
    }
    let file = File::open(path).ok()?;
    if !file.metadata().is_ok_and(bounded) {
        return None;
    }
    let mut data = Vec::new();
    file.take(MAX_BUNDLE_BYTES + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() as u64 > MAX_BUNDLE_BYTES {
        return None;
    }
    serde_json::from_slice(&data).ok()
}

fn encode_bundle(bundle: &Bundle) -> Value {
    let cards: Vec<Value> = bundle
        .cards
        .iter()
        .map(|(slot, title, detail, theme)| {
            json!({
                "slot": SLOT_NAMES[*slot],
                "title": title,
                "detail": detail,
                "theme": theme,
            })
        })
        .collect();
    let mut obj = json!({
        "format": FORMAT,
        "cards": cards,
    });
    if let Some((mode, camera, mixer)) = &bundle.venue {
        obj["venue"] = json!({
            "mode": mode.name(),
            "camera": camera,
            "mixer": mixer,
        });
    }
    if let Some((ch, rate, mix)) = bundle.mix {
        obj["mix"] = mix::Panel::encode_bundle_mix(mix, ch, rate);
    }
    obj
}

fn decode_bundle(value: &Value) -> Result<Bundle, &'static str> {
    if value["format"] != FORMAT {
        return Err(INVALID);
    }
    let venue = if let Some(v) = value.get("venue") {
        let mode = match v["mode"].as_str() {
            Some("Camera") => venue::Mode::Camera,
            Some("Gig") => venue::Mode::Gig,
            Some("Broadcast") => venue::Mode::Broadcast,
            _ => return Err(INVALID),
        };
        let name = |k: &str| {
            v[k].as_str()
                .filter(|s| venue::valid_name(s))
                .map(str::to_owned)
                .ok_or(INVALID)
        };
        Some((mode, name("camera")?, name("mixer")?))
    } else {
        None
    };

    let mix = if let Some(m) = value.get("mix") {
        Some(mix::Panel::decode_bundle_mix(m)?)
    } else {
        None
    };

    let arr = value["cards"].as_array().ok_or(INVALID)?;
    if arr.len() > 3 {
        return Err(INVALID);
    }
    let mut cards = Vec::with_capacity(arr.len());
    let mut seen = [false; 3];
    for item in arr {
        let slot_str = item["slot"].as_str().ok_or(INVALID)?;
        let slot = SLOT_NAMES
            .iter()
            .position(|&s| s == slot_str)
            .ok_or(INVALID)?;
        if seen[slot] {
            return Err(INVALID);
        }
        seen[slot] = true;
        let title = item["title"]
            .as_str()
            .filter(|s| valid_card_text(s, 48, true))
            .ok_or(INVALID)?
            .to_owned();
        let detail = item["detail"]
            .as_str()
            .filter(|s| valid_card_text(s, 72, false))
            .ok_or(INVALID)?
            .to_owned();
        let theme = item["theme"]
            .as_u64()
            .and_then(|t| usize::try_from(t).ok())
            .filter(|&t| t < 3)
            .ok_or(INVALID)?;
        cards.push((slot, title, detail, theme));
    }

    let bundle = Bundle { venue, mix, cards };
    // Closed schema: reject any extra keys (stream_key, passphrase, url, path, etc.).
    if *value != encode_bundle(&bundle) {
        return Err(INVALID);
    }
    Ok(bundle)
}

fn write_bundle(path: &Path, bundle: &Bundle) -> Result<(), &'static str> {
    if bundle.venue.is_none() && bundle.mix.is_none() && bundle.cards.is_empty() {
        return Err("Select inputs or prepare at least one card before exporting.");
    }
    let json = encode_bundle(bundle);
    venue::write_json(path, &json)
        .map_err(|_| "Could not save bundle. Choose a new filename in a writable folder.")
}

fn read_bundle(path: &Path) -> Result<Bundle, &'static str> {
    let value = read_bundle_json(path).ok_or(INVALID)?;
    decode_bundle(&value)
}

impl Camera {
    fn current_bundle(&self) -> Bundle {
        let venue = if self.video.is_some() && self.sound.is_some() {
            Some((
                self.mode,
                self.source_name().to_owned(),
                self.audio_name().to_owned(),
            ))
        } else {
            None
        };
        let mix = self.session.as_ref().and_then(|s| {
            let st = s.mix_status();
            st.fresh()
                .then_some(st.mix)
                .flatten()
                .map(|m| (st.input_channels, st.rate, m))
        });
        Bundle {
            venue,
            mix,
            cards: self.cards.export_drafts(),
        }
    }

    fn apply_bundle(&mut self, bundle: Bundle) -> &'static str {
        let mut device_miss = false;
        if let Some((mode, cam, mic)) = bundle.venue {
            self.mode = mode;
            if let Ok(ci) = venue::unique(self.cameras.iter().map(|d| d.name.as_str()), &cam)
                && let Ok(mi) = venue::unique(self.mics.iter().map(|d| d.name.as_str()), &mic)
            {
                self.video = Some(ci);
                self.sound = Some(mi);
            } else {
                device_miss = true;
            }
        }
        self.pending_bundle_mix = bundle.mix;
        if !bundle.cards.is_empty() {
            self.cards.import_drafts(&bundle.cards);
        }
        self.health.rehearsal = None;
        if device_miss {
            "Bundle cards imported; match camera/mixer by hand."
        } else if bundle.mix.is_some() {
            "Bundle loaded. Start preview and review Programme mix."
        } else {
            "Bundle loaded. Check inputs before starting preview."
        }
    }

    pub(super) fn try_stage_pending_bundle_mix(&mut self) {
        let Some((channels, rate, mix)) = self.pending_bundle_mix else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let st = session.mix_status();
        if !st.fresh() {
            return;
        }
        self.pending_bundle_mix = None;
        if st.input_channels == channels && st.rate == rate {
            self.audio_mix.stage_bundle_mix(
                self.source_name().to_owned(),
                self.audio_name().to_owned(),
                channels,
                rate,
                mix,
            );
            self.bundle_note = Some((
                "Bundle mix staged in Programme mix. Review and Apply before use.",
                TEAL,
            ));
        } else {
            self.bundle_note = Some((
                "Bundle mix format differed from mixer; open Programme mix to check.",
                GOLD,
            ));
        }
    }

    pub(super) fn bundle_setup_controls(&mut self, ui: &mut Ui) {
        let can_export = (self.video.is_some() && self.sound.is_some())
            || !self.cards.export_drafts().is_empty();
        ui.horizontal(|ui| {
            if ui
                .button("Import bundle…")
                .on_hover_text("Load venue inputs, mix draft, and interval cards (never keys or folders)")
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Studio bundle", &["json"])
                    .pick_file()
            {
                match read_bundle(&path) {
                    Ok(bundle) => {
                        let note = self.apply_bundle(bundle);
                        self.bundle_note = Some((note, TEAL));
                    }
                    Err(err) => {
                        self.bundle_note = Some((err, GOLD));
                    }
                }
            }
            if ui
                .add_enabled(can_export, Button::new("Export bundle…"))
                .on_hover_text("Export venue, mix routing, and interval card drafts with no secrets or local paths")
                .clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .set_file_name("show.bundle.json")
                    .save_file()
            {
                let bundle = self.current_bundle();
                match write_bundle(&path, &bundle) {
                    Ok(()) => {
                        self.bundle_note = Some(("Touring bundle saved cleanly.", TEAL));
                    }
                    Err(err) => {
                        self.bundle_note = Some((err, GOLD));
                    }
                }
            }
        });
        if let Some((msg, col)) = self.bundle_note {
            ui.colored_label(col, msg);
        }
    }

    pub(super) fn bundle_export_button(&mut self, ui: &mut Ui) {
        let bundle = self.current_bundle();
        let can_export = bundle.venue.is_some() || bundle.mix.is_some() || !bundle.cards.is_empty();
        if ui
            .add_enabled(can_export, Button::new("Export touring bundle…"))
            .on_hover_text(
                "Export venue, applied mix routing, and interval cards (no secrets or paths)",
            )
            .clicked()
            && let Some(path) = rfd::FileDialog::new()
                .set_file_name("show.bundle.json")
                .save_file()
        {
            match write_bundle(&path, &bundle) {
                Ok(()) => self.bundle_note = Some(("Touring bundle saved cleanly.", TEAL)),
                Err(err) => self.bundle_note = Some((err, GOLD)),
            }
        }
        if let Some((msg, col)) = self.bundle_note {
            ui.colored_label(col, msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use studio_audio::{Audience, ChannelRoute, PreRoll, StemName, Tracks};

    fn sample_bundle() -> Bundle {
        Bundle {
            venue: Some((venue::Mode::Gig, "Stage Cam".into(), "FOH Desk".into())),
            mix: Some((
                8,
                48_000,
                Mix {
                    route: ChannelRoute::Pair { left: 1, right: 2 },
                    tracks: Tracks {
                        dry: [1, 2, 0, 0],
                        dry_names: [
                            StemName::new("Vocals").unwrap(),
                            StemName::new("Guitar").unwrap(),
                            StemName::EMPTY,
                            StemName::EMPTY,
                        ],
                        audience: Some(Audience {
                            channel: 8,
                            db: -18,
                        }),
                    },
                    preroll: PreRoll::Seconds30,
                },
            )),
            cards: vec![
                (0, "Interval".into(), "Back at 21:00".into(), 0),
                (2, "Thanks".into(), "Safe journey home".into(), 2),
            ],
        }
    }

    #[test]
    fn bundle_round_trip_and_create_new_and_no_secret_fields() {
        let dir = std::env::temp_dir().join(format!("studio-bundle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("tour.bundle.json");

        let bundle = sample_bundle();
        write_bundle(&path, &bundle).unwrap();
        // create_new(true) must refuse overwriting an existing bundle file.
        assert!(write_bundle(&path, &bundle).is_err());

        let loaded = read_bundle(&path).unwrap();
        assert_eq!(loaded, bundle);

        // Tamper with secret/local fields and ensure closed schema rejects them.
        let mut tampered =
            serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for forbidden in ["stream_key", "passphrase", "url", "folder", "device_id"] {
            let mut copy = tampered.clone();
            copy[forbidden] = json!("secret");
            assert!(decode_bundle(&copy).is_err(), "accepted {forbidden}");
        }
        tampered["venue"]["folder"] = json!("/tmp/private");
        assert!(decode_bundle(&tampered).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn importing_bundle_does_not_open_capture_apply_mix_or_cut_card() {
        let mut cam = Camera::new(false);
        cam.cameras = vec![];
        cam.mics = vec![];
        let bundle = sample_bundle();
        let _msg = cam.apply_bundle(bundle);
        assert!(cam.session.is_none());
        assert!(!cam.cards.on_card());
        assert_eq!(cam.cards.export_drafts().len(), 2);
        assert!(cam.pending_bundle_mix.is_some());
    }

    #[test]
    fn accesskit_setup_exposes_touring_bundle_controls() {
        let mut desk = Camera::for_mode(Mode::Gig);
        let tree = crate::accesskit_tests::render(|ctx| {
            CentralPanel::default().show(ctx, |ui| desk.setup(ui));
        });
        let dump = format!("{tree:?}");
        for label in ["Import bundle…", "Export bundle…"] {
            assert!(dump.contains(label), "Missing {label}");
        }
    }
}
