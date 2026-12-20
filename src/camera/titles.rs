use super::*;
use studio_video::lower_third::{LowerThird, TitleState, TitleTally};

#[derive(Default)]
pub(super) struct Titles {
    title: String,
    detail: String,
    fade_in: bool,
    showing: Option<(String, TitleTally)>,
    note: Option<&'static str>,
}

impl Titles {
    pub(super) fn hide_for_card(&mut self) {
        self.showing = None;
        self.note = None;
    }

    fn fields(&mut self, ui: &mut Ui) {
        ui.add(
            TextEdit::singleline(&mut self.title)
                .hint_text("Artist or speaker")
                .char_limit(LowerThird::MAX_TITLE_CHARS),
        )
        .spoken("Artist or speaker");
        ui.add(
            TextEdit::singleline(&mut self.detail)
                .hint_text("Song or description")
                .char_limit(LowerThird::MAX_DETAIL_CHARS),
        )
        .spoken("Song or description");
        ui.checkbox(&mut self.fade_in, "Fade title in over 200 ms");
    }

    pub(super) fn controls(&mut self, ui: &mut Ui, session: &Session) {
        if let Some((name, tally)) = &mut self.showing {
            let state = tally.status();
            let hide = ui
                .horizontal(|ui| {
                    let pressed = ui.button("Hide title").clicked();
                    ui.add(Label::new(RichText::new(name.as_str()).color(GOLD)).truncate());
                    pressed
                })
                .inner;
            if hide {
                let _ = session.set_lower_third("", "");
                self.hide_for_card();
            } else {
                match state {
                    TitleState::Queued => ui.label("Waiting for the next picture"),
                    TitleState::Fading => ui.label("Local picture · Fading in"),
                    TitleState::Applied => ui.label("Local picture · Title applied"),
                    TitleState::Bypassed => ui.colored_label(GOLD, "Local picture · Title skipped"),
                    TitleState::Stale => {
                        ui.colored_label(GOLD, "No recent picture to confirm title")
                    }
                    TitleState::Ended => ui.colored_label(GOLD, "Title no longer active"),
                };
            }
        }
        ui.collapsing("Programme title…", |ui| {
            ui.label(
                "Appears on the recording and outgoing picture. The camera preview stays clean.",
            );
            self.fields(ui);
            let action = if self.showing.is_some() {
                "Update title"
            } else {
                "Show title"
            };
            if ui
                .add_enabled(!self.title.trim().is_empty(), Button::new(action))
                .clicked()
            {
                match session.show_lower_third(&self.title, &self.detail, self.fade_in) {
                    Ok(tally) => {
                        self.showing = Some((self.title.trim().to_owned(), tally));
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

#[test]
fn accesskit_title_fade_is_named_actionable_and_off_by_default() {
    use crate::accesskit_tests::{MIN_VIEWPORT, checkbox, field, render_at, within};
    let mut titles = Titles {
        title: "Encore".into(),
        detail: "Final song".into(),
        ..Default::default()
    };
    for expected in [false, true] {
        let tree = render_at(MIN_VIEWPORT, |ctx| {
            CentralPanel::default().show(ctx, |ui| titles.fields(ui));
        });
        field(&tree, "Artist or speaker", "Encore");
        field(&tree, "Song or description", "Final song");
        let label = "Fade title in over 200 ms";
        within(checkbox(&tree, label, expected), MIN_VIEWPORT, label);
        titles.fade_in = true;
    }
}
