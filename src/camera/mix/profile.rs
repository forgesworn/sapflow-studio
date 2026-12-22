//! A separate programme file for a checked preview. No device IDs,
//! destinations, folders, monitor preferences or previous consent.
use super::*;
use serde_json::{Value, json};
use std::path::Path;

const INVALID: &str = "Choose a valid Studio mix file saved from Programme mix.";
const AMBIGUOUS: &str = "Camera or mixer missing or duplicated.";
const WAIT: &str = "Check the live picture and mixer before using a saved mix.";
const CHANGED: &str = "Inputs changed. Reopen preview and check the mix again.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Inputs {
    camera: String,
    mixer: String,
    channels: u16,
    rate: u32,
}

impl Inputs {
    pub(super) fn mixer(&self) -> &str {
        &self.mixer
    }

    pub(super) fn for_bundle(camera: String, mixer: String, channels: u16, rate: u32) -> Self {
        Self {
            camera,
            mixer,
            channels,
            rate,
        }
    }

    fn validate(&self, mix: Mix) -> Result<(), &'static str> {
        if !venue::valid_name(&self.camera)
            || !venue::valid_name(&self.mixer)
            || !(8000..=192000).contains(&self.rate)
        {
            return Err(INVALID);
        }
        mix.validate(self.channels)
    }

    fn value(&self, mix: Mix) -> Value {
        let mut obj = encode_mix_body(mix, self.channels, self.rate);
        obj["format"] = json!("studio-programme-1");
        obj["camera"] = json!(self.camera);
        obj["mixer"] = json!(self.mixer);
        obj
    }

    pub(super) fn save(&self, path: &Path, applied: Mix) -> Result<(), &'static str> {
        self.validate(applied)?;
        venue::write_json(path, &self.value(applied))
            .map_err(|_| "Could not save the mix. Choose a new filename in a writable folder.")
    }

    pub(super) fn load(&self, path: &Path) -> Result<Mix, &'static str> {
        let value = venue::read_json(path).ok_or(INVALID)?;
        self.decode(&value)
    }

    fn decode(&self, value: &Value) -> Result<Mix, &'static str> {
        if value["format"] != "studio-programme-1" {
            return Err(INVALID);
        }
        if value["camera"] != self.camera || value["mixer"] != self.mixer {
            return Err("This mix needs the same camera and mixer. Check the inputs.");
        }
        if value["input_channels"] != self.channels || value["sample_rate"] != self.rate {
            return Err("Mixer channel count or sample rate differs. Check the input format.");
        }
        let mix = decode_mix_fields(value, self.channels)?;
        self.validate(mix)?;
        // Require the complete, closed schema, including explicit off values.
        if *value != self.value(mix) {
            return Err(INVALID);
        }
        Ok(mix)
    }
}

pub(super) fn encode_mix_body(mix: Mix, channels: u16, rate: u32) -> Value {
    let programme = match mix.route {
        ChannelRoute::Mono(ch) => vec![ch],
        ChannelRoute::Pair { left, right } => vec![left, right],
    };
    let audience = mix.tracks.audience.map(|mic| (mic.channel, mic.db));
    let mut obj = json!({
        "input_channels": channels,
        "sample_rate": rate,
        "programme": programme,
        "dry": mix.tracks.dry,
        "audience": audience,
        "private_pre_roll_seconds": mix.preroll.seconds(),
    });
    if mix.tracks.dry_names.iter().any(|n| !n.is_empty()) {
        let names: Vec<&str> = mix
            .tracks
            .dry_names
            .iter()
            .map(studio_audio::StemName::as_str)
            .collect();
        obj["dry_names"] = json!(names);
    }
    obj
}

