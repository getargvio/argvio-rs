//! Steps, the trace of a command's events and its default flags, over the wire.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use argvio::*;
use common::*;
use opentelemetry_proto::tonic::trace::v1::Span;

fn client(c: &Collector, tier: Tier) -> Client {
    ClientBuilder::new("key", "mycli", "1.4.0")
        .endpoint(c.url())
        .http_transport()
        .consent_provider(StaticProvider(tier))
        .without_install_id()
        .try_build()
        .expect("client builds")
}

fn span<'a>(spans: &'a [Span], name: &str) -> &'a Span {
    spans.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("no span {name}"))
}

fn command(path: &str) -> CommandResult {
    CommandResult { path: path.into(), duration: Duration::from_secs(1), ..CommandResult::default() }
}

#[test]
fn steps_are_nested_under_their_command() {
    let c = Collector::start();
    let client = client(&c, Tier::Anonymous);
    client.record_command_invocation("mycli scan", &[]);
    client.record_step(Step {
        name: "jwt.alg_none".into(),
        duration: Duration::from_millis(300),
        runs: 4,
        failed_runs: 1,
        requests: 9,
        findings: vec!["jwt-alg-none".into(), "https://target.example".into()],
        clean_findings: vec!["cors".into()],
        ..Step::default()
    });
    client.record_step(Step {
        name: "tls".into(),
        status: StepStatus::Error,
        reason: Some("timeout".into()),
        ..Step::default()
    });
    client.record_step(Step {
        name: "graphql".into(),
        status: StepStatus::Skipped,
        reason: Some("Not An Identifier".into()),
        ..Step::default()
    });
    client.record_command(command("mycli scan"));
    client.record_command_invocation("mycli other", &[]);
    client.record_step(Step { name: "later".into(), ..Step::default() });
    client.record_command(command("mycli other"));
    client.shutdown().unwrap();

    let spans = c.spans();
    let scan = span(&spans, "cli.command.scan");
    assert!(scan.parent_span_id.is_empty(), "the command span is the root");
    for name in ["cli.step.jwt.alg_none", "cli.step.tls", "cli.step.graphql"] {
        let s = span(&spans, name);
        assert_eq!((&s.trace_id, &s.parent_span_id), (&scan.trace_id, &scan.span_id), "{name}");
        assert_ne!(s.span_id, scan.span_id);
    }
    let other = span(&spans, "cli.command.other");
    assert_ne!(other.trace_id, scan.trace_id, "each command has its own trace");
    assert_eq!(span(&spans, "cli.step.later").parent_span_id, other.span_id);

    let step = span(&spans, "cli.step.jwt.alg_none");
    let attrs = attr_map(&step.attributes);
    assert_eq!(attrs[ATTR_STEP_STATUS], "ok");
    assert_eq!((&*attrs[ATTR_STEP_RUNS], &*attrs[ATTR_STEP_FAILED_RUNS], &*attrs[ATTR_STEP_REQUESTS]), ("4", "1", "9"));
    assert_eq!(attrs[ATTR_STEP_FINDINGS], "jwt-alg-none", "only valid identifiers are sent");
    assert_eq!(attrs[ATTR_STEP_CLEAN_FINDINGS], "cors");
    assert_eq!((step.end_time_unix_nano - step.start_time_unix_nano) / 1_000_000, 300);

    let tls = span(&spans, "cli.step.tls");
    assert_eq!(tls.status.as_ref().map(|s| s.code), Some(2));
    assert_eq!(attr_map(&tls.attributes)[ATTR_STEP_REASON], "timeout");
    assert!(!has_attr(&span(&spans, "cli.step.graphql").attributes, ATTR_STEP_REASON));
}

#[test]
fn steps_are_bounded_and_need_a_valid_name() {
    let c = Collector::start();
    let client = client(&c, Tier::Anonymous);
    client.record_step(Step { name: "GET /users/42".into(), ..Step::default() });
    for i in 0..MAX_STEPS + 50 {
        client.record_step(Step { name: format!("s{i}"), ..Step::default() });
    }
    client.shutdown().unwrap();
    assert_eq!(c.spans().len(), MAX_STEPS);
    Client::disabled().record_step(Step { name: "x".into(), ..Step::default() });
}

#[test]
fn the_events_of_a_command_carry_its_trace() {
    let c = Collector::start();
    let client = client(&c, Tier::Basic);
    client.record_session_start();
    client.record_command_invocation("mycli scan", &[]);
    client.record_feature_activated("scan.budget");
    client.record_command(command("mycli scan"));
    client.record_error("mycli scan", ErrorCategory::Network);
    client.record_step(Step { name: "next".into(), ..Step::default() });
    client.shutdown().unwrap();

    let (spans, logs) = (c.spans(), c.logs());
    let scan = span(&spans, "cli.command.scan");
    for name in [EVENT_COMMAND_INVOKED, EVENT_FEATURE_ACTIVATED, EVENT_COMMAND_COMPLETED, EVENT_ERROR_RAISED] {
        let e = log_named(&logs, name)[0];
        assert_eq!((&e.trace_id, &e.span_id), (&scan.trace_id, &scan.span_id), "{name}");
    }
    assert!(log_named(&logs, EVENT_SESSION_STARTED)[0].trace_id.is_empty(), "a session is not part of a command");
    assert_ne!(span(&spans, "cli.step.next").trace_id, scan.trace_id);
}

#[test]
fn default_flags_are_sent_from_basic() {
    for (tier, want) in [(Tier::Anonymous, None), (Tier::Basic, Some("budget,rate"))] {
        let c = Collector::start();
        let client = client(&c, tier);
        client.record_command(CommandResult {
            default_flag_names: vec!["budget".into(), "rate".into()],
            ..command("mycli scan")
        });
        client.shutdown().unwrap();
        let attrs = attr_map(&c.spans()[0].attributes);
        assert_eq!(attrs.get(ATTR_FLAG_DEFAULTS).map(String::as_str), want);
    }
}

#[test]
fn a_declared_outcome_wins_over_the_exit_code() {
    let c = Collector::start();
    let client = client(&c, Tier::Anonymous);
    for (name, exit_code, outcome) in [
        ("found", 1, CommandOutcome::Success),
        ("quiet", 0, CommandOutcome::Failure),
        ("plain", 1, CommandOutcome::ByExitCode),
    ] {
        client.record_command(CommandResult { exit_code, outcome, ..command(&format!("mycli {name}")) });
    }
    client.shutdown().unwrap();
    let (spans, logs) = (c.spans(), c.logs());
    for (name, code, declared, failed) in
        [("found", "1", Some("success"), false), ("quiet", "0", Some("failure"), true), ("plain", "1", None, true)]
    {
        let s = span(&spans, &format!("cli.command.{name}"));
        let event = logs
            .iter()
            .find(|l| l.event_name == EVENT_COMMAND_COMPLETED && attr_map(&l.attributes)[ATTR_COMMAND_NAME] == name);
        for attrs in [attr_map(&s.attributes), attr_map(&event.unwrap().attributes)] {
            assert_eq!(attrs[ATTR_EXIT_CODE], code, "{name}: the exit code is reported as given");
            assert_eq!(attrs.get(ATTR_OUTCOME).map(String::as_str), declared, "{name}");
        }
        assert_eq!(s.status.as_ref().is_some_and(|s| s.code == 2), failed, "{name}");
    }
}
