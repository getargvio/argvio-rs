//! Process resource usage: peak resident memory and CPU time.

/// Peak resident set size in bytes and total CPU time (user + system) in
/// milliseconds for this process. A figure the platform can't measure, or the
/// OS fails to report, is `0`, which callers omit rather than send.
#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn process_usage() -> (i64, i64) {
    // SAFETY: `getrusage` only writes into the zero-initialised struct we
    // pass it, and `RUSAGE_SELF` is a valid `who` argument.
    let ru = unsafe {
        let mut ru: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut ru) != 0 {
            return (0, 0);
        }
        ru
    };
    // Linux reports kilobytes; macOS and the BSDs report bytes.
    let unit: i64 = if cfg!(any(target_os = "linux", target_os = "android")) { 1024 } else { 1 };
    let peak_rss = (ru.ru_maxrss as i64).saturating_mul(unit).max(0);
    // `timeval`'s fields are narrower than i64 on some platforms.
    #[allow(clippy::unnecessary_cast)]
    let micros = |tv: libc::timeval| (tv.tv_sec as i64).saturating_mul(1_000_000).saturating_add(tv.tv_usec as i64);
    let cpu_ms = micros(ru.ru_utime).saturating_add(micros(ru.ru_stime)).max(0) / 1000;
    (peak_rss, cpu_ms)
}

/// Windows has neither measure available without extra dependencies.
#[cfg(not(unix))]
pub(crate) fn process_usage() -> (i64, i64) {
    (0, 0)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn reports_something_plausible() {
        // Burn a little CPU so cpu time is non-negative and RSS positive.
        let mut x = 0u64;
        for i in 0..2_000_000u64 {
            x = x.wrapping_add(i * i);
        }
        assert!(x > 0);
        let (rss, cpu) = process_usage();
        assert!(rss > 1_000_000, "peak rss {rss}");
        assert!(cpu >= 0);
    }
}
