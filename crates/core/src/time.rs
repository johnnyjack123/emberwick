//! Timestamps: Unix milliseconds for storage, local wall-clock time for display.

use std::time::{SystemTime, UNIX_EPOCH};

use crate::i18n::{self, Lang};

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

/// Milliseconds since the Unix epoch (UTC).
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Broken-down local time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub millis: u16,
}

impl From<SYSTEMTIME> for LocalTime {
    fn from(st: SYSTEMTIME) -> Self {
        LocalTime {
            year: st.wYear,
            month: st.wMonth,
            day: st.wDay,
            hour: st.wHour,
            minute: st.wMinute,
            second: st.wSecond,
            millis: st.wMilliseconds,
        }
    }
}

impl LocalTime {
    pub fn now() -> LocalTime {
        // SAFETY: plain query without pointers.
        unsafe { GetLocalTime() }.into()
    }

    /// Converts Unix milliseconds using the time zone rules in effect at that date.
    pub fn from_unix_ms(ms: i64) -> LocalTime {
        // FILETIME counts 100 ns ticks since 1601-01-01.
        const EPOCH_DIFF_MS: i64 = 11_644_473_600_000;
        let ticks = (ms.max(0) + EPOCH_DIFF_MS) as u64 * 10_000;
        let ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        // SAFETY: both out-pointers are valid; on failure we fall back to UTC.
        unsafe {
            if FileTimeToSystemTime(&ft, &mut utc).is_err() {
                return SYSTEMTIME::default().into();
            }
            if SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
                return utc.into();
            }
        }
        local.into()
    }

    /// `2026-12-21 23:30:01.123`, for logs.
    pub fn iso_millis(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            self.year, self.month, self.day, self.hour, self.minute, self.second, self.millis
        )
    }

    /// `21.12.2026, 23:30` or `21 Dec 2026, 23:30`, for the UI and exports.
    pub fn display(&self) -> String {
        format!("{}, {:02}:{:02}", self.date(), self.hour, self.minute)
    }

    /// `21.12.2026` or `21 Dec 2026`.
    pub fn date(&self) -> String {
        match i18n::lang() {
            Lang::De => format!("{:02}.{:02}.{:04}", self.day, self.month, self.year),
            Lang::En => format!("{} {}", self.day_month(), self.year),
        }
    }

    /// `21.12.` or `21 Dec`, for dates in the current year.
    pub fn day_month(&self) -> String {
        match i18n::lang() {
            Lang::De => format!("{:02}.{:02}.", self.day, self.month),
            Lang::En => format!("{} {}", self.day, &month_name(self.month)[..3]),
        }
    }
}

/// Name of a month (1 to 12) in the current language.
pub fn month_name(month: u16) -> &'static str {
    const DE: [&str; 12] = [
        "Januar",
        "Februar",
        "März",
        "April",
        "Mai",
        "Juni",
        "Juli",
        "August",
        "September",
        "Oktober",
        "November",
        "Dezember",
    ];
    const EN: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let i = usize::from(month.clamp(1, 12)) - 1;
    match i18n::lang() {
        Lang::De => DE[i],
        Lang::En => EN[i],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_conversion_matches_the_clock() {
        let now = LocalTime::now();
        let converted = LocalTime::from_unix_ms(now_ms());
        assert_eq!(
            (now.year, now.month, now.day, now.hour),
            (
                converted.year,
                converted.month,
                converted.day,
                converted.hour
            )
        );
    }

    #[test]
    fn formats() {
        let t = LocalTime {
            year: 2026,
            month: 3,
            day: 4,
            hour: 5,
            minute: 6,
            second: 7,
            millis: 8,
        };
        assert_eq!(t.iso_millis(), "2026-03-04 05:06:07.008");
        assert_eq!(t.display(), "04.03.2026, 05:06");
        assert_eq!(t.day_month(), "04.03.");
        let _en = i18n::scoped(Lang::En);
        assert_eq!(t.display(), "4 Mar 2026, 05:06");
        assert_eq!(t.day_month(), "4 Mar");
        assert_eq!(month_name(9), "September");
    }
}
