//! Polite background polling budget for open S3 folders.

use std::time::Duration;

use crate::account::Item;

/// How often an open folder is re-checked while the window has focus.
pub const EVERY: Duration = Duration::from_secs(45);
/// Maximum background polls per hour per account.
pub const MOST_PER_HOUR: u32 = 200;
/// Maximum background polls per day (UTC) per account.
pub const MOST_PER_DAY: u32 = 2_000;

/// Outcome of a background poll.
#[derive(Clone, Debug, PartialEq)]
pub enum Polled {
    Same,
    Changed(Vec<Item>),
    /// Deferred by rate limit or budget; seconds until next attempt.
    Wait(u64),
    Failed(String),
}

/// Per-account hourly and daily polling budget.
#[derive(Debug, Default)]
pub struct Budget {
    hour: u64,
    in_hour: u32,
    day: u64,
    in_day: u32,
}

impl Budget {
    pub fn take(&mut self, now: u64, cost: u32) -> Result<(), Polled> {
        let hour = now / 3600;
        let day = now / 86_400;
        if hour != self.hour {
            self.hour = hour;
            self.in_hour = 0;
        }
        if day != self.day {
            self.day = day;
            self.in_day = 0;
        }
        if self.in_day + cost > MOST_PER_DAY {
            return Err(Polled::Wait((day + 1) * 86_400 - now));
        }
        if self.in_hour + cost > MOST_PER_HOUR {
            return Err(Polled::Wait((hour + 1) * 3600 - now));
        }
        self.in_hour += cost;
        self.in_day += cost;
        Ok(())
    }
}
