//! Reduce the stream picture first. The movie and music encoders do not
//! consume these targets. Use media time so a burst of callbacks cannot
//! count as seconds of good network conditions.
const STEPS: [u32; 5] = [4_000_000, 3_000_000, 2_000_000, 1_250_000, 800_000];

#[derive(Default)]
pub struct VideoBudget {
    step: usize,
    changed: u64,
    healthy_since: Option<u64>,
}
impl VideoBudget {
    pub fn target(&self) -> u32 {
        STEPS[self.step]
    }

    /// Compare the newest video timestamp with media the socket has accepted.
    /// This measures local queue pressure, not audience playback.
    pub fn update(&mut self, newest_ms: u64, sent_ms: u64) -> u32 {
        let lag = newest_ms.saturating_sub(sent_ms);
        if lag <= 110 {
            let since = self.healthy_since.get_or_insert(newest_ms);
            if self.step > 0 && newest_ms.saturating_sub(*since) >= 8000 {
                self.step -= 1;
                self.changed = newest_ms;
                *since = newest_ms;
            }
        } else {
            self.healthy_since = None;
            if lag >= 220 && newest_ms.saturating_sub(self.changed) >= 300 {
                self.step = (self.step + if lag >= 480 { 2 } else { 1 }).min(STEPS.len() - 1);
                self.changed = newest_ms;
            }
        }
        self.target()
    }
}

#[test]
fn backs_off_first_and_requires_sustained_recovery() {
    let mut budget = VideoBudget::default();
    assert_eq!(budget.update(200, 0), 4_000_000);
    assert_eq!(budget.update(300, 60), 3_000_000);
    assert_eq!(budget.update(600, 80), 1_250_000);
    assert_eq!(budget.update(900, 80), 800_000);
    assert_eq!(budget.update(1500, 90), 800_000);
    assert_eq!(budget.update(1600, 1595), 800_000);
    assert_eq!(budget.update(9200, 9040), 800_000);
    assert_eq!(budget.update(9600, 9500), 800_000);
    assert_eq!(budget.update(17599, 17590), 800_000);
    assert_eq!(budget.update(17600, 17590), 1_250_000);
}
