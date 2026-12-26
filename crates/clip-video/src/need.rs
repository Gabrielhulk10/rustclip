//! How many pictures the encoder really needs at the same time.

use clip_core::{Ticks, TICKS_PER_SEC};

/// Long enough that a game with a slow moment every few seconds keeps its pictures.
const PERIOD: Ticks = 30 * TICKS_PER_SEC;

#[derive(Debug, Default)]
pub struct Need {
    most: usize,
    since: Option<Ticks>,
}

impl Need {
    /// Takes the number in use now. At the end of each period it gives the most used at once.
    pub fn see(&mut self, used: usize, t: Ticks) -> Option<usize> {
        self.most = self.most.max(used);
        if t - *self.since.get_or_insert(t) < PERIOD {
            return None;
        }
        self.since = Some(t);
        Some(std::mem::take(&mut self.most))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_moment_is_forgotten_after_a_period_without_others() {
        let mut need = Need::default();
        let mut found = Vec::new();
        for second in 0..=90 {
            let used = if second == 10 { 7 } else { 2 };
            found.extend(need.see(used, second * TICKS_PER_SEC));
        }
        assert_eq!(found, [7, 2, 2]);
    }

    #[test]
    fn frequent_slow_moments_keep_their_pictures() {
        let mut need = Need::default();
        let used = |second| if second % 20 == 0 { 5 } else { 2 };
        let found: Vec<_> = (0..=120).filter_map(|s| need.see(used(s), s * TICKS_PER_SEC)).collect();
        assert_eq!(found, [5, 5, 5, 5]);
    }
}
