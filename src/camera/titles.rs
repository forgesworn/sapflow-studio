use super::*;
use studio_video::lower_third::LowerThird;

#[derive(Default)]
pub(super) struct Titles {
    title: String,
    detail: String,
    showing: Option<String>,
    note: Option<&'static str>,
}

impl Titles {
    pub(super) fn controls(&mut self, ui: &mut Ui, session: &Session) {
        if let Some(name) = &self.showing {
            let hide = ui
                .horizontal(|ui| {
                    let pressed = ui.button("Hide title").clicked();
                    ui.add(Label::new(RichText::new(name).color(GOLD)).truncate());
                    pressed
                })
                .inner;
            if hide {
                let _ = session.set_lower_third("", "");
                self.note = None;
                self.showing = None;
            }
        }
        ui.collapsing("Programme title…", |ui| {
            ui.label(
                "Appears on the recording and outgoing picture. The camera preview stays clean.",
            );
            ui.add(
                TextEdit::singleline(&mut self.title)
                    .hint_text("Artist or speaker")
                    .char_limit(LowerThird::MAX_TITLE_CHARS),
            );
            ui.add(
                TextEdit::singleline(&mut self.detail)
                    .hint_text("Song or description")
                    .char_limit(LowerThird::MAX_DETAIL_CHARS),
            );
            let action = if self.showing.is_some() {
                "Update title"
            } else {
                "Show title"
            };
            if ui
                .add_enabled(!self.title.trim().is_empty(), Button::new(action))
                .clicked()
            {
                match session.set_lower_third(&self.title, &self.detail) {
                    Ok(()) => {
                        self.showing = Some(self.title.trim().to_owned());
                        self.note = None;
                    }
                    Err(message) => self.note = Some(message),
                }
            }
            if let Some(message) = self.note {
                ui.colored_label(GOLD, message);
            }
        });
    }
}
