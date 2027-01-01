use std::time::{Duration, Instant};

use clip_core::Ticks;
use clip_lang::{say, t};

use crate::{Highlight, Options, AFTER, BEFORE};

/// Something the player did, as told by a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Moment {
    Kill,
    /// The game itself counted this many kills in a row.
    Streak(u32),
    Goal,
    Win,
    Death,
    /// With its own name.
    Special(String),
}

impl Moment {
    pub fn wanted(&self, options: &Options) -> bool {
        match self {
            Moment::Kill | Moment::Streak(_) => options.kills,
            Moment::Goal => options.goals,
            Moment::Win => options.wins,
            Moment::Death => options.deaths,
            Moment::Special(_) => options.special,
        }
    }
}

/// Events close together, which become one clip.
#[derive(Debug)]
pub struct Burst {
    first: Instant,
    last: Instant,
    kills: u32,
    goals: u32,
    win: bool,
    death: bool,
    special: Option<String>,
}

impl Burst {
    pub fn new(now: Instant) -> Self {
        Self { first: now, last: now, kills: 0, goals: 0, win: false, death: false, special: None }
    }

    pub fn add(&mut self, moment: Moment, now: Instant) {
        self.last = now;
        match moment {
            Moment::Kill => self.kills += 1,
            Moment::Streak(n) => self.kills = self.kills.max(n),
            Moment::Goal => self.goals += 1,
            Moment::Win => self.win = true,
            Moment::Death => self.death = true,
            // The newest is the best one: an ace comes after the kills, a pentakill after them all.
            Moment::Special(name) => self.special = Some(name),
        }
    }

    /// Nothing for a while, or the first event is about to leave the replay.
    pub fn is_over(&self, now: Instant, replay: Duration) -> bool {
        now >= self.last + AFTER
            || now + Duration::from_secs(1) >= self.first + replay.saturating_sub(BEFORE).max(AFTER)
    }

    pub fn finish(self, now: Instant, options: &Options) -> Option<Highlight> {
        let label = self.label(options.min_kills)?;
        let length = (now - self.first + BEFORE).min(options.replay);
        Some(Highlight { label, length: Ticks::try_from(length.as_nanos() / 100).unwrap_or(Ticks::MAX) })
    }

    fn label(&self, min_kills: u32) -> Option<String> {
        let enough = self.kills >= min_kills.max(1);
        let main = match (&self.special, self.kills, self.goals) {
            (Some(name), ..) => Some(name.clone()),
            (None, n, _) if enough => Some(match n {
                1 => t("Uccisione").into(),
                2 => t("Doppia uccisione").into(),
                3 => t("Tripla uccisione").into(),
                4 => t("Quadrupla uccisione").into(),
                n => say!("{n} uccisioni", n),
            }),
            (None, _, 1) => Some(t("Gol").into()),
            (None, _, n) if n > 1 => Some(say!("{n} gol", n)),
            _ => None,
        };
        match (main, self.win) {
            (Some(main), true) => Some(say!("{main} e vittoria", main)),
            (None, true) => Some(t("Vittoria").into()),
            (Some(main), false) => Some(main),
            (None, false) => self.death.then(|| t("Morte").into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: Duration = Duration::from_secs(1);

    fn clip(moments: &[(u32, Moment)], options: &Options) -> Option<Highlight> {
        let start = Instant::now();
        let mut burst = Burst::new(start + moments[0].0 * SEC);
        for (at, m) in moments {
            burst.add(m.clone(), start + *at * SEC);
        }
        let end = start + moments.last().unwrap().0 * SEC + AFTER;
        assert!(burst.is_over(end, options.replay));
        burst.finish(end, options)
    }

    #[test]
    fn close_events_are_one_clip() {
        let c =
            clip(&[(0, Moment::Kill), (5, Moment::Kill), (11, Moment::Kill), (12, Moment::Win)], &Options::default());
        let c = c.unwrap();
        assert_eq!(c.label, "Tripla uccisione e vittoria");
        assert_eq!(c.length, (12 + 8 + 15) * clip_core::TICKS_PER_SEC);
    }

    #[test]
    fn single_kills_can_be_left_out() {
        let two = Options { min_kills: 2, ..Options::default() };
        assert_eq!(clip(&[(0, Moment::Kill)], &two), None);
        assert_eq!(clip(&[(0, Moment::Kill), (1, Moment::Win)], &two).unwrap().label, "Vittoria");
        assert_eq!(clip(&[(0, Moment::Kill), (1, Moment::Kill)], &two).unwrap().label, "Doppia uccisione");
    }

    #[test]
    fn a_streak_counted_by_the_game_is_not_added_to_the_kills() {
        let c = clip(&[(0, Moment::Kill), (3, Moment::Kill), (3, Moment::Streak(2))], &Options::default());
        assert_eq!(c.unwrap().label, "Doppia uccisione");
    }

    #[test]
    fn a_long_fight_is_cut_before_its_start_leaves_the_replay() {
        let start = Instant::now();
        let mut burst = Burst::new(start);
        burst.add(Moment::Kill, start + 40 * SEC);
        assert!(!burst.is_over(start + 43 * SEC, 60 * SEC));
        assert!(burst.is_over(start + 44 * SEC, 60 * SEC));
        assert!(burst.finish(start + 44 * SEC, &Options::default()).unwrap().length <= 60 * clip_core::TICKS_PER_SEC);
    }
}
