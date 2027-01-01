//! Numbers and dates as the window shows them.

use std::time::Duration;

use clip_lang::{say, t};

/// A moment in local time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Local {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
}

/// `Oggi, 21:14`, `Ieri, 23:08`, `14 mag` or, in another year, `14 mag 2025`.
pub fn date(then: Local, today: Local, yesterday: Local) -> String {
    let same_day = |other: Local| (then.year, then.month, then.day) == (other.year, other.month, other.day);
    let time = format!("{:02}:{:02}", then.hour, then.minute);
    let months = t("gen feb mar apr mag giu lug ago set ott nov dic");
    let month = months.split(' ').nth(usize::from(then.month).wrapping_sub(1)).unwrap_or_default();
    if same_day(today) {
        say!("Oggi, {time}", time)
    } else if same_day(yesterday) {
        say!("Ieri, {time}", time)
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
    text.replace('.', t(","))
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

/// `Adesso`, `12 min fa`, `3 ore fa`, `Ieri`, `5 giorni fa`.
pub fn ago(then: i64, now: i64) -> String {
    match (now - then).max(0) {
        s if s < 60 => t("Adesso").into(),
        s if s < 3600 => say!("{n} min fa", n = s / 60),
        s if s < 7200 => t("1 ora fa").into(),
        s if s < 86_400 => say!("{n} ore fa", n = s / 3600),
        s if s < 2 * 86_400 => t("Ieri").into(),
        s => say!("{n} giorni fa", n = s / 86_400),
    }
}

/// How long a copy stays online at most.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expiry {
    pub text: String,
    pub soon: bool,
    pub over: bool,
}

pub fn expiry(at: Option<i64>, now: i64) -> Expiry {
    let Some(left) = at.map(|at| at - now).filter(|left| *left > 0) else {
        return Expiry { text: t("Scaduta").into(), soon: false, over: true };
    };
    let text = match left {
        s if s < 3600 => t("Scade a momenti").into(),
        s if s < 7200 => t("Scade tra 1 ora").into(),
        s if s < 86_400 => say!("Scade tra {n} ore", n = s / 3600),
        // Rounded: a copy just put online has seven days, less some seconds.
        s => match (s + 43_200) / 86_400 {
            1 => t("Scade tra 1 giorno").into(),
            days => say!("Scade tra {n} giorni", n = days),
        },
    };
    Expiry { text, soon: left < 86_400, over: false }
}

/// For the round picture of who has none.
pub fn initials(name: &str) -> String {
    let mut words = name.split(|c: char| !c.is_alphanumeric()).filter_map(|w| w.chars().next());
    let first = words.next();
    first.into_iter().chain(words.last()).flat_map(char::to_uppercase).collect()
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

    #[test]
    fn times_of_the_clips_online() {
        let day = 86_400;
        assert_eq!([0, 59, 120, 3600, 7200, day, 5 * day].map(|s| ago(1000, 1000 + s)), [
            "Adesso", "Adesso", "2 min fa", "1 ora fa", "2 ore fa", "Ieri", "5 giorni fa"
        ]);
        let left = |s| expiry(Some(1000 + s), 1000);
        assert_eq!(left(7 * day - 5).text, "Scade tra 7 giorni");
        assert_eq!(left(day).text, "Scade tra 1 giorno");
        assert!(!left(day).soon && left(day - 1).soon && left(day - 1).text == "Scade tra 23 ore");
        assert!(left(0).over && expiry(None, 0).over && !left(1).over);
    }

    #[test]
    fn initials_of_a_name() {
        assert_eq!(["Marta Villa", "dario", "anna maria rossi", "🎮", "x_y"].map(initials), ["MV", "D", "AR", "", "XY"]);
    }
}
