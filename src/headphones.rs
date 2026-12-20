//! Local, per-session monitoring controls for the independent audio desk.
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
    message: Option<&'static str>,
}

impl Panel {
    pub fn reset(&mut self) {
        *self = Self::default();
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
            self.active(ui, session, status, false);
            return;
        }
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
                    .spawn(move || headphones::outputs(format.rate))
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
                match Monitor::start(session, device.clone()) {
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
        if self.monitor.is_some() {
            self.active(ui, session, status, true);
        } else if let Some(message) = self.message {
            ui.colored_label(GOLD, "Monitor off").on_hover_text(message);
        }
    }

    fn active(&mut self, ui: &mut Ui, session: &Session, status: &Status, compact: bool) {
        let Some(monitor) = &mut self.monitor else {
            return;
        };
        let ready = match monitor.poll(session, status) {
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
            }
        } else {
            let mut stop = false;
            ui.horizontal(|ui| {
                stop = ui.button(action).clicked();
                if ready {
                    if ui
                        .add(
                            egui::Slider::new(&mut self.percent, 1..=headphones::MAX_PERCENT)
                                .suffix("%"),
                        )
                        .changed()
                    {
                        monitor.volume(self.percent);
                    }
                } else {
                    ui.label("Opening headphones…");
                }
            });
            if ready {
                ui.colored_label(TEAL, format!("Monitoring live input on {name}"));
            }
            if stop {
                self.reset();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        session.stop().unwrap();
        assert!(!panel.confirmed);
        assert!(panel.scan.is_none() && panel.monitor.is_none());
    }
}
