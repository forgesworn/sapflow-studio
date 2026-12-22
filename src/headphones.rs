//! Local, per-session monitoring controls shared by the recorder and programme desk.
use crate::art::{DIM, GOLD, TEAL};
use eframe::egui::{self, Button, ComboBox, Ui};
use std::thread::{self, JoinHandle};
use studio_audio::{
    Session, Source, Status,
    headphones::{self, Endpoint, Monitor},
};

#[derive(Default)]
pub(super) struct Panel {
    scan: Option<JoinHandle<Vec<Endpoint>>>,
    devices: Vec<Endpoint>,
    selected: Option<Endpoint>,
    confirmed: bool,
    monitor: Option<Monitor>,
    percent: u8,
    muted: bool,
    message: Option<&'static str>,
}

impl Panel {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    #[cfg(test)]
    pub fn muted(&self) -> bool {
        self.muted
    }

    pub fn toggle_mute(&mut self) -> Option<bool> {
        let monitor = self.monitor.as_ref()?;
        apply_mute(&mut self.muted, self.percent, true, |v| monitor.volume(v))
    }

    /// A started monitor can remain on. Unused consent belongs only to
    /// the currently visible device picker.
    pub fn clear_consent(&mut self) {
        self.confirmed = false;
    }

    pub fn show(&mut self, ui: &mut Ui, session: &Session, status: &Status) {
        let Some(format) = status.format else {
            self.reset();
            return;
        };
        if !matches!(session.source, Source::Device { .. }) || session.stopping() || status.done {
            self.reset();
            return;
        }
        if self.monitor.is_some() {
            self.active(ui, false, |monitor| monitor.poll(session, status));
            return;
        }
        self.picker(ui, format.rate, |device| Monitor::start(session, device));
    }

    pub fn programme(&mut self, ui: &mut Ui, session: &studio_video::Session, compact: bool) {
        if self.monitor.is_some() {
            self.active(ui, compact, |m| m.poll_input(session.can_monitor()));
        } else if compact && session.folder().is_some() && session.can_monitor() {
            self.live_picker(ui, session.mix_status().rate, |device| {
                session.monitor(device)
            });
        } else if compact {
            self.clear_consent();
            if let Some(message) = self.message {
                ui.colored_label(GOLD, "Monitor off").on_hover_text(message);
            }
        } else if session.can_monitor() {
            self.picker(ui, session.mix_status().rate, |device| {
                session.monitor(device)
            });
        }
    }

