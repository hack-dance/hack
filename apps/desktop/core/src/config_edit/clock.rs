//! "4:41 PM" for the dock's Saved, Checked and Reloaded notes.

use std::time::{SystemTime, UNIX_EPOCH};

/// Local wall-clock time as `h:mm AM`/`PM`. Falls back to UTC where the
/// platform offers no local time.
pub fn short_time(at: SystemTime) -> String {
    let secs = at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let (hour, minute) = local_hour_minute(secs);
    let (hour12, half) = match hour {
        0 => (12, "AM"),
        1..=11 => (hour, "AM"),
        12 => (12, "PM"),
        _ => (hour - 12, "PM"),
    };
    format!("{hour12}:{minute:02} {half}")
}

#[cfg(unix)]
fn local_hour_minute(secs: u64) -> (u64, u64) {
    let Ok(time) = libc::time_t::try_from(secs) else {
        return utc(secs);
    };
    // SAFETY: `localtime_r` writes only into `tm`, which outlives the call.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&raw const time, &raw mut tm).is_null() {
            return utc(secs);
        }
        (
            u64::try_from(tm.tm_hour).unwrap_or(0),
            u64::try_from(tm.tm_min).unwrap_or(0),
        )
    }
}

#[cfg(not(unix))]
fn local_hour_minute(secs: u64) -> (u64, u64) {
    utc(secs)
}

fn utc(secs: u64) -> (u64, u64) {
    ((secs / 3600) % 24, (secs / 60) % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_twelve_hour_time() {
        let text = short_time(UNIX_EPOCH);
        assert!(text.ends_with(" AM") || text.ends_with(" PM"), "{text}");
        assert_eq!(utc(16 * 3600 + 41 * 60), (16, 41));
    }
}
