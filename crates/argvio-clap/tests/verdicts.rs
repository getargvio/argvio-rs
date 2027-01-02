//! Verdicts, exit codes, the end of a command and commands that run others.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "../../argvio/tests/common/mod.rs"]
mod common;

use std::panic::{catch_unwind, AssertUnwindSafe};

use argvio::*;
use argvio_clap::{Classification, Telemetry};
use clap::{Arg, ArgMatches, Command};
use common::*;

fn cli() -> Command {
    Command::new("mycli")
        .version("1.4.0")
        .subcommand(Command::new("scan").arg(Arg::new("deep").long("deep").num_args(0)))
        .subcommand(Command::new("auto"))
        .subcommand(Command::new("serve"))
}

fn client(c: &Collector) -> Client {
    ClientBuilder::new("key", "mycli", "1.4.0")
        .endpoint(c.url())
        .http_transport()
        .consent_provider(StaticProvider(Tier::Basic))
        .without_install_id()
        .try_build()
        .expect("client builds")
}

/// What was recorded of one execution.
#[derive(Debug, PartialEq)]
struct Recorded {
    commands: Vec<String>,
    outcome: Option<String>,
    code: String,
    errors: usize,
}

fn recorded(c: &Collector) -> Recorded {
    let commands: Vec<_> = c.spans().into_iter().filter(|s| s.name.starts_with("cli.command.")).collect();
    let attrs = commands.first().map(|s| attr_map(&s.attributes)).unwrap_or_default();
    Recorded {
        commands: commands.iter().map(|s| s.name.clone()).collect(),
        outcome: attrs.get(ATTR_OUTCOME).cloned(),
        code: attrs.get(ATTR_EXIT_CODE).cloned().unwrap_or_default(),
        errors: log_named(&c.logs(), EVENT_ERROR_RAISED).len(),
    }
}

/// Runs `mycli <command>` instrumented as `configure` says, and returns what
/// was recorded.
fn execute(
    command: &str,
    configure: impl FnOnce(Telemetry) -> Telemetry,
    act: impl FnOnce(&Telemetry, &ArgMatches),
) -> Recorded {
    let c = Collector::start();
    let client = client(&c);
    let t = configure(Telemetry::new(cli(), &client));
    let m = t.try_get_matches_from(["mycli", command]).unwrap();
    act(&t, &m);
    client.shutdown().unwrap();
    recorded(&c)
}

fn expect(command: &str, outcome: Option<&str>, code: i32, errors: usize) -> Recorded {
    Recorded {
        commands: vec![format!("cli.command.{command}")],
        outcome: outcome.map(str::to_string),
        code: code.to_string(),
        errors,
    }
}

fn exits(code: i32) -> impl FnOnce(&Telemetry, &ArgMatches) {
    move |t, m| {
        let _ = t.run(m, |m| {
            t.record_exit(m, code);
            Ok::<_, ()>(())
        });
    }
}

fn fails(classification: Classification) -> impl FnOnce(&Telemetry, &ArgMatches) {
    move |t, m| {
        let _ = t.run_classified(m, |_| Err::<(), _>(()), |()| classification);
    }
}

#[test]
fn marked_exit_codes_are_verdicts() {
    let marked = |t: Telemetry| t.verdict("scan", &[1, 3]);
    assert_eq!(execute("scan", marked, exits(3)), expect("scan", Some("success"), 3, 0));
    assert_eq!(execute("scan", marked, exits(2)), expect("scan", None, 2, 1));
    assert_eq!(execute("auto", marked, exits(1)), expect("auto", None, 1, 1), "another command");
    assert_eq!(
        execute("scan", marked, fails(Classification::default())),
        expect("scan", None, 1, 1),
        "a returned error is not a marked code"
    );
}

#[test]
fn an_error_classified_as_a_verdict_succeeded() {
    assert_eq!(execute("scan", |t| t, fails(Classification::VERDICT)), expect("scan", Some("success"), 1, 0));
}

#[test]
fn the_outcome_function_wins_over_verdicts() {
    let configure = |t: Telemetry| t.verdict("scan", &[1]).outcome(|_| CommandOutcome::Failure);
    assert_eq!(execute("scan", configure, exits(1)), expect("scan", Some("failure"), 1, 1));
}

