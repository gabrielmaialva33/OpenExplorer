//! Lightweight polling budget for Seafile folders on screen.
//!
//! Seafile gives every library a `head_commit_id` on `GET /api2/repos/`, so checking whether a
//! library changed is O(1): only when `head_commit_id` moves does the watcher re-read the folder.

use std::time::Duration;

use crate::account::Item;

/// How often a folder is checked while it shows.
pub const EVERY: Duration = Duration::from_secs(45);
/// Maximum background polls per hour per account.
pub const MOST_PER_HOUR: u32 = 200;
/// Maximum background polls per day (UTC) per account.
pub const MOST_PER_DAY: u32 = 2_000;

/// What a background poll came to.
#[derive(Clone, Debug, PartialEq)]
pub enum Polled {
    /// The folder (or its library's `head_commit_id`) is unchanged.
    Same,
    /// The folder changed: its items now.
    Changed(Vec<Item>),
    /// Deferred: Seafile asked for a pause or the hourly/daily budget is spent. Seconds to wait.
    Wait(u64),
    /// The poll failed.
    Failed(String),
}

/// One account's background polling budget.
#[derive(Debug, Default)]
pub struct Budget {
    hour: u64,
    in_hour: u32,
    day: u64,
    in_day: u32,
}

impl Budget {
    pub fn take(&mut self, now: u64, cost: u32) -> Result<(), Polled> {
        let (hour, day) = (now / 3600, now / 86_400);
        if hour != self.hour {
            (self.hour, self.in_hour) = (hour, 0);
        }
        if day != self.day {
            (self.day, self.in_day) = (day, 0);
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
