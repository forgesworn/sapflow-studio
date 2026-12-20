//! Choosing a workflow never opens an input, arms a take or contacts a server.
use super::*;

#[derive(Clone, Copy)]
enum Workflow {
    Gig,
    Podcast,
    Broadcast,
    Repair,
}

impl Workflow {
    const ALL: [Self; 4] = [Self::Gig, Self::Podcast, Self::Broadcast, Self::Repair];

    fn labels(self) -> (&'static str, &'static str, Color32) {
        match self {
            Self::Gig => (
                "Gig",
                "Route the mixer, test both drives and rehearse privately.",
                TEAL,
            ),
            Self::Podcast => (
                "Podcast",
                "Record a 24-bit WAV, monitor levels and mark chapters.",
                BLUE,
            ),
            Self::Broadcast => (
                "Broadcast",
                "Check the cameras, stream destination and audience sound.",
                GOLD,
            ),
            Self::Repair => (
                "Repair a WAV",
                "Inspect a damaged take and recover to a new file.",
                TEXT,
            ),
        }
    }
}

impl Studio {
    pub(super) fn choose_session(&mut self, ctx: &Context) {
        let mut choice = None;
        let mut cancel = false;
        let modal = Modal::new(Id::new("choose-session")).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 68.).clamp(360., 544.));
            ui.horizontal(|ui| {
                logo(ui);
                ui.label(RichText::new("Start a session").size(23.).strong());
            });
            ui.add_space(6.);
            for workflow in Workflow::ALL {
                let (name, detail, colour) = workflow.labels();
                let mut label = text::LayoutJob::default();
                label.append(
                    name,
                    0.,
                    TextFormat::simple(FontId::proportional(18.), colour),
                );
                label.append(
                    &format!("\n{detail}"),
                    0.,
                    TextFormat::simple(FontId::proportional(14.), TEXT),
                );
                let response = ui.add_sized(
                    [ui.available_width(), 67.],
                    Button::new(label).wrap().right_text("  ›").corner_radius(7),
                );
                if response.clicked() {
                    choice = Some(workflow);
                }
            }
            ui.add_space(4.);
            ui.horizontal(|ui| {
                cancel = ui.button("Cancel").clicked();
                ui.colored_label(DIM, "You decide when to record or go live.");
            });
        });
        if let Some(workflow) = choice {
            if self.monitor.is_some()
                || self.audio.session.is_some()
                || self.audio.recovering()
                || self.capture.is_some()
            {
                return;
            }
            match workflow {
                Workflow::Gig => self.camera = Some(camera::Camera::for_mode(camera::Mode::Gig)),
                Workflow::Broadcast => {
                    self.camera = Some(camera::Camera::for_mode(camera::Mode::Broadcast))
                }
                Workflow::Podcast => self.dialog = Some(Dialog::Audio),
                Workflow::Repair => self.dialog = Some(Dialog::Repair),
            }
        } else if !cancel && !modal.should_close() {
            self.dialog = Some(Dialog::Start);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_choices_are_visible_before_opening_devices() {
        for size in [vec2(930., 580.), vec2(1920., 1080.), vec2(3840., 2160.)] {
            let ctx = Context::default();
            let rect = Rect::from_min_size(Pos2::ZERO, size);
            let mut app = Studio::new(&ctx);
            app.dialog = Some(Dialog::Start);
            let mut render = || {
                ctx.run(
                    RawInput {
                        screen_rect: Some(rect),
                        ..Default::default()
                    },
                    |ctx| app.modal(ctx),
                )
            };
            let _ = render();
            let _ = render();
            let painted = render();
            for workflow in Workflow::ALL {
                let (name, detail, _) = workflow.labels();
                assert!(
                    painted.shapes.iter().any(|item| {
                        if let Shape::Text(t) = &item.shape
                            && t.galley.text().starts_with(name)
                            && t.galley.text().contains(detail)
                        {
                            let bounds = Rect::from_min_size(t.pos, t.galley.size());
                            rect.contains_rect(bounds) && item.clip_rect.contains_rect(bounds)
                        } else {
                            false
                        }
                    }),
                    "{name} at {size:?}"
                );
            }
            assert!(app.camera.is_none() && app.monitor.is_none() && app.audio.session.is_none());
        }
    }
}
