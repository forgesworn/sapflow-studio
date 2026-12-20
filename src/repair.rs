//! Local comparison and selective repair of a stopped Studio WAV part.
mod pcm;

use crate::art::{DIM, GOLD, TEAL};
use eframe::egui::{self, Button, Context, Id, Label, Modal, ScrollArea, Ui};
use pcm::Review;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

enum ResultView {
    Compared(Review),
    Saved(PathBuf),
}

#[derive(Default)]
pub(super) struct Repair {
    main: Option<PathBuf>,
    backup: Option<PathBuf>,
    result: Option<ResultView>,
    task: Option<JoinHandle<io::Result<ResultView>>>,
    stop: Arc<AtomicBool>,
    confirmed: bool,
    message: String,
}

fn time(frame: usize, rate: u32) -> String {
    let ms = frame as u64 * 1000 / u64::from(rate);
    format!("{:02}:{:02}.{:03}", ms / 60_000, ms / 1000 % 60, ms % 1000)
}

fn source(ui: &mut Ui, name: &str, file: &mut Option<PathBuf>) -> bool {
    ui.horizontal(|ui| {
        let mut changed = false;
        if ui.button(name).clicked()
            && let Some(path) = rfd::FileDialog::new()
                .add_filter("Studio WAV", &["wav"])
                .pick_file()
        {
            *file = Some(path);
            changed = true;
        }
        if let Some(path) = file {
            let brief = path
                .parent()
                .and_then(Path::file_name)
                .map(Path::new)
                .zip(path.file_name())
                .map(|(dir, file)| dir.join(file));
            ui.add(Label::new(brief.as_deref().unwrap_or(path).display().to_string()).truncate())
                .on_hover_text(path.display().to_string());
        }
        changed
    })
    .inner
}

impl Repair {
    pub fn busy(&self) -> bool {
        self.task.is_some()
    }

    fn start(&mut self, destination: Option<PathBuf>) {
        let (Some(main), Some(backup)) = (self.main.clone(), self.backup.clone()) else {
            return;
        };
        let action = if let Some(folder) = destination {
            if !self.confirmed {
                return;
            }
            let Some(ResultView::Compared(review)) = self.result.take() else {
                return;
            };
            self.message = "Checking both inputs, saving and verifying the copy…".into();
            Some((folder, review))
        } else {
            self.result = None;
            self.message = "Comparing audio frame by frame…".into();
            None
        };
        self.confirmed = false;
        self.stop.store(false, Ordering::Relaxed);
        let stop = self.stop.clone();
        match thread::Builder::new()
            .name("WAV comparison".into())
            .spawn(move || {
                if let Some((folder, review)) = action {
                    review
                        .save(&main, &backup, &folder, &stop)
                        .map(ResultView::Saved)
                } else {
                    Review::compare(&main, &backup, &stop).map(ResultView::Compared)
                }
            }) {
            Ok(task) => self.task = Some(task),
            Err(_) => self.message = "Could not start the comparison. Try again.".into(),
        }
    }

    fn poll(&mut self) {
        if self.task.as_ref().is_some_and(JoinHandle::is_finished) {
            match self.task.take().unwrap().join() {
                Ok(Ok(view)) => {
                    self.result = Some(view);
                    self.message.clear();
                }
                Ok(Err(error)) => self.message = format!("No verified repair. {error}"),
                Err(_) => self.message = "Repair stopped unexpectedly. Keep the originals.".into(),
            }
        }
    }

