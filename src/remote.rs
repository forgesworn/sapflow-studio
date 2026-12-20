//! Explicitly armed for one active camera take. The controller can request
//! the same cue and video restore actions as the on-screen controls.
use super::*;
use std::thread::{self, JoinHandle};
use studio_video::remote::{self as midi, Source};

#[derive(Default)]
pub(super) struct Remote {
    scan: Option<JoinHandle<Result<Vec<Source>, &'static str>>>,
    sources: Vec<Source>,
    chosen: Option<usize>,
    input: Option<midi::Input>,
    buttons: Buttons,
    notice: Option<&'static str>,
}

#[derive(Default)]
struct Buttons {
    last: [Option<Instant>; 4],
    allow_restore: bool,
}

impl Buttons {
    fn accept(&mut self, mut presses: [bool; 4], now: Instant) -> [bool; 4] {
        presses[3] &= self.allow_restore;
        for (last, pressed) in self.last.iter_mut().zip(&mut presses) {
            if last.is_some_and(|t| now.duration_since(t) < Duration::from_millis(350)) {
                *pressed = false;
            }
            if *pressed {
                *last = Some(now);
            }
        }
        presses
    }
}

impl Remote {
    fn disarm(&mut self, message: Option<&'static str>) {
        *self = Self {
            notice: message,
            ..Default::default()
        };
    }

    fn scan(&mut self) {
        self.disarm(None);
        self.scan = thread::Builder::new()
            .name("Studio MIDI inputs".into())
            .spawn(midi::inputs)
            .ok();
        if self.scan.is_none() {
            self.notice = Some("Could not scan MIDI inputs.");
        }
    }

    pub(super) fn controls(&mut self, ui: &mut Ui) {
        if let Some(scan) = &self.scan {
            if !scan.is_finished() {
                ui.label("Finding USB MIDI controllers…");
                return;
            }
            match self.scan.take().unwrap().join() {
                Ok(Ok(list)) if list.is_empty() => {
                    self.notice =
                        Some("No USB MIDI input found. Use a class-compliant controller.");
                }
                Ok(Ok(list)) => self.sources = list,
                Ok(Err(e)) => self.notice = Some(e),
                Err(_) => self.notice = Some("Could not scan MIDI inputs."),
            }
        }
        if self.input.is_some() {
            let name = &self.sources[self.chosen.unwrap()].label;
            let disarm = ui.horizontal(|ui| {
                ui.colored_label(TEAL, "MIDI armed");
                ui.button("Disarm").clicked()
            });
            ui.add(Label::new(name).truncate()).on_hover_text(name);
            if self.buttons.allow_restore {
                ui.colored_label(GOLD, "Video restore enabled");
            }
            if disarm.inner {
                self.disarm(None);
            }
        } else if self.sources.is_empty() {
            if ui.button("USB MIDI remote…").clicked() {
                self.scan();
            }
        } else {
            let before = self.chosen;
            ComboBox::from_id_salt("midi-controller")
                .selected_text(
                    self.chosen
                        .map_or("Choose USB input", |i| self.sources[i].label.as_str()),
                )
                .width(ui.available_width())
                .truncate()
                .show_ui(ui, |ui| {
                    for (i, source) in self.sources.iter().enumerate() {
                        ui.selectable_value(&mut self.chosen, Some(i), &source.label);
                    }
                });
            if self.chosen != before {
                self.buttons = Buttons::default();
                self.notice = None;
            }
            ui.label("Channel 1 · note / CC");
            ui.label("60 / 20 Mark    61 / 21 Set\n62 / 22 Song    63 / 23 Restore video");
            ui.label("Set and song numbers advance separately.");
            ui.checkbox(&mut self.buttons.allow_restore, "Allow video restore");
            if self.buttons.allow_restore {
                ui.colored_label(GOLD, "Reconnecting video may pause sound.");
            }
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(self.chosen.is_some(), Button::new("Arm"))
                    .clicked()
                    && let Some(i) = self.chosen
                {
                    match self.sources[i].arm() {
                        Ok(input) => {
                            self.notice = None;
                            self.input = Some(input);
                        }
                        Err(e) => self.disarm(Some(e)),
                    }
                }
                if ui.button("Rescan").clicked() {
                    self.scan();
                }
                if ui.button("Cancel").clicked() {
                    self.disarm(None);
                }
            });
        }
        if let Some(text) = self.notice {
            ui.colored_label(GOLD, text);
        }
    }
}

