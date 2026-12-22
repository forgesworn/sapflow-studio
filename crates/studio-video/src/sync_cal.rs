//! Pre-take static A/V lip-sync calibrator using the pattern flash + audio pulse.

/// Measures static audio-vs-video capture offset from repeated optical flash
/// and audio pulse pairs in preview before recording starts.
#[derive(Clone, Debug)]
pub struct SyncCalibrator {
    baseline_luma: f32,
    luma_init: bool,
    in_flash: bool,
    last_flash_ms: Option<u64>,
    in_pulse: bool,
    last_pulse_ms: Option<u64>,
    pending_flash_ms: Option<u64>,
    pending_pulse_ms: Option<u64>,
    samples_ms: Vec<i32>,
}

impl Default for SyncCalibrator {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncCalibrator {
    pub const REQUIRED_SAMPLES: usize = 3;
    pub const MAX_SAMPLES: usize = 5;

    pub fn new() -> Self {
        Self {
            baseline_luma: 0.0,
            luma_init: false,
            in_flash: false,
            last_flash_ms: None,
            in_pulse: false,
            last_pulse_ms: None,
            pending_flash_ms: None,
            pending_pulse_ms: None,
            samples_ms: Vec::with_capacity(Self::MAX_SAMPLES),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn sample_count(&self) -> usize {
        self.samples_ms.len()
    }

    /// Once >= 3 flash/pulse pairs have been recorded, returns the median static
    /// video timestamp shift (ms) needed to align video to the master audio clock.
    pub fn measured_offset_ms(&self) -> Option<i32> {
        if self.samples_ms.len() < Self::REQUIRED_SAMPLES {
            return None;
        }
        let mut sorted = self.samples_ms.clone();
        sorted.sort_unstable();
        Some(sorted[sorted.len() / 2])
    }

    /// Observe one preview RGBA frame (`640x360`) and current peak audio level (`0..=32768`).
    pub fn observe(&mut self, now_ms: u64, preview_rgba: &[u8], audio_peak: i64) {
        if self.samples_ms.len() >= Self::MAX_SAMPLES {
            return;
        }
        let luma = top_left_luma(preview_rgba);
        if let Some(luma) = luma {
            if !self.luma_init {
                self.baseline_luma = luma;
                self.luma_init = true;
            } else if !self.in_flash && luma < self.baseline_luma + 30.0 {
                self.baseline_luma = self.baseline_luma * 0.9 + luma * 0.1;
            }
            let high = luma >= self.baseline_luma + 60.0 || luma >= 230.0;
            if high && !self.in_flash {
                self.in_flash = true;
                if self
                    .last_flash_ms
                    .is_none_or(|prev| now_ms.saturating_sub(prev) >= 250)
                {
                    self.last_flash_ms = Some(now_ms);
                    self.pending_flash_ms = Some(now_ms);
                }
            } else if !high && luma < self.baseline_luma + 30.0 && luma < 200.0 {
                self.in_flash = false;
            }
        }

        let pulse_high = audio_peak >= 8_000;
        if pulse_high && !self.in_pulse {
            self.in_pulse = true;
            if self
                .last_pulse_ms
                .is_none_or(|prev| now_ms.saturating_sub(prev) >= 250)
            {
                self.last_pulse_ms = Some(now_ms);
                self.pending_pulse_ms = Some(now_ms);
            }
        } else if audio_peak < 4_000 {
            self.in_pulse = false;
        }

        if let (Some(f_ms), Some(p_ms)) = (self.pending_flash_ms, self.pending_pulse_ms) {
            let delta = (p_ms as i64) - (f_ms as i64);
            if delta.abs() <= 500 {
                self.samples_ms.push(delta.clamp(-500, 500) as i32);
                self.pending_flash_ms = None;
                self.pending_pulse_ms = None;
            } else if f_ms < p_ms {
                self.pending_flash_ms = None;
            } else {
                self.pending_pulse_ms = None;
            }
        }
    }
}

fn top_left_luma(preview_rgba: &[u8]) -> Option<f32> {
    let row_bytes = crate::PREVIEW_SIZE[0] * 4;
    if preview_rgba.len() < row_bytes * 64 {
        return None;
    }
    let mut sum = 0u64;
    let mut count = 0u64;
    for y in (4..60).step_by(2) {
        let row = &preview_rgba[y * row_bytes..(y + 1) * row_bytes];
        for x in (4..60).step_by(2) {
            let px = &row[x * 4..x * 4 + 3];
            sum += u64::from(px[0]) + u64::from(px[1]) + u64::from(px[2]);
            count += 3;
        }
    }
    (count > 0).then(|| (sum as f32) / (count as f32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_preview(bright: u8) -> Vec<u8> {
        vec![bright; crate::PREVIEW_BYTES]
    }

    #[test]
    fn measures_zero_positive_and_negative_flash_pulse_offsets_by_median() {
        for expected_offset in [0i32, 67, -100] {
            let mut cal = SyncCalibrator::new();
            let dark = make_preview(30);
            let flash = make_preview(250);
            for cycle in 0..4u64 {
                let base = cycle * 1_000 + 200;
                let flash_at = base;
                let pulse_at = (base as i64 + i64::from(expected_offset)) as u64;
                for t in (base - 150..=base + 200).step_by(1) {
                    let vid = if t >= flash_at && t < flash_at + 40 {
                        &flash
                    } else {
                        &dark
                    };
                    let peak = if t >= pulse_at && t < pulse_at + 40 {
                        20_000
                    } else {
                        500
                    };
                    cal.observe(t, vid, peak);
                }
            }
            assert!(cal.sample_count() >= SyncCalibrator::REQUIRED_SAMPLES);
            assert_eq!(cal.measured_offset_ms(), Some(expected_offset));
        }
    }
}
