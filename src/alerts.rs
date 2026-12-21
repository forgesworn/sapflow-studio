//! Use the fixed status strip on both desks. Never move a control under
//! the pointer, take keyboard focus or make a sound during a performance.
use super::*;
use studio_audio::{Alerts, Quiet, Report};

pub(super) fn review(alerts: Alerts) -> String {
    if alerts.waiting {
        return "No sustained sound detected. Check the WAV before using this take.".into();
    }
    let Some(last) = alerts.latest else {
        return String::new();
    };
    let count = match alerts.count {
        1 => "1 quiet passage".to_owned(),
        n => format!("{n} quiet passages"),
    };
    let file = match alerts.report {
        Report::Saved => "See Audio checks.txt in the take folder.",
        Report::Truncated => "Audio checks.txt is incomplete.",
        Report::Failed | Report::None => "Could not save the list of times.",
    };
    format!("{count} · Last at {}   ·   {file}", clock(last.start_ms))
}

/// Keep storage advice in the same fixed strip as the sound warnings.
pub(super) fn drive(ui: &mut Ui, drive: studio_audio::Drive) -> bool {
    let (message, short) = if drive.overflow {
        (
            "WAV buffer full   ·   Recording incomplete   ·   Keep Studio open to save earlier audio"
                .to_owned(),
            "Buffer full · WAV incomplete · Keep Studio open".to_owned(),
        )
    } else if drive.pending_ms >= 1000 {
        let seconds = drive.pending_ms as f64 / 1000.;
        (
            format!(
                "WAV buffering   ·   {seconds:.1} s waiting for the drive   ·   Keep Studio open"
            ),
            format!("WAV {seconds:.1} s behind · Keep Studio open"),
        )
    } else if let Some(seconds) = drive.low_seconds {
        let time = if seconds < 60 {
            "under 1 min".into()
        } else {
            format!("about {} min", seconds / 60)
        };
        (
            format!("Low space   ·   {time} of WAV left   ·   Check your backup recorder"),
            format!("Low space · {time} of WAV left"),
        )
    } else {
        return false;
    };
    warning_strip(ui, "CHECK DRIVE");
    let visible = if ui.available_width() < 560. {
        &short
    } else {
        &message
    };
    ui.add(Label::new(RichText::new(visible).color(INK).strong()).truncate())
        .on_hover_text(message);
    true
}

#[derive(Default)]
pub(super) struct Banner {
    dismissed: u64,
}

impl Banner {
    /// True when this takes the place of the normal footer.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        alerts: Alerts,
        ms: u64,
        stalled: bool,
        finished: bool,
    ) -> bool {
        if finished {
            if alerts.latest.is_none() && !alerts.waiting {
                return false;
            }
            tag(ui, "REVIEW AUDIO", GOLD);
            ui.add(Label::new(review(alerts)).truncate());
            return true;
        }
        if stalled {
            return warning(
                ui,
                "Audio input stalled",
                "Check the mixer connection.",
                "Check mixer cable",
            );
        }
        if alerts.waiting {
            return warning(
                ui,
                "No sound yet",
                "Check the mixer if the set has started.",
                "Check mixer",
            );
        }
        let Some(last) = alerts.latest else {
            return false;
        };
        if let Some(end) = last.recovered_ms {
            if self.dismissed == alerts.count {
                return false;
            }
            tag(ui, "SOUND RETURNED", TEAL);
            let detail = format!(
                "Review {:.1} s from {}",
                end.saturating_sub(last.start_ms) as f64 / 1000.,
                clock(last.start_ms)
            );
            let visible = if ui.available_width() < 272. {
                format!("From {}", clock(last.start_ms))
            } else {
                detail.clone()
            };
            ui.label(visible).on_hover_text(detail);
            if ui.small_button("Dismiss").clicked() {
                self.dismissed = alerts.count;
            }
            return true;
        }
        let (action, short) = match last.quiet {
            Quiet::Left => ("Check the left cable and pan.", "Check cable and pan"),
            Quiet::Right => ("Check the right cable and pan.", "Check cable and pan"),
            Quiet::Both | Quiet::Mono => {
                ("Check the mixer output and mute.", "Check mixer and mute")
            }
        };
        warning(
            ui,
            side(last.quiet),
            &format!(
                "·   Warning for {} s   ·   {action}",
                ms.saturating_sub(last.start_ms) / 1000
            ),
            short,
        )
    }
}

