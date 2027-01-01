//! Number formats for the tray and the notifications.
#![cfg_attr(not(windows), allow(dead_code))]

use clip_core::{Ticks, TICKS_PER_SEC};
use clip_lang::t;

/// `00:42`, or `1:02:03` from one hour up.
pub fn clock(t: Ticks) -> String {
    let s = t.max(0) / TICKS_PER_SEC;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// `38,4 MB`, `1,2 GB`.
pub fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.0;
    let s = if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else {
        format!("{mb:.1} MB")
    };
    s.replace('.', t(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_and_size() {
        assert_eq!(clock(42 * TICKS_PER_SEC + 9), "00:42");
        assert_eq!(clock(3723 * TICKS_PER_SEC), "1:02:03");
        assert_eq!(clock(-5), "00:00");
        assert_eq!(size(38_400_000), "38,4 MB");
        assert_eq!(size(1_240_000_000), "1,2 GB");
    }
}
