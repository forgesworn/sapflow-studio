//! Three local programme scenes. Editing, preparing and selecting a slot
//! never changes the audience picture. Only an explicit cut changes it.
use super::*;
use studio_video::SceneCard;
mod render;

const NAMES: [&str; 3] = ["A", "B", "C"];

#[derive(Clone, Default, PartialEq, Eq)]
struct Draft {
    title: String,
    detail: String,
    theme: usize,
}

struct Rendered {
    image: SceneCard,
    preview: ColorImage,
}

struct Prepared {
    image: SceneCard,
    preview: TextureHandle,
}

#[derive(Default)]
struct Slot {
    draft: Draft,
    prepared: Option<Prepared>,
}

type Job = std::thread::JoinHandle<Result<Rendered, &'static str>>;

#[derive(Default)]
pub(super) struct Cards {
    slots: [Slot; 3],
    target: (u32, u32),
    selected: usize,
    active: Option<usize>,
    job: Option<(usize, Draft, Job)>,
    pub(super) open: bool,
    note: Option<&'static str>,
    return_error: Option<&'static str>,
}

impl Cards {
    fn target_dims(&self) -> (u32, u32) {
        if self.target == (0, 0) {
            (1280, 720)
        } else {
            self.target
        }
    }

    pub(super) fn set_target(&mut self, dims: (u32, u32)) {
        if self.active.is_some() || self.target_dims() == dims {
            return;
        }
        self.target = dims;
        self.job = None;
        for slot in &mut self.slots {
            if slot
                .prepared
                .as_ref()
                .is_some_and(|p| p.image.dimensions() != dims)
            {
                slot.prepared = None;
            }
        }
    }
    pub(super) fn has_work(&self) -> bool {
        self.job.is_some()
            || self
                .slots
                .iter()
                .any(|s| s.prepared.is_some() || s.draft != Draft::default())
    }

    pub(super) fn demo(&mut self) {
        self.open = true;
        self.slots[0].draft = Draft {
            title: "The Night Shift".into(),
            detail: "Live at the hall".into(),
            theme: 0,
        };
        self.prepare();
    }

    pub(super) fn finish(&mut self) {
        // A rehearsal may be followed by a performance on this desk. Keep
        // prepared artwork in memory but never take a card automatically.
        self.active = None;
        self.open = false;
        self.note = None;
        self.return_error = None;
    }

