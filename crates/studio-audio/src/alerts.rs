//! Watch the actual WAV timeline, including part changes. The recorder only
//! keeps times and channel numbers. No extra disk work until the WAV is closed.
use crate::Format;
use std::io::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quiet {
    Left,
    Right,
    Both,
    Mono,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Warning {
    /// Current quiet channels, or the last ones before recovery.
    pub quiet: Quiet,
    pub start_ms: u64,
    pub recovered_ms: Option<u64>,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    #[default]
    None,
    Saved,
    Truncated,
    Failed,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alerts {
    /// A long silent start is advice, not a dropout in the review file.
    pub waiting: bool,
    pub count: u64,
    pub latest: Option<Warning>,
    pub report: Report,
}

#[derive(Default)]
struct Channel {
    low: u8,
    high: u8,
    quiet: bool,
    entry: Option<usize>,
}

struct Span {
    channel: &'static str,
    start: u64,
    end: Option<u64>,
}

// Over five hours even in the pathological case of both sides dropping
// out every 1.3 s. The live warning and total continue past this limit.
const MAX_SPANS: usize = 32768;

#[derive(Default)]
pub(crate) struct Watch {
    pub alerts: Alerts,
    channels: [Channel; 2],
    armed: bool,
    energy: [f64; 2],
    frames: u64,
    windows: u64,
    spans: Vec<Span>,
    truncated: bool,
}

impl Watch {
    pub fn observe(&mut self, format: Format, mut samples: &[f32]) {
        let channels = usize::from(format.channels);
        let rate = u64::from(format.rate);
        while !samples.is_empty() {
            // Use the absolute boundary so even non-round rates cannot drift.
            let next = (self.windows + 1) * rate / 10;
            let frames = (samples.len() / channels).min((next - self.frames) as usize);
            let (block, rest) = samples.split_at(frames * channels);
            for frame in block.chunks_exact(channels) {
                for (power, value) in self.energy.iter_mut().zip(frame) {
                    *power += f64::from(*value).powi(2);
                }
            }
            samples = rest;
            self.frames += frames as u64;
            if self.frames == next {
                self.window(channels, (next - self.windows * rate / 10) as f64);
                self.energy = [0.; 2];
                self.windows += 1;
            }
        }
    }

    fn window(&mut self, channels: usize, frames: f64) {
        // Require a second below -60 dBFS RMS. Three consecutive windows
        // above -54 dBFS arm the take or confirm a return. Ignore clicks,
        // modest fades and an unplayed intro. Mono has no right channel.
        for (ch, power) in self.channels[..channels].iter_mut().zip(self.energy) {
            ch.low = if power < frames * 0.001f64.powi(2) {
                (ch.low + 1).min(10)
            } else {
                0
            };
            ch.high = if power >= frames * 0.002f64.powi(2) {
                (ch.high + 1).min(3)
            } else {
                0
            };
            self.armed |= ch.high == 3;
        }
        self.alerts.waiting = !self.armed && self.windows + 1 >= 50;
        if !self.armed {
            // Include the start of the first sustained signal, but never
            // count a silent lead-in against a missing stereo channel.
            for ch in &mut self.channels {
                ch.low = ch.low.min(2);
            }
            return;
        }

        let now = (self.windows + 1) * 100;
        for (i, ch) in self.channels[..channels].iter_mut().enumerate() {
            if ch.low == 10 && !ch.quiet {
                ch.quiet = true;
                if self.spans.len() < MAX_SPANS {
                    ch.entry = Some(self.spans.len());
                    self.spans.push(Span {
                        channel: if channels == 1 {
                            "Mono"
                        } else {
                            ["Left", "Right"][i]
                        },
                        start: now - 1000,
                        end: None,
                    });
                } else {
                    self.truncated = true;
                }
            } else if ch.high == 3 && ch.quiet {
                ch.quiet = false;
                if let Some(index) = ch.entry.take() {
                    self.spans[index].end = Some(now - 300);
                }
            }
        }
        let quiet = match (self.channels[0].quiet, self.channels[1].quiet) {
            (true, true) => Quiet::Both,
            (true, false) if channels == 1 => Quiet::Mono,
            (true, false) => Quiet::Left,
            (false, true) => Quiet::Right,
            (false, false) => {
                if let Some(warning) = &mut self.alerts.latest {
                    warning.recovered_ms.get_or_insert(now - 300);
                }
                return;
            }
        };
        // Overlapping channel losses form one incident on the desk. Retain
        // individual channel times for review even if the UI was asleep.
        match &mut self.alerts.latest {
            Some(warning) if warning.recovered_ms.is_none() => warning.quiet = quiet,
            latest => {
                self.alerts.count += 1;
                *latest = Some(Warning {
                    quiet,
                    start_ms: now - 1000,
                    recovered_ms: None,
                });
            }
        }
    }

    pub fn save(&self, file: std::fs::File, part_ms: u64) -> io::Result<Report> {
        let mut out = io::BufWriter::new(file);
        writeln!(
            out,
            "Quiet passages in the 24-bit WAV · times from the start of the take"
        )?;
        writeln!(
            out,
            "Listen from the times below. Pauses and hard pans can be intentional."
        )?;
        writeln!(out, "Part\tWithin part\tIn take\tSound back\tChannel")?;
        for span in &self.spans {
            writeln!(
                out,
                "{:03}\t{}\t{}\t{}\t{}",
                span.start / part_ms + 1,
                timestamp(span.start % part_ms),
                timestamp(span.start),
                span.end.map_or_else(|| "Unconfirmed".into(), timestamp),
                span.channel
            )?;
        }
        if self.truncated {
            writeln!(out, "List full. Later passages are missing.")?;
        }
        out.flush()?;
        out.get_ref().sync_all()?;
        Ok(if self.truncated {
            Report::Truncated
        } else {
            Report::Saved
        })
    }
}

fn timestamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{}",
        ms / 3600000,
        ms / 60000 % 60,
        ms / 1000 % 60,
        ms / 100 % 10
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(watch: &mut Watch, format: Format, levels: [f32; 2], tenths: u64) {
        let until = (watch.windows + tenths) * u64::from(format.rate) / 10;
        let channels = usize::from(format.channels);
        let block: Vec<_> = levels[..channels]
            .iter()
            .copied()
            .cycle()
            .take(751 * channels)
            .collect();
        while watch.frames < until {
            let n = (until - watch.frames).min(751) as usize;
            watch.observe(format, &block[..n * channels]);
        }
    }

    #[test]
    fn brief_pauses_and_clicks_do_not_arm_trigger_or_clear_the_warning() {
        for rate in [8000, 44100, 48000, 48001, 96000, 192000] {
            let mut watch = Watch::default();
            let format = Format { rate, channels: 2 };
            let play = |w: &mut Watch, levels, n| play(w, format, levels, n);
            play(&mut watch, [0.; 2], 30);
            play(&mut watch, [0.5; 2], 1);
            play(&mut watch, [0.; 2], 19);
            assert!(watch.alerts.waiting && watch.alerts.latest.is_none());
            play(&mut watch, [0.5, 0.25], 10);
            assert!(!watch.alerts.waiting);
            play(&mut watch, [0.; 2], 9);
            play(&mut watch, [0.0015; 2], 11);
            play(&mut watch, [0.5, 0.0005], 9);
            assert_eq!(watch.alerts, Alerts::default());
            play(&mut watch, [0.5, 0.0005], 1);
            let mut warning = Warning {
                quiet: Quiet::Right,
                start_ms: 8000,
                recovered_ms: None,
            };
            assert_eq!(watch.alerts.latest, Some(warning));
            play(&mut watch, [0.5; 2], 1);
            play(&mut watch, [0.0015; 2], 5);
            play(&mut watch, [0.5; 2], 2);
            assert_eq!(watch.alerts.latest, Some(warning));
            play(&mut watch, [0.5; 2], 1);
            warning.recovered_ms = Some(9600);
            assert_eq!(watch.alerts.latest, Some(warning));
            assert_eq!(watch.alerts.count, 1);
        }
    }

    #[test]
    fn overlapping_losses_and_a_second_incident_survive_missing_ui_updates() {
        let mut w = Watch::default();
        let fmt = Format {
            rate: 48000,
            channels: 2,
        };
        play(&mut w, fmt, [0.2, 0.1], 5);
        play(&mut w, fmt, [0., 0.1], 10);
        assert_eq!(w.alerts.latest.unwrap().quiet, Quiet::Left);
        play(&mut w, fmt, [0.; 2], 10);
        assert_eq!(w.alerts.latest.unwrap().quiet, Quiet::Both);
        play(&mut w, fmt, [0.2, 0.], 3);
        assert_eq!(w.alerts.latest.unwrap().quiet, Quiet::Right);
        play(&mut w, fmt, [0.2, 0.1], 3);
        assert_eq!(w.alerts.count, 1);
        assert_eq!(w.alerts.latest.unwrap().recovered_ms, Some(2800));
        play(&mut w, fmt, [0.; 2], 12);
        assert_eq!(w.alerts.count, 2);
        assert_eq!(
            w.alerts.latest,
            Some(Warning {
                quiet: Quiet::Both,
                start_ms: 3100,
                recovered_ms: None
            })
        );
        assert_eq!(w.spans.len(), 4);
        assert_eq!((w.spans[0].start, w.spans[0].end), (500, Some(2500)));
        assert_eq!((w.spans[1].start, w.spans[1].end), (1500, Some(2800)));
    }

    #[test]
    fn mono_and_a_missing_side_from_the_start_are_distinct() {
        for channels in [1, 2] {
            let mut w = Watch::default();
            let format = Format {
                rate: 44100,
                channels,
            };
            play(&mut w, format, [0.25, 0.], 20);
            if channels == 1 {
                assert_eq!(w.alerts, Alerts::default());
                play(&mut w, format, [0.; 2], 10);
                assert_eq!(w.alerts.latest.unwrap().quiet, Quiet::Mono);
            } else {
                assert_eq!(w.alerts.latest.unwrap().quiet, Quiet::Right);
                assert_eq!(w.alerts.latest.unwrap().start_ms, 0);
            }
        }
    }
}
