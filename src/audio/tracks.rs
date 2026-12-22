//! Channel choices are local to one check. A draft cannot start a take.
use super::*;
use studio_audio::{Audience, STEMS, Tracks};

#[derive(Default)]
pub(super) struct Selection {
    route: Option<ChannelRoute>,
    editing: bool,
    draft: Tracks,
    confirmed: bool,
    pending: bool,
}

fn channel(ui: &mut Ui, slot: usize, selected: &mut u16, total: u16) {
    let label = |n| {
        if n == 0 {
            "Off".into()
        } else {
            format!("Ch {n}")
        }
    };
    ComboBox::from_id_salt(("track", slot))
        .width(78.)
        .selected_text(label(*selected))
        .show_ui(ui, |ui| {
            for n in 0..=total {
                ui.selectable_value(selected, n, label(n));
            }
        });
}

pub(super) fn summary(tracks: Tracks) -> String {
    let mut parts = Vec::new();
    let dry: Vec<_> = tracks
        .dry
        .iter()
        .filter(|&&ch| ch != 0)
        .map(u16::to_string)
        .collect();
    if !dry.is_empty() {
        parts.push(format!("Dry Ch {}", dry.join(", ")));
    }
    if let Some(mic) = tracks.audience {
        parts.push(format!("Audience Ch {} at {} dB", mic.channel, mic.db));
    }
    if parts.is_empty() {
        "Extra channels off".into()
    } else {
        parts.join(" · ")
    }
}

pub(super) fn review(status: &Status) -> String {
    if !status.tracks.active() || status.directory.is_none() {
        return String::new();
    }
    let mut text = format!("\n\n{}", summary(status.tracks));
    let report = status.track_status;
    if status.tracks.dry != [0; STEMS] {
        let noun = if report.saved == 1 { "WAV" } else { "WAVs" };
        text.push_str(&format!(
            "\n{} dry {noun} saved on the main drive only.",
            report.saved
        ));
        if report.failed != 0 {
            text.push_str(&format!(
                " {} incomplete. Check each channel.",
                report.failed
            ));
        }
    }
    if status.audience_error {
        text.push_str("\nInvalid audience samples were muted. Check the mix.");
    }
    if report.report_failed {
        text.push_str("\nCould not save the channel report.");
    } else {
        text.push_str("\nSee Channels.json in the main folder.");
    }
    text
}

impl Selection {
    pub fn ready(&self) -> bool {
        !self.editing && !self.pending
    }