fn side(quiet: Quiet) -> &'static str {
    match quiet {
        Quiet::Left => "Left channel quiet",
        Quiet::Right => "Right channel quiet",
        Quiet::Both => "Both channels quiet",
        Quiet::Mono => "Mono input quiet",
    }
}

/// The independent desk may already have painted the master, backup and
/// channel states. Colour only the remaining strip, leaving those untouched.
fn warning_strip(ui: &mut Ui, label: &str) {
    let mut area = ui.max_rect().expand2(vec2(15., 0.));
    let start = ui.available_rect_before_wrap().left();
    if start > ui.max_rect().left() {
        area.min.x = start;
        ui.add_space(8.);
    }
    ui.painter().rect_filled(area, 0, GOLD);
    if ui.available_width() >= 450. {
        ui.label(RichText::new(label).monospace().color(INK).strong());
        ui.separator();
    }
}

fn warning(ui: &mut Ui, title: &str, detail: &str, short: &str) -> bool {
    warning_strip(ui, "CHECK AUDIO");
    ui.label(RichText::new(title).size(16.).strong().color(INK));
    let visible = if ui.available_width() < 365. {
        short
    } else {
        detail
    };
    ui.add(Label::new(RichText::new(visible).color(INK)).truncate())
        .on_hover_text(detail);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use studio_audio::Warning;

    #[test]
    fn warning_stays_in_the_status_strip_and_only_recovery_can_be_dismissed() {
        let ctx = Context::default();
        let _ = Studio::new(&ctx);
        let mut banner = Banner::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(930., 580.));
        let mut draw = |alerts: Alerts, stalled, finished, events| {
            let mut labels = Vec::new();
            let out = ctx.run(
                RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    TopBottomPanel::bottom("status")
                        .exact_height(30.)
                        .frame(Frame::NONE.inner_margin(Margin::symmetric(15, 0)))
                        .show(ctx, |ui| {
                            ui.horizontal_centered(|ui| {
                                banner.show(ui, alerts, 4050, stalled, finished);
                            });
                        });
                },
            );
            for shape in out.shapes {
                if let epaint::Shape::Text(text) = shape.shape {
                    let bounds = Rect::from_min_size(text.pos, text.galley.size());
                    assert!(
                        bounds.top() >= 550.
                            && screen.contains_rect(bounds)
                            && shape.clip_rect.contains_rect(bounds),
                        "{:?} {bounds:?}",
                        text.galley.text()
                    );
                    labels.push((text.galley.text().to_owned(), bounds.center()));
                }
            }
            labels
        };
        let waiting = Alerts {
            waiting: true,
            ..Default::default()
        };
        assert!(
            draw(waiting, false, false, vec![])
                .iter()
                .any(|(text, _)| text == "No sound yet")
        );
        assert!(review(waiting).contains("No sustained sound"));
        let mut status = Alerts {
            waiting: false,
            count: 1,
            latest: Some(Warning {
                quiet: Quiet::Left,
                start_ms: 1000,
                recovered_ms: None,
            }),
            report: Report::None,
        };
        let active = draw(status, false, false, vec![]);
        assert!(active.iter().any(|(text, _)| text == "Left channel quiet"));
        assert!(!active.iter().any(|(text, _)| text == "Dismiss"));
        status.latest.as_mut().unwrap().recovered_ms = Some(3000);
        assert!(
            draw(status, true, false, vec![])
                .iter()
                .any(|(text, _)| text == "Audio input stalled")
        );
        let recovered = draw(status, false, false, vec![]);
        assert!(
            recovered
                .iter()
                .any(|(text, _)| text.contains("2.0 s from 00:00:01"))
        );
        let pos = recovered
            .iter()
            .find(|(text, _)| text == "Dismiss")
            .unwrap()
            .1;
        draw(status, false, false, vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            draw(
                status,
                false,
                false,
                vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        assert!(draw(status, false, false, vec![]).is_empty());
        status.count = 2;
        assert!(!draw(status, false, false, vec![]).is_empty());
        status.report = Report::Saved;
        assert!(
            draw(status, false, true, vec![])
                .iter()
                .any(|(text, _)| text.contains("Audio checks.txt"))
        );
        status.report = Report::Failed;
        assert!(review(status).contains("Could not save"));
    }
}
