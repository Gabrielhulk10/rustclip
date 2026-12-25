//! Keeps the uploads of all friends together under one speed.

use std::time::Duration;

use tokio::sync::{watch, Mutex};
use tokio::time::Instant;

#[derive(Clone, Copy)]
struct Rule {
    limit: u64,
    paused: bool,
}

pub struct Pace {
    rule: watch::Sender<Rule>,
    /// When the next piece may leave.
    next: Mutex<Instant>,
}

impl Pace {
    pub fn new(limit: u64) -> Self {
        Self { rule: watch::Sender::new(Rule { limit, paused: false }), next: Mutex::new(Instant::now()) }
    }

    pub fn set_limit(&self, limit: u64) {
        self.rule.send_modify(|r| r.limit = limit);
    }

    pub fn set_paused(&self, paused: bool) {
        self.rule.send_modify(|r| r.paused = paused);
    }

    pub fn is_paused(&self) -> bool {
        self.rule.borrow().paused
    }

    /// Waits until `bytes` more may be sent.
    pub async fn wait(&self, bytes: usize) {
        let mut rule = self.rule.subscribe();
        // The sender lives as long as `self`, so waiting cannot fail.
        let limit = rule.wait_for(|r| !r.paused).await.map_or(0, |r| r.limit);
        if limit == 0 {
            return;
        }
        let at = {
            let mut next = self.next.lock().await;
            let at = (*next).max(Instant::now());
            *next = at + Duration::from_secs_f64(bytes as f64 / limit as f64);
            at
        };
        tokio::time::sleep_until(at).await;
    }
}
