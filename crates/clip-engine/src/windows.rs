//! Which of the connected programs are windows. Others only listen, to know when a game runs.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use clip_core::Command;
use clip_shared::{ClientId, Received};

#[derive(Clone, Default)]
pub struct Windows(Arc<Mutex<HashSet<ClientId>>>);

impl Windows {
    /// Everybody is a window until they send `Command::Listen`.
    pub fn follow(&self, r: &Received) {
        let mut open = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match r {
            Received::Connected(id) => {
                open.insert(*id);
            }
            Received::Command(id, Command::Listen) | Received::Disconnected(id) => {
                open.remove(id);
            }
            Received::Command(..) => {}
        }
    }

    pub fn any(&self) -> bool {
        !self.0.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listener_is_not_a_window() {
        let windows = Windows::default();
        windows.follow(&Received::Connected(1));
        windows.follow(&Received::Command(1, Command::Listen));
        assert!(!windows.any());
        windows.follow(&Received::Connected(2));
        windows.follow(&Received::Command(2, Command::GetStatus));
        windows.follow(&Received::Disconnected(1));
        assert!(windows.any());
        windows.follow(&Received::Disconnected(2));
        assert!(!windows.any());
    }
}
