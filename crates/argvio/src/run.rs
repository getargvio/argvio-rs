//! The command being run: its span is only emitted once the command ends, but
//! its identity is chosen up front, so that the steps and events recorded
//! meanwhile can already name it as their parent.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use opentelemetry::trace::{SpanContext, SpanId, TraceFlags, TraceId, TraceState};
use opentelemetry_sdk::trace::{IdGenerator, RandomIdGenerator};

#[derive(Debug)]
pub(crate) struct CommandRun {
    /// The identity the command's span will have.
    pub(crate) span: SpanContext,
    steps: AtomicUsize,
    ended: AtomicBool,
}

impl CommandRun {
    pub(crate) fn new() -> CommandRun {
        let ids = RandomIdGenerator::default();
        CommandRun {
            span: SpanContext::new(
                ids.new_trace_id(),
                ids.new_span_id(),
                TraceFlags::SAMPLED,
                true,
                TraceState::default(),
            ),
            steps: AtomicUsize::new(0),
            ended: AtomicBool::new(false),
        }
    }

    /// Counts one more step, returning false past `max`.
    pub(crate) fn admit_step(&self, max: usize) -> bool {
        self.steps.fetch_add(1, Ordering::Relaxed) < max
    }

    /// Reports whether the command's span was recorded.
    pub(crate) fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    pub(crate) fn end(&self) {
        self.ended.store(true, Ordering::Release);
    }
}

thread_local! {
    /// The identity of the span being started on this thread, if chosen.
    static PRESET: Cell<Option<(TraceId, SpanId)>> = const { Cell::new(None) };
}

/// Clears [`PRESET`] even if starting the span panics.
struct ClearPreset;

impl Drop for ClearPreset {
    fn drop(&mut self) {
        PRESET.set(None);
    }
}

/// Calls `start`, which must start one span, with `run`'s identity for it.
pub(crate) fn start_as<T>(run: &CommandRun, start: impl FnOnce() -> T) -> T {
    PRESET.set(Some((run.span.trace_id(), run.span.span_id())));
    let _clear = ClearPreset;
    start()
}

/// Gives random IDs, like the SDK's own generator, except within
/// [`start_as`].
#[derive(Debug, Default)]
pub(crate) struct RunIdGenerator(RandomIdGenerator);

impl IdGenerator for RunIdGenerator {
    fn new_trace_id(&self) -> TraceId {
        PRESET.get().map_or_else(|| self.0.new_trace_id(), |(trace, _)| trace)
    }

    fn new_span_id(&self) -> SpanId {
        PRESET.get().map_or_else(|| self.0.new_span_id(), |(_, span)| span)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_span_started_as_a_run_gets_its_identity() {
        let (ids, run) = (RunIdGenerator::default(), CommandRun::new());
        let within = start_as(&run, || (ids.new_trace_id(), ids.new_span_id()));
        assert_eq!(within, (run.span.trace_id(), run.span.span_id()));
        assert_ne!(ids.new_trace_id(), run.span.trace_id());

        let panicked = std::panic::catch_unwind(|| start_as(&run, || panic!("boom")));
        assert!(panicked.is_err());
        assert_ne!(ids.new_span_id(), run.span.span_id(), "a panic must not leave the identity behind");
    }
}