#[test]
fn the_cli_says_the_exit_code_of_an_error() {
    let network = || fails(ErrorCategory::Network.into());
    let two = |t: Telemetry| t.exit_code(|_, e| if e.category == ErrorCategory::Network { 2 } else { 1 });
    assert_eq!(execute("scan", two, network()), expect("scan", None, 2, 1));
    assert_eq!(execute("scan", |t| t.exit_code(|_, _| 0), network()), expect("scan", None, 1, 1));
    assert_eq!(execute("scan", |t| t.exit_code(|_, _| panic!("bug")), network()), expect("scan", None, 1, 1));
}

#[test]
fn command_end_runs_once_before_the_command_however_it_ends() {
    type Act = fn(&Telemetry, &ArgMatches);
    let acts: [(&str, Act); 4] = [
        ("return", |t, m| {
            let _ = t.run(m, |_| Ok::<_, ()>(()));
        }),
        ("record_exit", |t, m| exits(1)(t, m)),
        ("record_exit_error", |t, m| {
            let _ = t.run(m, |m| {
                t.record_exit_error(m, ErrorCategory::Network.into(), 1);
                Ok::<_, ()>(())
            });
        }),
        ("panic", |t, m| {
            let _ = catch_unwind(AssertUnwindSafe(|| t.run(m, |_| -> Result<(), ()> { panic!("bug") })));
        }),
    ];
    for (name, act) in acts {
        let c = Collector::start();
        let client = client(&c);
        let gathering = client.clone();
        let t = Telemetry::new(cli(), &client).command_end(|_| panic!("bug in a hook")).command_end(move |path| {
            assert_eq!(path, "mycli scan");
            gathering.record_step(Step { name: "gathered".into(), ..Step::default() });
        });
        let m = t.try_get_matches_from(["mycli", "scan"]).unwrap();
        act(&t, &m);
        let _ = client.shutdown();

        let spans = c.spans();
        let steps: Vec<_> = spans.iter().filter(|s| s.name == "cli.step.gathered").collect();
        let commands: Vec<_> = spans.iter().filter(|s| s.name == "cli.command.scan").collect();
        assert_eq!((steps.len(), commands.len()), (1, 1), "{name}");
        assert_eq!(steps[0].parent_span_id, commands[0].span_id, "{name}");
    }
}

/// `mycli auto` runs `scan` through `run`, then returns `after`.
fn delegating(scan: Result<(), ()>, after: Result<(), ()>) -> impl FnOnce(&Telemetry, &ArgMatches) {
    move |t, m| {
        let other = t.try_get_matches_from(["mycli", "scan", "--deep"]).unwrap();
        let _ = t.run(m, |_| {
            t.run_classified(&other, |_| scan, |()| ErrorCategory::Network.into())?;
            after
        });
    }
}

#[test]
fn a_command_that_runs_another_is_recorded_once_as_it() {
    assert_eq!(execute("auto", |t| t, delegating(Ok(()), Ok(()))), expect("scan", None, 0, 0));
    assert_eq!(execute("auto", |t| t, delegating(Err(()), Ok(()))), expect("scan", None, 1, 1));
    assert_eq!(execute("auto", |t| t, delegating(Ok(()), Err(()))), expect("scan", None, 1, 1));
}

#[test]
fn a_caller_that_does_not_classify_keeps_the_classification() {
    let two = |t: Telemetry| t.exit_code(|_, e| if e.category == ErrorCategory::Network { 2 } else { 1 });
    assert_eq!(execute("auto", two, delegating(Err(()), Ok(()))), expect("scan", None, 2, 1));
}

#[test]
fn each_run_of_a_telemetry_is_recorded() {
    let recorded = execute(
        "scan",
        |t| t,
        |t, m| {
            for _ in 0..2 {
                let _ = t.run(m, |_| Ok::<_, ()>(()));
            }
        },
    );
    assert_eq!(recorded.commands, ["cli.command.scan", "cli.command.scan"]);
}

#[test]
fn commands_run_by_a_service_are_recorded() {
    let recorded = execute(
        "serve",
        |t| t.service("serve"),
        |t, m| {
            let other = t.try_get_matches_from(["mycli", "scan"]).unwrap();
            let _ = t.run(m, |_| t.run(&other, |_| Ok::<_, ()>(())));
        },
    );
    assert_eq!(recorded.commands, ["cli.command.scan"]);
}