    pub(super) fn on_card(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn slot_prepared(&self, index: usize) -> bool {
        self.slots
            .get(index)
            .is_some_and(|slot| slot.prepared.is_some())
    }

    pub(super) fn export_drafts(&self) -> Vec<(usize, String, String, usize)> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| !s.draft.title.trim().is_empty())
            .map(|(i, s)| {
                (
                    i,
                    s.draft.title.clone(),
                    s.draft.detail.clone(),
                    s.draft.theme,
                )
            })
            .collect()
    }

    pub(super) fn import_drafts(&mut self, items: &[(usize, String, String, usize)]) {
        self.job = None;
        self.note = None;
        for slot in &mut self.slots {
            slot.draft = Draft::default();
            slot.prepared = None;
        }
        for (idx, title, detail, theme) in items {
            if let Some(slot) = self.slots.get_mut(*idx) {
                slot.draft = Draft {
                    title: title.clone(),
                    detail: detail.clone(),
                    theme: (*theme).min(2),
                };
            }
        }
    }

    #[cfg(test)]
    pub(super) fn has_prepared(&self) -> bool {
        self.slots.iter().any(|s| s.prepared.is_some())
    }

    fn apply_cut_result(
        &mut self,
        index: Option<usize>,
        result: Result<(), &'static str>,
        video_stopped: bool,
    ) -> bool {
        match result {
            Ok(()) => {
                self.active = index;
                self.open = false;
                self.note = None;
                self.return_error = None;
                true
            }
            Err(reason) => {
                if video_stopped {
                    self.active = None;
                    self.return_error = None;
                }
                if index.is_some() {
                    self.note = Some(reason);
                    self.open = true;
                } else if self.active.is_some() {
                    self.return_error = Some(reason);
                }
                false
            }
        }
    }

    fn prepare(&mut self) {
        let index = self.selected;
        if self.job.is_some() || self.active == Some(index) {
            return;
        }
        let draft = self.slots[index].draft.clone();
        let render = draft.clone();
        let (tw, th) = self.target_dims();
        self.note = None;
        match std::thread::Builder::new()
            .name("Studio card".into())
            .spawn(move || render.render_sized(tw, th))
        {
            Ok(job) => self.job = Some((index, draft, job)),
            Err(_) => self.note = Some("Could not start the picture preview."),
        }
    }

    fn collect(&mut self, ctx: &Context) {
        if self.job.as_ref().is_some_and(|j| j.2.is_finished()) {
            let (index, draft, job) = self.job.take().unwrap();
            let target = self.target_dims();
            let slot = &mut self.slots[index];
            if slot.draft != draft {
                return;
            }
            match job.join().unwrap_or(Err("Could not render this card.")) {
                Ok(card) => {
                    if card.image.dimensions() != target {
                        return;
                    }
                    slot.prepared = Some(Prepared {
                        image: card.image,
                        preview: ctx.load_texture(
                            format!("Programme card {index}"),
                            card.preview,
                            TextureOptions::LINEAR,
                        ),
                    });
                }
                Err(message) => self.note = Some(message),
            }
        } else if self.job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    fn editor(&mut self, ui: &mut Ui, live: bool, video_stopped: bool) -> bool {
        ui.heading("Programme cards");
        ui.label("Cuts change the recording and outgoing picture. Sound continues.");
        ui.horizontal(|ui| {
            for (i, name) in NAMES.iter().enumerate() {
                let status = if self.active == Some(i) {
                    "selected"
                } else if self.slots[i].prepared.is_some() {
                    "ready"
                } else {
                    "draft"
                };
                if ui
                    .selectable_label(self.selected == i, format!("{name} · {status}"))
                    .clicked()
                {
                    self.selected = i;
                    self.note = None;
                }
            }
            if self.job.is_some() {
                ui.spinner();
            }
        });
        let index = self.selected;
        let active = self.active == Some(index);
        let slot = &mut self.slots[index];
        let height = (ui.ctx().content_rect().height() - 316.).clamp(72., 252.);
        let size = vec2(height * 16. / 9., height);
        ui.vertical_centered(|ui| {
            if let Some(card) = &slot.prepared {
                ui.image((card.preview.id(), size));
            } else {
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                ui.painter().rect_filled(rect, 5., INK);
                ui.painter().text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "Prepare a preview before cutting",
                    FontId::proportional(14.),
                    DIM,
                );
            }
        });
        let mut prepare = false;
        ui.add_enabled_ui(!active, |ui| {
            let old = slot.draft.clone();
            ui.add(
                TextEdit::singleline(&mut slot.draft.title)
                    .hint_text("Headline, e.g. Interval")
                    .char_limit(48)
                    .desired_width(f32::INFINITY),
            )
            .spoken("Card headline");
            ui.add(
                TextEdit::singleline(&mut slot.draft.detail)
                    .hint_text("Second line, e.g. Back at 21.15")
                    .char_limit(72)
                    .desired_width(f32::INFINITY),
            )
            .spoken("Card second line");
            ui.horizontal(|ui| {
                for (i, theme) in ["Tide", "Sunset", "Iris"].into_iter().enumerate() {
                    ui.selectable_value(&mut slot.draft.theme, i, theme);
                }
                prepare = ui
                    .add_enabled(
                        self.job.is_none() && !slot.draft.title.trim().is_empty(),
                        Button::new("Prepare preview"),
                    )
                    .clicked();
            });
            if old != slot.draft {
                slot.prepared = None;
                self.note = None;
            }
        });
        if prepare {
            self.prepare();
        }
        let note = self.note.unwrap_or({
            if video_stopped {
                "The camera picture has stopped."
            } else if active {
                "Choose another card or return to the camera before editing."
            } else if !live {
                "Prepare now. Cuts are available during a take."
            } else {
                "A cut clears any lower-third title. Check the audience return."
            }
        });
        ui.colored_label(
            if self.note.is_some() || video_stopped {
                GOLD
            } else {
                DIM
            },
            note,
        );
        ui.separator();
        ui.horizontal(|ui| {
            let ready = live && !video_stopped && !active && self.slots[index].prepared.is_some();
            let cut = primary(ui, &format!("Cut to card {}", NAMES[index]), ready).clicked();
            if ui.button("Close").clicked() {
                self.open = false;
            }
            cut
        })
        .inner
    }
}