    // During a take the picker can only attach an output to the selected
    // signal. No route, pre-roll or recording control enters this popup.
    fn live_picker(
        &mut self,
        ui: &mut Ui,
        rate: u32,
        start: impl FnOnce(Endpoint) -> Result<Monitor, &'static str>,
    ) {
        let button = if let Some(message) = self.message {
            ui.button("Retry headphones…").on_hover_text(message)
        } else {
            ui.button("Headphones…")
                .on_hover_text("Listen locally. Recording levels stay fixed.")
        };
        let popup = egui::Popup::menu(&button)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                ui.set_width(384.);
                ui.strong("Local monitoring");
                ui.colored_label(DIM, "Input routing stays locked during the take.");
                self.picker(ui, rate, start);
                if self.monitor.is_some() {
                    ui.close();
                }
            });
        if popup.is_none() {
            self.clear_consent();
        }
    }

    fn picker(
        &mut self,
        ui: &mut Ui,
        rate: u32,
        start: impl FnOnce(Endpoint) -> Result<Monitor, &'static str>,
    ) {
        if let Some(scan) = self.scan.as_ref() {
            if !scan.is_finished() {
                ui.label("Looking for stereo headphones…");
                return;
            }
            self.devices = self.scan.take().unwrap().join().unwrap_or_default();
            if self.devices.is_empty() {
                self.message = Some(
                    "No matching headphone output. Check its name, stereo mode and sample rate.",
                );
            }
        }
        ui.horizontal(|ui| {
            if ui
                .button(if self.devices.is_empty() {
                    "Find headphones…"
                } else {
                    "Rescan"
                })
                .on_hover_text("List headphone outputs matching this input. Sound stays off.")
                .clicked()
            {
                self.reset();
                self.scan = thread::Builder::new()
                    .name("Studio headphone scan".into())
                    .spawn(move || headphones::outputs(rate))
                    .ok();
                if self.scan.is_none() {
                    self.message = Some("Could not check the output list.");
                }
            }
            if self.devices.is_empty() {
                ui.colored_label(DIM, "Monitoring off");
            } else {
                let before = self.selected.clone();
                ComboBox::from_id_salt("headphones")
                    .width(280.)
                    .truncate()
                    .selected_text(
                        self.selected
                            .as_ref()
                            .map_or("Choose headphones", Endpoint::name),
                    )
                    .show_ui(ui, |ui| {
                        for device in &self.devices {
                            ui.selectable_value(
                                &mut self.selected,
                                Some(device.clone()),
                                device.name(),
                            );
                        }
                    });
                if self.selected != before {
                    self.confirmed = false;
                }
            }
        });
        if let Some(device) = self.selected.as_ref() {
            ui.colored_label(
                GOLD,
                "Speakers can cause feedback. Turn the headphone volume down first.",
            );
            ui.checkbox(
                &mut self.confirmed,
                format!("I checked that {} feeds only my headphones.", device.name()),
            );
            if ui
                .add_enabled(self.confirmed, Button::new("Start monitoring at 3%"))
                .clicked()
            {
                self.confirmed = false;
                self.percent = headphones::START_PERCENT;
                self.muted = false;
                match start(device.clone()) {
                    Ok(monitor) => {
                        self.monitor = Some(monitor);
                        self.message = None;
                    }
                    Err(reason) => self.message = Some(reason),
                }
            }
        }
        if let Some(message) = self.message {
            ui.colored_label(GOLD, message);
        }
    }

    pub fn recording(&mut self, ui: &mut Ui, session: &Session, status: &Status) {
        let Some(format) = status.format else {
            self.reset();
            return;
        };
        if !matches!(session.source, Source::Device { .. })
            || session.stopping()
            || status.done
            || status.error.is_some()
        {
            self.reset();
        } else if self.monitor.is_some() {
            self.active(ui, true, |monitor| monitor.poll(session, status));
        } else {
            self.live_picker(ui, format.rate, |device| Monitor::start(session, device));
        }
    }

    fn active(
        &mut self,
        ui: &mut Ui,
        compact: bool,
        poll: impl FnOnce(&mut Monitor) -> Result<bool, &'static str>,
    ) {
        let Some(monitor) = &mut self.monitor else {
            return;
        };
        let ready = match poll(monitor) {
            Ok(ready) => ready,
            Err(reason) => {
                self.reset();
                self.message = Some(reason);
                return;
            }
        };
        let name = self.selected.as_ref().map_or("Headphones", Endpoint::name);
        let action = if ready {
            "Stop monitor"
        } else {
            "Cancel monitor"
        };
        if compact {
            if ui
                .button(action)
                .on_hover_text(format!("{name} · {}%", self.percent))
                .clicked()
            {
                self.reset();
                return;
            }
            if ready {
                if ui
                    .selectable_label(self.muted, if self.muted { "Muted" } else { "Mute" })
                    .on_hover_text("Mute or unmute headphones (H)")
                    .clicked()
                {
                    let _ = apply_mute(&mut self.muted, self.percent, true, |v| monitor.volume(v));
                }
                if live_volume(ui, name, &mut self.percent) {
                    self.muted = false;
                    monitor.volume(self.percent);
                }
            }
        } else {
            let mut stop = false;
            ui.horizontal(|ui| {
                stop = ui.button(action).clicked();
                if ready {
                    if ui
                        .selectable_label(self.muted, if self.muted { "Muted" } else { "Mute" })
                        .on_hover_text("Mute or unmute headphones (H)")
                        .clicked()
                    {
                        let _ =
                            apply_mute(&mut self.muted, self.percent, true, |v| monitor.volume(v));
                    }
                    if ui
                        .add(
                            egui::Slider::new(&mut self.percent, 1..=headphones::MAX_PERCENT)
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.muted = false;
                        monitor.volume(self.percent);
                    }
                } else {
                    ui.label("Opening headphones…");
                }
            });
            if ready {
                ui.colored_label(
                    TEAL,
                    if self.muted {
                        format!("Headphones muted on {name}")
                    } else {
                        format!("Monitoring live input on {name}")
                    },
                );
            }
            if stop {
                self.reset();
            }
        }
    }
}