    fn controls(&mut self, ui: &mut Ui) {
        ui.label("Choose matching parts from a stopped Studio take and its backup. The copy keeps the whole main part outside your changes.");
        let a = source(ui, "Main WAV…", &mut self.main);
        let b = source(ui, "Backup WAV…", &mut self.backup);
        if a || b {
            self.result = None;
            self.confirmed = false;
            self.message.clear();
        }
        let ready = self.main.is_some() && self.backup.is_some() && self.main != self.backup;
        if self.main.is_some() && self.main == self.backup {
            ui.colored_label(GOLD, "Choose a different file for the backup.");
        }
        if ui
            .add_enabled(ready, Button::new("Compare parts"))
            .clicked()
        {
            self.start(None);
            return;
        }
        if !self.message.is_empty() {
            ui.colored_label(GOLD, &self.message);
        }
        ui.separator();
        match &mut self.result {
            Some(ResultView::Saved(folder)) => {
                ui.colored_label(TEAL, "Verified copy saved");
                ui.label("Listen at every join in Repaired.wav. Repair.json lists your choices.");
                ui.add(Label::new(folder.display().to_string()).wrap());
                if ui.button("Copy folder path").clicked() {
                    ui.ctx().copy_text(folder.display().to_string());
                }
            }
            Some(ResultView::Compared(review)) => {
                let rate = review.format().rate;
                let layout = if review.format().channels == 2 {
                    "Stereo"
                } else {
                    "Mono"
                };
                let frames = review.frames();
                ui.label(format!(
                    "{layout} · {rate} Hz · 24-bit · Main {}",
                    time(frames, rate)
                ));
                if review.changes.is_empty() {
                    ui.colored_label(TEAL, "Both WAVs contain identical samples.");
                    return;
                }
                ui.strong("Use the backup for these passages");
                ui.colored_label(
                    DIM,
                    "Times start at this part. Hover for exact frame numbers.",
                );
                ScrollArea::vertical().max_height(108.).show(ui, |ui| {
                    for change in &mut review.changes {
                        let label = if change.start == frames {
                            "Append missing tail"
                        } else {
                            "Replace"
                        };
                        if ui
                            .checkbox(
                                &mut change.selected,
                                format!(
                                    "{label}   {} to {}",
                                    time(change.start, rate),
                                    time(change.end, rate)
                                ),
                            )
                            .on_hover_text(format!(
                                "Frames {} to {} inclusive · {} frames",
                                change.start,
                                change.end - 1,
                                change.end - change.start
                            ))
                            .changed()
                        {
                            self.confirmed = false;
                        }
                    }
                });
                if let Some(tail) = review.changes.last()
                    && tail.start == frames
                    && tail.selected
                {
                    ui.horizontal(|ui| {
                        ui.label("Stop before frame");
                        let end = egui::DragValue::new(&mut review.tail_end)
                            .range(frames + 1..=tail.end)
                            .speed(rate as f64 / 100.);
                        if ui.add(end).changed() {
                            self.confirmed = false;
                        }
                        ui.label(time(review.tail_end, rate));
                    });
                }
                let count = review.changes.iter().filter(|c| c.selected).count();
                ui.label(format!(
                    "{count} selected · Output {}",
                    time(review.output_frames(), rate)
                ));
                ui.add_enabled(
                    count > 0,
                    egui::Checkbox::new(
                        &mut self.confirmed,
                        "I checked the performance and excluded private material.",
                    ),
                );
                if crate::primary(ui, "Save verified copy…", count > 0 && self.confirmed).clicked()
                    && let Some(folder) = rfd::FileDialog::new()
                        .set_title("Choose a private folder for a new Studio repair")
                        .pick_folder()
                {
                    self.start(Some(folder));
                }
            }
            None => {}
        }
    }

    /// Returns true when the user dismisses this modal.
    pub fn show(&mut self, ctx: &Context) -> bool {
        self.poll();
        let mut close = false;
        let response = Modal::new(Id::new("wav-repair")).show(ctx, |ui| {
            ui.set_width(460.);
            ui.heading("Repair a WAV from backup");
            if self.busy() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(&self.message);
                });
                if ui.button("Cancel repair").clicked() {
                    self.stop.store(true, Ordering::Relaxed);
                }
            } else {
                self.controls(ui);
                if !self.busy() {
                    close = ui.button("Close").clicked();
                }
            }
        });
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(100));
        } else if close || response.should_close() {
            *self = Self::default();
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_and_dismissing_repair_does_no_io_or_retain_paths() {
        let ctx = Context::default();
        let mut panel = Repair {
            main: Some("main.wav".into()),
            backup: Some("backup.wav".into()),
            ..Default::default()
        };
        let _ = ctx.run(Default::default(), |ctx| assert!(!panel.show(ctx)));
        panel.start(Some("unused".into()));
        assert!(!panel.busy());
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
        let mut dismissed = false;
        let _ = ctx.run(input, |ctx| dismissed |= panel.show(ctx));
        assert!(dismissed);
        assert!(panel.main.is_none() && panel.backup.is_none());
        assert_eq!(time(2_880_048, 48_000), "01:00.001");
    }
}