fn camera_return_block_state(
    fresh: bool,
    camera_absent: bool,
    camera_switching: bool,
    video_error: bool,
) -> Option<&'static str> {
    if video_error {
        Some("The camera picture has stopped.")
    } else if camera_switching {
        Some("Wait for the camera switch to finish.")
    } else if camera_absent {
        Some("Wait for the camera picture before returning.")
    } else if !fresh {
        Some("Wait for a fresh camera picture.")
    } else {
        None
    }
}

impl Camera {
    /// Keep programme-card state aligned with capture status. When
    /// `video_error` stops video output while WAV audio continues, no
    /// programme card remains on air.
    pub(super) fn sync_cards(&mut self) {
        #[cfg(not(target_os = "macos"))]
        if self.status.video_error.is_some() {
            self.cards.active = None;
            self.cards.return_error = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn has_prepared_cards(&self) -> bool {
        self.cards.has_prepared()
    }

    #[cfg(test)]
    pub(crate) fn demo_cards(&mut self) {
        self.cards.demo();
    }

    #[cfg(test)]
    pub(crate) fn close_cards(&mut self) {
        self.cards.open = false;
    }

    fn camera_return_block(&self) -> Option<&'static str> {
        let fresh = self.last_image.elapsed() <= Duration::from_secs(1);
        #[cfg(target_os = "macos")]
        let video_error = false;
        #[cfg(not(target_os = "macos"))]
        let video_error = self.status.video_error.is_some();
        camera_return_block_state(
            fresh,
            self.status.camera_absent(),
            self.status.camera_switching(),
            video_error,
        )
    }

    pub(super) fn cards_header(&mut self, ui: &mut Ui) {
        self.sync_cards();
        if self.session.is_none()
            || self.frame.is_none()
            || self.status.finished()
            || self.stopping()
        {
            return;
        }
        self.cards.collect(ui.ctx());
        if ui.button("Programme cards…").clicked() {
            self.cards.open = true;
            self.cards.note = None;
            self.cards.return_error = None;
        }
        if let Some(index) = self.cards.active {
            let blocked = self.camera_return_block();
            let can_return = self.can_mark() && blocked.is_none();
            if ui
                .add_enabled(can_return, Button::new("Cut to camera"))
                .on_disabled_hover_text(blocked.unwrap_or("Wait for a fresh camera picture."))
                .clicked()
            {
                self.cut_picture(None);
            }
            ui.colored_label(GOLD, format!("Card {} selected", NAMES[index]));
            if let Some(reason) = self.cards.return_error {
                ui.add(Label::new(RichText::new(reason).color(GOLD)).truncate())
                    .on_hover_text(reason);
            }
        }
    }

    pub(super) fn cut_picture(&mut self, index: Option<usize>) {
        self.sync_cards();
        if !self.can_mark() {
            return;
        }
        let Some(session) = &self.session else {
            return;
        };
        let image = if let Some(slot) = index {
            let Some(card) = self.cards.slots.get(slot).and_then(|s| s.prepared.as_ref()) else {
                return;
            };
            Some(&card.image)
        } else {
            if let Some(reason) = self.camera_return_block() {
                self.cards.return_error = Some(reason);
                return;
            }
            None
        };
        let result = session.cut_card(image);
        #[cfg(target_os = "macos")]
        let video_stopped = false;
        #[cfg(not(target_os = "macos"))]
        let video_stopped =
            self.status.video_error.is_some() || session.status().video_error.is_some();
        if self.cards.apply_cut_result(index, result, video_stopped) {
            self.titles.hide_for_card();
        }
    }

    pub(super) fn cards_dialog(&mut self, ctx: &Context) {
        self.sync_cards();
        let live = self.can_mark();
        #[cfg(target_os = "macos")]
        let video_stopped = false;
        #[cfg(not(target_os = "macos"))]
        let video_stopped = self.status.video_error.is_some();
        let response = Modal::new(Id::new("programme-cards")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 56.).clamp(320., 472.));
            self.cards.editor(ui, live, video_stopped)
        });
        if response.inner {
            self.cut_picture(Some(self.cards.selected));
        } else if response.should_close() {
            self.cards.open = false;
        }
    }
}

#[cfg(test)]
mod tests;
