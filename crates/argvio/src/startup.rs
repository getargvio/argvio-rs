//! Startup overhead and binary size, for the session start event.

use std::sync::OnceLock;
use std::time::Instant;

static PROCESS_MARK: OnceLock<Instant> = OnceLock::new();

/// Marks the moment startup is measured from. The SDK calls this the first
/// time it is used (on [`ClientBuilder::new`]), so the reported
/// `cli.startup.duration_ms` is the time from there to
/// [`Client::record_session_start`]. Call it yourself as the first line of
/// `main` for a more complete figure. Only the first call has any effect.
///
/// Rust has no portable process start time, so the overhead excludes the
/// runtime's own initialisation and anything that ran before this call.
///
/// [`ClientBuilder::new`]: crate::ClientBuilder::new
/// [`Client::record_session_start`]: crate::Client::record_session_start
pub fn mark_process_start() {
    PROCESS_MARK.get_or_init(Instant::now);
}

/// Milliseconds since [`mark_process_start`] was first called, or `-1` when it
/// never was.
pub(crate) fn startup_ms() -> i64 {
    PROCESS_MARK.get().map_or(-1, |t| i64::try_from(t.elapsed().as_millis()).unwrap_or(i64::MAX))
}

/// The executable's size in bytes, with one `stat`. `None` when it can't be
/// measured.
pub(crate) fn binary_size() -> Option<i64> {
    let path = std::env::current_exe().ok()?;
    let len = std::fs::metadata(path).ok()?.len();
    let len = i64::try_from(len).ok()?;
    (len > 0).then_some(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_size_is_positive() {
        assert!(binary_size().is_some_and(|n| n > 0));
    }

    #[test]
    fn startup_ms_after_mark() {
        mark_process_start();
        assert!(startup_ms() >= 0);
    }
}
