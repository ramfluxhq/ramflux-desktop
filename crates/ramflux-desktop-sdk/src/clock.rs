// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! A clock that keeps running while the computer sleeps.
//!
//! The daemon counts an app lock's time left on such a clock, so the window
//! measures how old a report of that lock is on one too: `CLOCK_MONOTONIC`
//! on macOS (Apple's, which keeps counting during sleep, unlike the clock
//! behind `std::time::Instant` there) and `CLOCK_BOOTTIME` on Linux. Neither
//! follows changes to the wall clock, which is never read here.

use std::time::Duration;

/// Time since an arbitrary point at boot, on a clock that keeps running while
/// the computer sleeps and ignores changes to the wall clock. `None` when the
/// platform has no such clock (every rule that needs it then fails closed).
pub fn since_boot() -> Option<Duration> {
    sample().and_then(duration_of)
}

#[cfg(target_vendor = "apple")]
fn sample() -> Option<rustix::time::Timespec> {
    Some(rustix::time::clock_gettime(rustix::time::ClockId::Monotonic))
}

#[cfg(target_os = "linux")]
fn sample() -> Option<rustix::time::Timespec> {
    Some(rustix::time::clock_gettime(rustix::time::ClockId::Boottime))
}

#[cfg(not(any(target_vendor = "apple", target_os = "linux")))]
fn sample() -> Option<rustix::time::Timespec> {
    None
}

/// A clock reading as a duration; `None` when it is negative or malformed.
fn duration_of(time: rustix::time::Timespec) -> Option<Duration> {
    let secs = u64::try_from(time.tv_sec).ok()?;
    let nanos = u32::try_from(time.tv_nsec).ok().filter(|n| *n < 1_000_000_000)?;
    Some(Duration::new(secs, nanos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_is_available_and_never_goes_back() {
        let first = since_boot();
        let second = since_boot();
        if cfg!(any(target_vendor = "apple", target_os = "linux")) {
            let (Some(first), Some(second)) = (first, second) else {
                panic!("the clock is available on this platform");
            };
            assert!(second >= first);
        }
    }

    #[test]
    fn a_malformed_reading_is_unknown() {
        let reading = |tv_sec, tv_nsec| rustix::time::Timespec { tv_sec, tv_nsec };
        assert_eq!(duration_of(reading(5, 7)), Some(Duration::new(5, 7)));
        assert_eq!(duration_of(reading(-1, 0)), None);
        assert_eq!(duration_of(reading(1, -1)), None);
        assert_eq!(duration_of(reading(1, 1_000_000_000)), None);
    }
}