fn numbered(label: &str, marks: &[(u64, String)]) -> String {
    let next = marks
        .iter()
        .filter_map(|(_, title)| {
            title
                .strip_prefix(label)?
                .strip_prefix(' ')?
                .parse::<u32>()
                .ok()
        })
        .max()
        .map_or(1, |n| u64::from(n) + 1);
    format!("{label} {next}")
}

fn can_restore(status: Option<StreamStatus>, wait: Duration) -> bool {
    status == Some(StreamStatus::AudioOnly) && wait.is_zero()
}

impl Camera {
    pub(super) fn poll_remote(&mut self) {
        if self.confirm || !self.can_mark() {
            self.remote.disarm(None);
            return;
        }
        let Some(input) = &mut self.remote.input else {
            return;
        };
        let presses = match input.poll() {
            Ok(presses) => self.remote.buttons.accept(presses, Instant::now()),
            Err(reason) => {
                self.remote.disarm(Some(reason));
                return;
            }
        };
        if !presses.contains(&true) {
            return;
        }
        self.remote.notice = None;
        for (pressed, kind) in presses.into_iter().zip(["", "Set", "Song"]) {
            if pressed {
                // Keep the operator's typed draft for their own Mark button.
                let draft = std::mem::take(&mut self.cue);
                if !kind.is_empty() {
                    self.cue = numbered(kind, &self.marks);
                }
                self.mark();
                self.cue = draft;
            }
        }
        if presses[3]
            && let Some(session) = &self.session
        {
            if can_restore(session.stream_status(), session.restore_wait()) {
                session.restore_video();
                self.remote.notice = Some("Video restore requested.");
            } else {
                self.remote.notice = Some("Video restore is unavailable right now.");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_button_debounces_separately_and_restore_is_opt_in() {
        let mut buttons = Buttons::default();
        let t = Instant::now();
        let mark = [true, false, false, false];
        assert_eq!(buttons.accept(mark, t), mark);
        assert_eq!(buttons.accept([true; 4], t), [false, true, true, false]);
        assert_eq!(
            buttons.accept(mark, t + Duration::from_millis(349)),
            [false; 4]
        );
        assert_eq!(buttons.accept(mark, t + Duration::from_millis(350)), mark);
        buttons.allow_restore = true;
        let restore = [false, false, false, true];
        assert_eq!(buttons.accept(restore, t + Duration::from_secs(1)), restore);
    }

    #[test]
    fn no_restore_during_protection_or_after_a_failure() {
        use StreamStatus::*;
        assert!(can_restore(Some(AudioOnly), Duration::ZERO));
        assert!(!can_restore(Some(AudioOnly), Duration::from_millis(1)));
        for status in [
            None,
            Some(Starting),
            Some(Sending),
            Some(Stopping),
            Some(Failed("offline")),
        ] {
            assert!(!can_restore(status, Duration::ZERO));
        }
    }

    #[test]
    fn numbering_survives_disarm_and_separates_sets_from_songs() {
        let marks = [
            (11, "Song 1".into()),
            (20, "Set 2".into()),
            (20, "Song introduction".into()),
        ];
        assert_eq!(numbered("Set", &marks), "Set 3");
        assert_eq!(numbered("Song", &marks), "Song 2");
        assert_eq!(numbered("Set", &[]), "Set 1");
        let mut remote = Remote::default();
        remote.buttons.allow_restore = true;
        remote.chosen = Some(0);
        remote.disarm(None);
        assert!(!remote.buttons.allow_restore && remote.chosen.is_none());
    }
}
