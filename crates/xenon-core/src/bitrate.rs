use std::time::{Duration, Instant};

pub const FLOOR_KBPS: u32 = 1_500;
pub const RECOVERY: Duration = Duration::from_secs(5);
const DROP_SPACING: Duration = Duration::from_secs(1);

/// Drops the bitrate fast when the link backs up and raises it slowly once it
/// is clear again, never above the chosen target.
#[derive(Debug, Clone, Copy)]
pub struct AdaptiveBitrate {
    target: u32,
    current: u32,
    last_change: Instant,
}

impl AdaptiveBitrate {
    pub fn new(target_kbps: u32, now: Instant) -> Self {
        Self {
            target: target_kbps,
            current: target_kbps,
            last_change: now,
        }
    }

    pub fn target(&self) -> u32 {
        self.target
    }

    pub fn current(&self) -> u32 {
        self.current
    }

    pub fn set_target(&mut self, target_kbps: u32, now: Instant) {
        if target_kbps != self.target {
            *self = Self::new(target_kbps, now);
        }
    }

    pub fn update(&mut self, congested: bool, adaptive: bool, now: Instant) -> u32 {
        let since_change = now.duration_since(self.last_change);
        if !adaptive {
            self.current = self.target;
        } else if congested {
            if self.current == self.target || since_change >= DROP_SPACING {
                let floor = FLOOR_KBPS.min(self.target);
                self.current = (self.current / 4 * 3).max(floor);
                self.last_change = now;
            }
        } else if self.current < self.target && since_change >= RECOVERY {
            let raised = self.current + (self.current / 10).max(1);
            self.current = raised.min(self.target);
            self.last_change = now;
        }
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_on_congestion_and_recovers_slowly_up_to_the_target() {
        let start = Instant::now();
        let mut abr = AdaptiveBitrate::new(12_000, start);
        assert_eq!(abr.update(false, true, start), 12_000);
        assert_eq!(abr.update(true, true, start), 9_000);
        assert_eq!(
            abr.update(true, true, start + Duration::from_millis(200)),
            9_000,
            "drops are spaced out"
        );
        assert_eq!(abr.update(true, true, start + DROP_SPACING), 6_750);
        let calm = start + DROP_SPACING;
        assert_eq!(
            abr.update(false, true, calm + Duration::from_secs(4)),
            6_750
        );
        assert_eq!(abr.update(false, true, calm + RECOVERY), 7_425);
        let mut now = calm + RECOVERY;
        for _ in 0..20 {
            now += RECOVERY;
            abr.update(false, true, now);
        }
        assert_eq!(abr.current(), 12_000, "capped at the target");
    }

    #[test]
    fn never_drops_below_the_floor() {
        let mut now = Instant::now();
        let mut abr = AdaptiveBitrate::new(4_000, now);
        for _ in 0..10 {
            now += DROP_SPACING;
            abr.update(true, true, now);
        }
        assert_eq!(abr.current(), FLOOR_KBPS);

        let mut tiny = AdaptiveBitrate::new(1_000, now);
        assert_eq!(
            tiny.update(true, true, now),
            1_000,
            "floor never exceeds the target"
        );
    }

    #[test]
    fn off_means_the_chosen_bitrate() {
        let now = Instant::now();
        let mut abr = AdaptiveBitrate::new(8_000, now);
        assert_eq!(abr.update(true, false, now), 8_000);
        abr.update(true, true, now);
        assert_eq!(
            abr.update(false, false, now),
            8_000,
            "turning it off restores"
        );
    }

    #[test]
    fn a_new_target_starts_fresh() {
        let now = Instant::now();
        let mut abr = AdaptiveBitrate::new(8_000, now);
        abr.update(true, true, now);
        abr.set_target(20_000, now);
        assert_eq!(abr.current(), 20_000);
        abr.set_target(20_000, now + Duration::from_secs(1));
        assert_eq!(abr.target(), 20_000);
    }
}