    pub fn controls(
        &mut self,
        ui: &mut Ui,
        session: &mut Session,
        status: &Status,
        notice: &mut Option<&'static str>,
    ) {
        if !status.supports_tracks || status.done || session.stopping() {
            *self = Self::default();
            return;
        }
        let Some(route) = status.route else { return };
        if self.route != Some(route) {
            *self = Self {
                route: Some(route),
                draft: status.tracks,
                ..Self::default()
            };
        }
        if self.pending {
            if status.tracks != self.draft {
                ui.label("Applying channels…");
                return;
            }
            self.pending = false;
        }
        ui.horizontal_wrapped(|ui| {
            if ui.button("Dry tracks & audience…").clicked() {
                self.editing = true;
                self.draft = status.tracks;
                self.confirmed = false;
            }
            ui.colored_label(
                if status.tracks.active() { TEAL } else { DIM },
                summary(status.tracks),
            );
        });
        if status.tracks.active() {
            ui.horizontal_wrapped(|ui| {
                let mic = status.tracks.audience.map_or(0, |m| m.channel);
                for (channel, peak) in status
                    .tracks
                    .dry
                    .iter()
                    .copied()
                    .chain([if status.tracks.dry.contains(&mic) {
                        0
                    } else {
                        mic
                    }])
                    .zip(status.track_peaks)
                {
                    if channel == 0 {
                        continue;
                    }
                    let db = 20. * peak.log10();
                    let text = if db > -60. {
                        format!("{db:.1} dBFS")
                    } else {
                        "quiet".into()
                    };
                    ui.colored_label(
                        if peak >= 1. { GOLD } else { DIM },
                        format!("Ch {channel}  {text}"),
                    );
                }
            });
        }
        if !self.editing {
            return;
        }
        ui.label(
            "Save up to four dry mono WAVs on the main drive. The backup keeps only the main mix.",
        );
        let before = self.draft;
        ui.horizontal(|ui| {
            for (slot, value) in self.draft.dry.iter_mut().enumerate() {
                channel(ui, slot, value, status.input_channels);
            }
        });
        if let Some(format) = status.format {
            let count = self.draft.dry.iter().filter(|&&ch| ch != 0).count();
            let size = 3. * f64::from(format.rate) * count as f64 * 3600. / 1e9;
            if count > 0 {
                ui.colored_label(
                    DIM,
                    format!("Allow an extra {size:.2} GB per hour for the dry tracks."),
                );
            }
        }
        ui.horizontal(|ui| {
            ui.label("Audience mic");
            let mut mic = self.draft.audience.unwrap_or(Audience {
                channel: 0,
                db: -18,
            });
            channel(ui, STEMS, &mut mic.channel, status.input_channels);
            if mic.channel != 0 {
                ui.add(Slider::new(&mut mic.db, -30..=-6).suffix(" dB"));
            }
            self.draft.audience = (mic.channel != 0).then_some(mic);
        });
        if self.draft.audience.is_some() {
            ui.colored_label(GOLD, "The mic joins the main mix and its backup. Studio lowers the mix for headroom. Choose the mic above too if you want its dry WAV.");
        }
        if self.draft != before {
            self.confirmed = false;
        }
        let valid = self.draft.validate(route, status.input_channels);
        if let Err(reason) = valid {
            ui.colored_label(GOLD, reason);
        } else if self.draft.active() {
            ui.checkbox(
                &mut self.confirmed,
                "Use these channels for this take. Clear pre-roll and stop headphone monitoring.",
            );
        }
        let mut submit = false;
        ui.horizontal(|ui| {
            let ready = valid.is_ok()
                && self.draft != status.tracks
                && (self.confirmed || !self.draft.active());
            submit = ui
                .add_enabled(ready, Button::new("Apply channels"))
                .clicked();
            if status.tracks.active() && ui.button("Main only").clicked() {
                self.draft = Tracks::default();
                submit = true;
            }
            if ui.button("Discard changes").clicked() {
                self.editing = false;
                self.draft = status.tracks;
            }
        });
        if submit {
            match session.set_tracks(self.draft) {
                Ok(()) => {
                    self.pending = true;
                    self.editing = false;
                    self.confirmed = false;
                    *notice = None;
                }
                Err(reason) => *notice = Some(reason),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_drafts_block_record_and_reset_on_a_new_route() {
        let ctx = Context::default();
        let mut session = Session::check(Source::Tone);
        let mut state = Selection {
            editing: true,
            confirmed: true,
            draft: Tracks {
                dry: [1, 3, 0, 0],
                dry_names: [studio_audio::StemName::EMPTY; studio_audio::STEMS],
                audience: Some(Audience {
                    channel: 4,
                    db: -18,
                }),
            },
            route: Some(ChannelRoute::pair(1, 2).unwrap()),
            ..Default::default()
        };
        let mut status = Status {
            route: state.route,
            input_channels: 6,
            supports_tracks: true,
            ..Default::default()
        };
        let draw = |state: &mut Selection, session: &mut Session, status: &Status| {
            let _ = ctx.run(Default::default(), |ctx| {
                CentralPanel::default()
                    .show(ctx, |ui| state.controls(ui, session, status, &mut None));
            });
        };
        draw(&mut state, &mut session, &status);
        assert!(!state.ready());
        status.route = Some(ChannelRoute::mono(2).unwrap());
        draw(&mut state, &mut session, &status);
        session.stop().unwrap();
        assert!(state.ready());
        assert!(!state.draft.active() && !state.confirmed);
    }

    #[test]
    fn saved_channel_message_distinguishes_master_backup_and_short_stems() {
        let status = Status {
            directory: Some(PathBuf::from("example")),
            tracks: Tracks {
                dry: [1, 4, 0, 0],
                dry_names: [studio_audio::StemName::EMPTY; studio_audio::STEMS],
                audience: Some(Audience {
                    channel: 4,
                    db: -12,
                }),
            },
            track_status: studio_audio::TrackStatus {
                saved: 1,
                failed: 1,
                report_failed: false,
            },
            ..Default::default()
        };
        let text = review(&status);
        assert!(text.contains("Audience Ch 4 at -12 dB"));
        assert!(text.contains("1 dry WAV saved on the main drive only"));
        assert!(text.contains("1 incomplete"));
        assert!(text.contains("Channels.json"));
    }
}
