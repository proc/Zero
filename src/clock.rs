//! The time of day where the user is.

/// A moment in local time.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Local {
    pub year: i32,
    /// 1 to 12.
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
}

/// Seconds since 1970, now.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `secs` (since 1970) in the local time zone.
pub fn local(secs: u64) -> Option<Local> {
    #[cfg(unix)]
    {
        let time = secs as libc::time_t;
        // Safety: both pointers are to values of our own.
        let tm = unsafe {
            let mut tm = std::mem::zeroed::<libc::tm>();
            (!libc::localtime_r(&time, &mut tm).is_null()).then_some(tm)?
        };
        Some(Local {
            year: tm.tm_year + 1900,
            month: tm.tm_mon as u32 + 1,
            day: tm.tm_mday as u32,
            hour: tm.tm_hour as u32,
            min: tm.tm_min as u32,
            sec: tm.tm_sec as u32,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = secs;
        None
    }
}

/// When something happened, for a reader at `now`: the time if it was
/// today, the day as well if it was not. `seconds` adds them to the time.
pub fn label(secs: u64, now: u64, seconds: bool) -> String {
    let (Some(then), Some(today)) = (local(secs), local(now)) else { return String::new() };
    let time = if seconds {
        format!("{:02}:{:02}:{:02}", then.hour, then.min, then.sec)
    } else {
        format!("{:02}:{:02}", then.hour, then.min)
    };
    if (then.year, then.month, then.day) == (today.year, today.month, today.day) {
        time
    } else {
        format!("{:02}-{:02} {time}", then.month, then.day)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_say_the_day_when_it_is_not_today() {
        let now = now();
        let today = label(now, now, true);
        assert_eq!(today.len(), 8, "{today}");
        assert_eq!(label(now, now, false).len(), 5);
        // Two days ago is certainly another day.
        let old = label(now - 2 * 86_400, now, false);
        assert_eq!(old.len(), 11, "{old}");
        assert_eq!(&old[2..3], "-");
        let then = local(now).unwrap();
        assert!(then.year >= 2024 && (1..=12).contains(&then.month) && then.hour < 24);
    }
}
