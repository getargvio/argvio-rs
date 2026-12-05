//! Panic containment and in-process drop counters.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::OnceLock;

/// Whether `ARGVIO_DEBUG=1` is set: recovered-panic diagnostics are printed
/// to stderr only then. Off by default, so a vendor's CLI never sees this
/// SDK's internals unless it opted into debugging them.
fn debug_enabled() -> bool {
    static DEBUG: OnceLock<bool> = OnceLock::new();
    *DEBUG.get_or_init(|| std::env::var("ARGVIO_DEBUG").is_ok_and(|v| v == "1"))
}

/// In-process counts of dropped records. Never sent over the network.
#[derive(Debug, Default)]
pub(crate) struct DroppedCounters {
    pub(crate) queue_overflow: AtomicI64,
    pub(crate) below_tier: AtomicI64,
    pub(crate) recovered_panics: AtomicI64,
}

impl DroppedCounters {
    pub(crate) fn snapshot(&self) -> Stats {
        Stats {
            queue_overflow_dropped: self.queue_overflow.load(Ordering::Relaxed),
            below_tier_dropped: self.below_tier.load(Ordering::Relaxed),
            recovered_panics: self.recovered_panics.load(Ordering::Relaxed),
        }
    }
}

/// A snapshot of in-process telemetry-about-telemetry: never sent over the
/// network, provided so a vendor can optionally surface it (for example
/// behind a `--verbose` flag) for their own debugging.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Records dropped because the queue was full, rather than blocking the
    /// host CLI.
    pub queue_overflow_dropped: i64,
    /// Records or fields dropped because the resolved consent tier didn't
    /// permit them.
    pub below_tier_dropped: i64,
    /// Internal panics recovered from. Should always be zero; a nonzero value
    /// is a bug in this SDK, not in the host CLI.
    pub recovered_panics: i64,
}

/// Runs `f`, containing any panic so that none ever escapes into the host
/// CLI. Returns `None` if `f` panicked. If `counters` is given the recovery is
/// tallied there.
pub(crate) fn guard<T>(counters: Option<&DroppedCounters>, f: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => Some(v),
        Err(payload) => {
            if let Some(c) = counters {
                c.recovered_panics.fetch_add(1, Ordering::Relaxed);
            }
            if debug_enabled() {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "(non-string panic value)".to_string());
                eprintln!("argvio: recovered internal panic: {msg}");
            }
            None
        }
    }
}

/// A set-once flag, for "only the first call emits" behaviour.
#[derive(Debug, Default)]
pub(crate) struct OnceFlag(AtomicBool);

impl OnceFlag {
    /// Returns true for the first caller only.
    pub(crate) fn first(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_contains_panics_and_counts_them() {
        let c = DroppedCounters::default();
        let out = guard(Some(&c), || -> i32 { panic!("boom") });
        assert!(out.is_none());
        assert_eq!(c.snapshot().recovered_panics, 1);
        assert_eq!(guard(Some(&c), || 7), Some(7));
    }

    #[test]
    fn once_flag() {
        let f = OnceFlag::default();
        assert!(f.first());
        assert!(!f.first());
    }
}