fn decode_mix_fields(value: &Value, channels: u16) -> Result<Mix, &'static str> {
    let programme: Vec<u16> =
        serde_json::from_value(value["programme"].clone()).map_err(|_| INVALID)?;
    let route = match *programme.as_slice() {
        [ch] => ChannelRoute::mono(ch)?,
        [left, right] => ChannelRoute::pair(left, right)?,
        _ => return Err(INVALID),
    };
    let dry = serde_json::from_value(value["dry"].clone()).map_err(|_| INVALID)?;
    let dry_names = if let Some(arr) = value.get("dry_names") {
        let strs: [String; STEMS] = serde_json::from_value(arr.clone()).map_err(|_| INVALID)?;
        let mut out = [studio_audio::StemName::EMPTY; STEMS];
        for (slot, s) in out.iter_mut().zip(&strs) {
            *slot = studio_audio::StemName::new(s).map_err(|_| INVALID)?;
        }
        out
    } else {
        [studio_audio::StemName::EMPTY; STEMS]
    };
    let mic: Option<(u16, i8)> =
        serde_json::from_value(value["audience"].clone()).map_err(|_| INVALID)?;
    let mix = Mix {
        route,
        tracks: Tracks {
            dry,
            dry_names,
            audience: mic.map(|(channel, db)| Audience { channel, db }),
        },
        preroll: value["private_pre_roll_seconds"]
            .as_u64()
            .and_then(PreRoll::from_seconds)
            .ok_or(INVALID)?,
    };
    mix.validate(channels)?;
    Ok(mix)
}

pub(super) fn decode_mix_body(value: &Value) -> Result<(u16, u32, Mix), &'static str> {
    let channels = value["input_channels"]
        .as_u64()
        .and_then(|v| u16::try_from(v).ok())
        .ok_or(INVALID)?;
    let rate = value["sample_rate"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|r| (8000..=192_000).contains(r))
        .ok_or(INVALID)?;
    let mix = decode_mix_fields(value, channels)?;
    if *value != encode_mix_body(mix, channels, rate) {
        return Err(INVALID);
    }
    Ok((channels, rate, mix))
}

#[derive(Clone, Copy)]
pub(super) struct Selection<'a> {
    camera: &'a Device,
    mixer: &'a Device,
}

impl<'a> Selection<'a> {
    pub(super) fn new(
        cameras: &'a [Device],
        video: Option<usize>,
        mics: &'a [Device],
        sound: Option<usize>,
    ) -> Result<Self, &'static str> {
        fn selected(list: &[Device], index: Option<usize>) -> Result<&Device, &'static str> {
            let device = index
                .and_then(|n| list.get(n))
                .ok_or("Needs a live camera and mixer.")?;
            venue::unique(list.iter().map(|d| d.name.as_str()), &device.name)
                .map_err(|_| AMBIGUOUS)?;
            Ok(device)
        }
        Ok(Self {
            camera: selected(cameras, video)?,
            mixer: selected(mics, sound)?,
        })
    }

    /// Recheck the hardware after file pickers and again on Apply. The
    /// camera may have switched or a second identical mixer appeared.
    pub(super) fn inspect(self, session: &mut Session) -> Result<(Inputs, Mix), &'static str> {
        let (mics, cameras): (Vec<_>, Vec<_>) =
            studio_video::devices().into_iter().partition(|d| d.audio);
        for (selected, devices) in [(self.camera, cameras), (self.mixer, mics)] {
            let n = venue::unique(devices.iter().map(|d| d.name.as_str()), &selected.name)
                .map_err(|_| AMBIGUOUS)?;
            if !same_device(selected, &devices[n]) {
                return Err(CHANGED);
            }
        }
        let picture = session.status();
        if picture.error().is_some()
            || picture.preview == 0
            || picture.finished()
            || session.stopping()
            || session.folder().is_some()
            || !session.can_monitor()
        {
            return Err(WAIT);
        }
        if picture.camera_absent()
            || picture.camera_switching()
            || session.camera_switch().is_switching()
            || session.active_camera_id() != Some(self.camera.id())
        {
            return Err(CHANGED);
        }
        let status = session.mix_status();
        if !status.fresh() || status.saving {
            return Err(WAIT);
        }
        let mix = status.mix.ok_or(WAIT)?;
        let inputs = Inputs {
            camera: self.camera.name.clone(),
            mixer: self.mixer.name.clone(),
            channels: status.input_channels,
            rate: status.rate,
        };
        inputs.validate(mix)?;
        Ok((inputs, mix))
    }
}

