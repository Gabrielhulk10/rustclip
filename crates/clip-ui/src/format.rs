//! Numbers and dates as the window shows them.

use std::time::Duration;

/// A moment in local time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Local {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
}

const MONTHS: [&str; 12] = ["gen", "feb", "mar", "apr", "mag", "giu", "lug", "ago", "set", "ott", "nov", "dic"];

/// `Oggi, 21:14`, `Ieri, 23:08`, `14 mag` or, in another year, `14 mag 2025`.
pub fn date(then: Local, today: Local, yesterday: Local) -> String {
    let same_day = |other: Local| (then.year, then.month, then.day) == (other.year, other.month, other.day);
    let month = MONTHS.get(usize::from(then.month).wrapping_sub(1)).unwrap_or(&"");
    if same_day(today) {
        format!("Oggi, {:02}:{:02}", then.hour, then.minute)
    } else if same_day(yesterday) {
        format!("Ieri, {:02}:{:02}", then.hour, then.minute)
    } else if then.year == today.year {
        format!("{} {month}", then.day)
    } else {
        format!("{} {month} {}", then.day, then.year)
    }
}

pub fn megabytes(bytes: u64) -> f32 {
    (bytes as f64 / f64::from(1 << 20)) as f32
}

pub fn size(bytes: u64) -> String {
    let mb = bytes as f64 / f64::from(1 << 20);
    let text = if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{mb:.1} MB") };
    text.replace('.', ",")
}

/// `00:42`, or `1:02:03` for a long recording.
pub fn duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_short() {
        let day = |year, month, day| Local { year, month, day, hour: 9, minute: 5 };
        let (today, yesterday) = (day(2026, 1, 1), day(2025, 12, 31));
        assert_eq!(date(today, today, yesterday), "Oggi, 09:05");
        assert_eq!(date(yesterday, today, yesterday), "Ieri, 09:05");
        assert_eq!(date(day(2025, 5, 14), today, yesterday), "14 mag 2025");
        assert_eq!(date(day(2026, 5, 14), today, yesterday), "14 mag");
    }

    #[test]
    fn sizes_and_durations() {
        assert_eq!(size(38 * (1 << 20) + (1 << 19)), "38,5 MB");
        assert_eq!(size(3 << 30), "3,0 GB");
        assert_eq!(duration(Duration::from_millis(60_900)), "01:00");
        assert_eq!(duration(Duration::from_secs(3723)), "1:02:03");
    }
}
