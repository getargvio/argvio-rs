//! Steps: the distinct parts of one command, each a span under the command's.

use std::time::{Duration, SystemTime};

use opentelemetry::trace::{Span, SpanBuilder, Status, TraceContextExt, Tracer};
use opentelemetry::{Array, Context, KeyValue, StringValue, Value};

use crate::client::Client;
use crate::taxonomy::valid_identifier;
use crate::tier::Tier;

/// Prefix of the span emitted for each step: `cli.step.jwt.alg_none`.
pub const SPAN_STEP_PREFIX: &str = "cli.step.";
/// Attribute: the step's name.
pub const ATTR_STEP_NAME: &str = "cli.step.name";
/// Attribute: how the step ended, a [`StepStatus`].
pub const ATTR_STEP_STATUS: &str = "cli.step.status";
/// Attribute: why the step was skipped or failed.
pub const ATTR_STEP_REASON: &str = "cli.step.reason";
/// Attribute: how many times the step ran.
pub const ATTR_STEP_RUNS: &str = "cli.step.runs";
/// Attribute: how many of the runs failed.
pub const ATTR_STEP_FAILED_RUNS: &str = "cli.step.failed_runs";
/// Attribute: how many network requests the step sent.
pub const ATTR_STEP_REQUESTS: &str = "cli.step.requests";
/// Attribute: what the step looked for and found.
pub const ATTR_STEP_FINDINGS: &str = "cli.step.findings";
/// Attribute: what the step looked for and did not find.
pub const ATTR_STEP_CLEAN_FINDINGS: &str = "cli.step.clean_findings";

/// How many steps one command reports: the server returns at most 500 spans
/// per trace.
pub const MAX_STEPS: usize = 400;

/// The server's `max_items` for the finding lists.
const MAX_STEP_FINDINGS: usize = 64;

/// How a step ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StepStatus {
    /// It did its work, whatever it found.
    #[default]
    Ok,
    /// It had nothing to do or was left out.
    Skipped,
    /// It could not finish.
    Error,
}

impl StepStatus {
    /// The wire value sent as `cli.step.status`.
    pub const fn as_str(self) -> &'static str {
        match self {
            StepStatus::Ok => "ok",
            StepStatus::Skipped => "skipped",
            StepStatus::Error => "error",
        }
    }
}

/// One step of a command, for [`Client::record_step`]. The name, reason and
/// findings must be fixed identifiers chosen in code, never user input: they
/// are sent as they are, at every tier. Each must match
/// `^[a-z0-9][a-z0-9._-]*$` and be at most 64 bytes.
#[derive(Clone, Debug, Default)]
pub struct Step {
    /// Which step it is, such as `"jwt.alg_none"`.
    pub name: String,
    /// How it ended.
    pub status: StepStatus,
    /// Why it was skipped or failed, such as `"timeout"`.
    pub reason: Option<String>,
    /// When it began. `None` means `duration` before now.
    pub start: Option<SystemTime>,
    /// How long it took.
    pub duration: Duration,
    /// How many times it ran, skipped runs excluded, for a step repeated over
    /// several items and reported once. Zero is not sent.
    pub runs: u32,
    /// How many of `runs` failed. Zero is not sent.
    pub failed_runs: u32,
    /// How many network requests it sent. Zero is not sent.
    pub requests: u32,
    /// What it looked for and found. At most 64 are sent.
    pub findings: Vec<String>,
    /// What it looked for and did not find. At most 64 are sent.
    pub clean_findings: Vec<String>,
}

impl Step {
    fn attrs(&self) -> Vec<KeyValue> {
        let mut attrs = vec![
            KeyValue::new(ATTR_STEP_NAME, self.name.clone()),
            KeyValue::new(ATTR_STEP_STATUS, self.status.as_str()),
        ];
        if let Some(reason) = self.reason.as_deref().filter(|r| valid_identifier(r)) {
            attrs.push(KeyValue::new(ATTR_STEP_REASON, reason.to_string()));
        }
        for (key, n) in [
            (ATTR_STEP_RUNS, self.runs),
            (ATTR_STEP_FAILED_RUNS, self.failed_runs),
            (ATTR_STEP_REQUESTS, self.requests),
        ] {
            if n > 0 {
                attrs.push(KeyValue::new(key, i64::from(n)));
            }
        }
        for (key, ids) in [(ATTR_STEP_FINDINGS, &self.findings), (ATTR_STEP_CLEAN_FINDINGS, &self.clean_findings)] {
            let valid: Vec<StringValue> = ids
                .iter()
                .filter(|id| valid_identifier(id))
                .take(MAX_STEP_FINDINGS)
                .map(|id| StringValue::from(id.clone()))
                .collect();
            if !valid.is_empty() {
                attrs.push(KeyValue::new(key, Value::Array(Array::String(valid))));
            }
        }
        attrs
    }
}

impl Client {
    /// Records one step of the running command (a check of a scan, a phase of
    /// a build) as a `cli.step.<name>` span, child of the span
    /// [`record_command`](Self::record_command) emits when the command ends.
    /// Call it when the step is over, before the command ends.
    ///
    /// Report a step repeated over many items once, with `runs`: at most
    /// [`MAX_STEPS`] steps are recorded per command. An invalid name drops the
    /// step, an invalid reason or finding only itself. Steps are for commands
    /// that end; a long-running process uses
    /// [`record_operation`](Self::record_operation).
    ///
    /// Accepted at every tier, like counters: names, reasons and findings must
    /// be fixed identifiers chosen in code, never user input.
    pub fn record_step(&self, step: Step) {
        self.run(|| {
            let core = &self.core;
            if !valid_identifier(&step.name) || !core.gate(Tier::Anonymous) {
                return;
            }
            let Some(run) = core.active_run() else { return };
            if !run.admit_step(MAX_STEPS) {
                return;
            }
            let start = step
                .start
                .unwrap_or_else(|| SystemTime::now().checked_sub(step.duration).unwrap_or(SystemTime::UNIX_EPOCH));
            let mut attrs = vec![core.tier_attr()];
            attrs.extend(step.attrs());
            core.dispatch(move |core| {
                let Some(tracer) = &core.tracer else { return };
                let parent = Context::new().with_remote_span_context(run.span.clone());
                let mut span = tracer.build_with_context(
                    SpanBuilder::from_name(format!("{SPAN_STEP_PREFIX}{}", step.name))
                        .with_start_time(start)
                        .with_attributes(attrs),
                    &parent,
                );
                match step.status {
                    StepStatus::Ok => span.set_status(Status::Ok),
                    StepStatus::Skipped => {}
                    StepStatus::Error => span.set_status(Status::error("")),
                }
                span.end_with_timestamp(start + step.duration);
            });
        });
    }
}