fn same_device(a: &Device, b: &Device) -> bool {
    if !a.id().is_empty() && !b.id().is_empty() {
        a.id() == b.id()
    } else {
        a.name == b.name && a.audio == b.audio
    }
}

// Generated preview only. No hardware lookup, file access or applied routing.
pub(super) fn demo_recall() -> (Inputs, Mix) {
    let inputs = Inputs {
        camera: "Wide".into(),
        mixer: "House ".repeat(78),
        channels: 2,
        rate: 48000,
    };
    let proposal = Mix {
        route: ChannelRoute::Mono(1),
        tracks: Tracks {
            dry: [2, 1, 0, 0],
            dry_names: [studio_audio::StemName::EMPTY; STEMS],
            audience: Some(Audience {
                channel: 2,
                db: -12,
            }),
        },
        preroll: PreRoll::Seconds60,
    };
    (inputs, proposal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accesskit_tests::{MIN_VIEWPORT, button, checkbox, within};

    fn fixture() -> (Inputs, Mix) {
        (
            Inputs {
                camera: "Wide".into(),
                mixer: "House".into(),
                channels: 8,
                rate: 48000,
            },
            Mix {
                route: ChannelRoute::Pair { left: 8, right: 7 },
                tracks: Tracks {
                    dry: [7, 0, 4, 8],
                    dry_names: [studio_audio::StemName::EMPTY; STEMS],
                    audience: Some(Audience {
                        channel: 4,
                        db: -18,
                    }),
                },
                preroll: PreRoll::Seconds30,
            },
        )
    }

    #[test]
    fn mix_file_only_contains_routing_and_inputs_and_never_overwrites() {
        let (inputs, mix) = fixture();
        let path = std::env::temp_dir().join(format!("studio-mix-{}.json", std::process::id()));
        inputs.save(&path, mix).unwrap();
        assert!(inputs.save(&path, Mix::new(2).unwrap()).is_err());
        let recalled = inputs.load(&path);
        let value = venue::read_json(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(recalled, Ok(mix));
        assert_eq!(
            value.unwrap(),
            json!({
                "format":"studio-programme-1",
                "camera":"Wide","mixer":"House","input_channels":8,"sample_rate":48000,
                "programme":[8,7],"dry":[7,0,4,8],"audience":[4,-18],"private_pre_roll_seconds":30,
            })
        );
        for pre in PreRoll::ALL {
            let mono = Mix {
                route: ChannelRoute::Mono(8),
                preroll: pre,
                tracks: Tracks::default(),
            };
            assert_eq!(inputs.decode(&inputs.value(mono)), Ok(mono));
        }

        let named_mix = Mix {
            route: ChannelRoute::Mono(1),
            preroll: PreRoll::Off,
            tracks: Tracks {
                dry: [1, 2, 0, 0],
                dry_names: [
                    studio_audio::StemName::new("Vocals").unwrap(),
                    studio_audio::StemName::new("Room").unwrap(),
                    studio_audio::StemName::EMPTY,
                    studio_audio::StemName::EMPTY,
                ],
                audience: None,
            },
        };
        let encoded = inputs.value(named_mix);
        assert_eq!(encoded["dry_names"], json!(["Vocals", "Room", "", ""]));
        assert_eq!(inputs.decode(&encoded), Ok(named_mix));
    }

    #[test]
    fn reject_other_hardware_invalid_channels_gains_and_unknown_settings() {
        let (inputs, mix) = fixture();
        for (key, change) in [
            ("format", json!("studio-programme-2")),
            ("camera", json!("Other")),
            ("mixer", json!("HOUSE")),
            ("input_channels", json!(9)),
            ("sample_rate", json!(44100)),
            ("programme", json!([0])),
            ("programme", json!([7, 7])),
            ("programme", json!([8, 9])),
            ("programme", json!([1, 2, 3])),
            ("programme", json!([65537])),
            ("dry", json!([1, 1, 0, 0])),
            ("dry", json!([1, 2, 3, 9])),
            ("dry", json!([1, 2, 3, 4, 5])),
            ("audience", json!([7, -6])),
            ("audience", json!([9, -18])),
            ("audience", json!([4, -31])),
            ("audience", json!([4, -5])),
            ("audience", json!([4, 238])),
            ("private_pre_roll_seconds", json!(20)),
            ("private_pre_roll_seconds", json!("30")),
            ("headphones", json!(true)),
            ("folder", json!("Anywhere")),
            ("consent", json!(true)),
        ] {
            let mut value = inputs.value(mix);
            value[key] = change;
            assert!(inputs.decode(&value).is_err(), "{value}");
        }
        let mut value = inputs.value(mix);
        value.as_object_mut().unwrap().remove("audience");
        assert!(inputs.decode(&value).is_err());
        for name in ["\nDesk", "  ", &"a".repeat(513)] {
            let invalid = Inputs {
                mixer: name.into(),
                ..inputs.clone()
            };
            assert!(invalid.decode(&invalid.value(mix)).is_err());
        }
        let path =
            std::env::temp_dir().join(format!("studio-mix-limit-{}.json", std::process::id()));
        let mut bytes = inputs.value(mix).to_string().into_bytes();
        bytes.resize(4097, b' ');
        use std::io::Write;
        std::fs::File::create_new(&path)
            .unwrap()
            .write_all(&bytes)
            .unwrap();
        let result = inputs.load(&path);
        std::fs::remove_file(path).unwrap();
        assert_eq!(result, Err(INVALID));
    }

    #[test]
    fn recall_and_reset_never_reuse_previous_consent_even_for_main_only() {
        let (inputs, mix) = fixture();
        let mut panel = Panel {
            confirmed: true,
            discard: true,
            private: true,
            ..Panel::default()
        };
        panel.load_draft(inputs.clone(), mix);
        assert!(!panel.confirmed && !panel.discard && !panel.private);
        assert!(!panel.consent(mix, false));
        panel.confirmed = true;
        assert!(!panel.consent(mix, false));
        panel.private = true;
        assert!(panel.consent(mix, false));
        assert!(!panel.consent(mix, true));
        panel.discard = true;
        assert!(panel.consent(mix, true));
        let dry_off = Mix::new(8).unwrap();
        panel.load_draft(inputs, dry_off);
        assert!(!panel.consent(dry_off, false));
        panel.confirmed = true;
        assert!(panel.consent(dry_off, false));
        panel.lock_for_take();
        assert!(!panel.open() && panel.review.is_none() && !panel.confirmed);
    }

    #[test]
    fn only_explicit_apply_on_the_same_preview_can_begin_private_buffering() {
        let mut session = Session::open(Input::Pattern { tone: true }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let wait_for = |session: &Session, ready: fn(MixStatus) -> bool| {
            loop {
                let current = session.mix_status();
                if ready(current) {
                    return current;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let initial = wait_for(&session, |s| s.fresh()).mix.unwrap();
        let inputs = Inputs {
            channels: 2,
            ..fixture().0
        };
        let mix = Mix {
            preroll: PreRoll::Seconds15,
            ..initial
        };
        let mut panel = Panel::default();
        panel.load_draft(inputs.clone(), mix);
        // Substitute the discovery result only. The mixer and preview
        // worker use their normal generated stereo input.
        let checked = |_: &mut Session| Ok((inputs.clone(), initial));
        panel.confirmed = true;
        assert!(
            panel
                .apply_draft(&mut session, Some(initial), checked)
                .is_err()
        );
        panel.private = true;
        let other = Inputs {
            rate: 44100,
            ..inputs.clone()
        };
        assert!(
            panel
                .apply_draft(&mut session, Some(initial), |_| Ok((other, initial)))
                .is_err()
        );
        assert!(
            panel
                .apply_draft(&mut session, Some(initial), |_| Err(AMBIGUOUS))
                .is_err()
        );
        assert_eq!(session.mix_status().mix, Some(initial));
        assert_eq!(session.mix_status().preroll_frames, 0);
        panel
            .apply_draft(&mut session, Some(initial), checked)
            .unwrap();
        let saved = wait_for(&session, |s| !s.pending && s.preroll_frames > 0);
        assert_eq!(saved.mix, Some(mix));
        panel.load_draft(inputs.clone(), initial);
        panel.confirmed = true;
        assert!(
            panel
                .apply_draft(&mut session, Some(mix), |_| Ok((inputs.clone(), mix)))
                .is_err()
        );
        assert!(session.mix_status().preroll_frames >= saved.preroll_frames);
        panel.discard = true;
        panel
            .apply_draft(&mut session, Some(mix), |_| Ok((inputs.clone(), mix)))
            .unwrap();
        let reset = wait_for(&session, |s| !s.pending && s.preroll_frames == 0);
        assert_eq!(reset.mix, Some(initial));
        assert!(!session.can_monitor() && session.folder().is_none());
    }

    #[test]
    fn short_window_pins_the_recalled_public_and_private_channels_without_changing_preview() {
        let ctx = Context::default();
        let _style = Studio::new(&ctx);
        ctx.enable_accesskit();
        let mut desk = Camera::new(true);
        let screen = Rect::from_min_size(Pos2::ZERO, MIN_VIEWPORT);
        let draw = |desk: &mut Camera| {
            ctx.run(
                RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ctx| assert!(!desk.update(ctx)),
            )
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while desk.frame.is_none() || desk.session.as_ref().unwrap().mix_status().mix.is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(12));
            draw(&mut desk);
        }
        let initial = desk.session.as_ref().unwrap().mix_status().mix.unwrap();
        let (inputs, proposal) = demo_recall();
        let loaded = inputs.decode(&inputs.value(proposal)).unwrap();
        desk.audio_mix.load_draft(inputs, loaded);
        draw(&mut desk);
        draw(&mut desk);
        let painted = draw(&mut desk);
        let tree = painted.platform_output.accesskit_update.unwrap();
        // A pattern can never save a hardware mix or activate a loaded draft.
        for label in ["Load mix…", "Save applied mix…", "Apply mix"] {
            within(button(&tree, label, false), MIN_VIEWPORT, label);
        }
        within(button(&tree, "Cancel", true), MIN_VIEWPORT, "Cancel");
        for label in [
            "I checked the programme and local channel selections.",
            "Save earlier sound, including the audience mic, locally.",
        ] {
            within(checkbox(&tree, label, false), MIN_VIEWPORT, label);
        }
        for label in [
            "Dry channels",
            "Off",
            "Dual mono Ch 1 · Audience Ch 2 at -12 dB to viewers",
            "Local dry channels 2, 1 · Private pre-roll 60 s",
            "Apply mix",
            "Cancel",
        ] {
            assert!(
                painted.shapes.iter().any(|item| {
                    matches!(&item.shape, Shape::Text(t) if t.galley.text()==label &&
                    screen.intersect(item.clip_rect).contains_rect(t.visual_bounding_rect()))
                }),
                "Missing or clipped {label}"
            );
        }
        let session = desk.session.as_ref().unwrap();
        assert_eq!(session.mix_status().mix, Some(initial));
        assert_eq!(session.mix_status().preroll_frames, 0);
        assert!(!session.can_monitor() && session.folder().is_none());
        desk.reset();
        assert!(desk.audio_mix.review.is_none() && !desk.audio_mix.open());
    }
}