fn apply_mute(
    muted: &mut bool,
    percent: u8,
    active: bool,
    set_volume: impl FnOnce(u8),
) -> Option<bool> {
    if !active {
        return None;
    }
    *muted = !*muted;
    set_volume(if *muted { 0 } else { percent });
    Some(*muted)
}

fn live_volume(ui: &mut Ui, name: &str, percent: &mut u8) -> bool {
    let button = ui
        .button(format!("{percent}%"))
        .on_hover_text("Headphone volume only");
    egui::Popup::menu(&button)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.label(format!("Headphones · {name}"));
            ui.add(egui::Slider::new(percent, 1..=headphones::MAX_PERCENT).suffix("%"))
                .changed()
        })
        .is_some_and(|popup| popup.inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_the_device_picker_revokes_unused_consent() {
        let mut panel = Panel {
            confirmed: true,
            ..Default::default()
        };
        panel.clear_consent();
        assert!(!panel.confirmed);
    }

    #[test]
    fn take_picker_offers_a_retry_without_reusing_consent_or_changing_the_mix() {
        let mut panel = Panel {
            confirmed: true,
            message: Some("Monitor interrupted"),
            ..Default::default()
        };
        let out = click("Retry headphones…", |ui| {
            panel.live_picker(ui, 48000, |_| panic!("must not start automatically"));
        });
        assert!(!panel.confirmed && panel.monitor.is_none() && panel.scan.is_none());
        assert!(text_at(&out, "Find headphones…").is_some());
        assert!(text_at(&out, "Apply mix").is_none());
        assert!(text_at(&out, "Start monitoring at 3%").is_none());

        let mut percent = 3;
        let out = click("3%", |ui| {
            assert!(!live_volume(ui, "Local pair", &mut percent));
        });
        assert!(text_at(&out, "Headphones · Local pair").is_some());
        assert_eq!(percent, 3);
    }

    fn text_at(out: &egui::FullOutput, label: &str) -> Option<egui::Pos2> {
        out.shapes.iter().find_map(|item| {
            if let egui::Shape::Text(text) = &item.shape
                && text.galley.text() == label
            {
                let rect = text.visual_bounding_rect();
                assert!(item.clip_rect.contains_rect(rect), "Clipped {label}");
                Some(rect.center())
            } else {
                None
            }
        })
    }

    fn click(label: &str, mut draw: impl FnMut(&mut Ui)) -> egui::FullOutput {
        let ctx = egui::Context::default();
        let mut frame = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(930., 580.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), &mut draw);
                    });
                },
            )
        };
        let pos = text_at(&frame(vec![]), label).expect("missing live headphone control");
        for pressed in [true, false] {
            frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        frame(vec![]);
        frame(vec![])
    }

    #[test]
    fn generated_tone_cannot_offer_output_or_retain_confirmation() {
        let ctx = egui::Context::default();
        let mut panel = Panel {
            confirmed: true,
            ..Default::default()
        };
        let mut session = Session::check(Source::Tone);
        let status = Status {
            format: Some(studio_audio::Format {
                rate: 48000,
                channels: 2,
            }),
            ..Default::default()
        };
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| panel.show(ui, &session, &status));
        });
        assert!(!panel.confirmed);
        panel.confirmed = true;
        let _ = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| panel.recording(ui, &session, &status));
        });
        session.stop().unwrap();
        assert!(!panel.confirmed);
        assert!(panel.scan.is_none() && panel.monitor.is_none());
    }

    #[test]
    fn mute_toggle_requires_an_active_monitor_and_preserves_volume() {
        let mut panel = Panel {
            percent: 12,
            ..Default::default()
        };
        assert_eq!(panel.toggle_mute(), None);
        assert!(!panel.muted());

        let mut muted = false;
        assert_eq!(
            apply_mute(&mut muted, 12, false, |_| panic!("inactive")),
            None
        );
        assert!(!muted);

        let mut vol = 12;
        assert_eq!(apply_mute(&mut muted, 12, true, |v| vol = v), Some(true));
        assert!(muted);
        assert_eq!(vol, 0);
        assert_eq!(apply_mute(&mut muted, 12, true, |v| vol = v), Some(false));
        assert!(!muted);
        assert_eq!(vol, 12);
    }
}
