//! End-to-end: a clap CLI instrumented with argvio-clap, exporting OTLP/HTTP
//! to a local fake collector whose raw request bodies are searched.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};
use std::thread;

use argvio::{Client, CommandOutcome, StaticProvider, Tier};
use argvio_clap::{Classification, Telemetry};
use clap::{Arg, Command};

type Bodies = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

struct Collector {
    addr: String,
    bodies: Bodies,
}

impl Collector {
    fn start() -> Collector {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let b = bodies.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let b = b.clone();
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut writer = stream;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                        let mut len = 0usize;
                        loop {
                            let mut h = String::new();
                            if reader.read_line(&mut h).unwrap_or(0) == 0 {
                                return;
                            }
                            let h = h.trim_end().to_lowercase();
                            if h.is_empty() {
                                break;
                            }
                            if let Some(v) = h.strip_prefix("content-length:") {
                                len = v.trim().parse().unwrap_or(0);
                            }
                        }
                        let mut body = vec![0; len];
                        if reader.read_exact(&mut body).is_err() {
                            return;
                        }
                        b.lock().unwrap().push((path, body));
                        let _ = writer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                    }
                });
            }
        });
        Collector { addr, bodies }
    }

    fn client(&self, tier: Tier, install_dir: &std::path::Path) -> Client {
        argvio::ClientBuilder::new("key", "mycli", "1.4.0")
            .endpoint(format!("http://{}", self.addr))
            .http_transport()
            .consent_provider(StaticProvider(tier))
            .install_id_path(install_dir.join("id"))
            .build()
    }

    fn contains(&self, needle: &str) -> bool {
        self.bodies.lock().unwrap().iter().any(|(_, b)| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
    }
}

fn cli() -> Command {
    Command::new("mycli")
        .version("1.4.0")
        .subcommand(
            Command::new("deploy")
                .arg(Arg::new("force").long("force").num_args(0))
                .arg(Arg::new("region").long("region").num_args(1))
                .subcommand(Command::new("push")),
        )
        .subcommand(Command::new("status"))
}

#[test]
fn a_successful_run_is_recorded_with_flag_names_but_not_values() {
    let c = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = c.client(Tier::Basic, dir.path());
    let t = Telemetry::new(cli(), &client);
    let m = t.try_get_matches_from(["mycli", "deploy", "--force", "--region", "eu-private-7", "push"]).unwrap();
    let out: Result<u8, String> = t.run(&m, |_| Ok(3));
    assert_eq!(out, Ok(3));
    client.shutdown().unwrap();

    for expected in [
        "cli.session.started",
        "cli.command.invoked",
        "cli.command.completed",
        "cli.command.deploy.push",
        "force",
        "region",
    ] {
        assert!(c.contains(expected), "missing {expected}");
    }
    assert!(!c.contains("eu-private-7"), "flag values never reach the wire");
}

#[test]
fn a_failing_run_records_a_classified_error() {
    let c = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = c.client(Tier::Basic, dir.path());
    let t = Telemetry::new(cli(), &client);
    let m = t.try_get_matches_from(["mycli", "status"]).unwrap();
    let out = t.run_classified(
        &m,
        |_| Err::<(), _>("token expired for user alice@example.com"),
        |_| Classification { category: argvio::ErrorCategory::Auth, reason: Some("token-expired") },
    );
    assert!(out.is_err());
    client.shutdown().unwrap();

    assert!(c.contains("cli.error.raised") && c.contains("token-expired") && c.contains("auth"));
    assert!(!c.contains("alice@example.com"), "the error's text never reaches the wire");
}

#[test]
fn help_is_recorded_and_the_error_is_returned_to_the_caller() {
    let c = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = c.client(Tier::Anonymous, dir.path());
    let t = Telemetry::new(cli(), &client);
    let err = t.try_get_matches_from(["mycli", "deploy", "--help"]).unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::DisplayHelp);
    client.shutdown().unwrap();
    assert!(c.contains("cli.help.viewed") && c.contains("deploy"));
}

#[test]
fn a_mistyped_command_is_recorded_with_only_a_registered_suggestion() {
    let c = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = c.client(Tier::Basic, dir.path());
    let t = Telemetry::new(cli(), &client);
    let err = t.try_get_matches_from(["mycli", "deploi"]).unwrap_err();
    assert_eq!(err.kind(), clap::error::ErrorKind::InvalidSubcommand);
    // Nothing close: still an attempt, with no suggestion.
    let _ = t.try_get_matches_from(["mycli", "zzzzzzzzzzzz-my-password"]).unwrap_err();
    client.shutdown().unwrap();

    assert!(c.contains("cli.command.unknown"));
    assert!(c.contains("cli.command.suggestion") && c.contains("deploy"));
    assert!(!c.contains("deploi"), "what the user typed never reaches the wire");
    assert!(!c.contains("zzzzzzzzzzzz") && !c.contains("my-password"));
}

#[test]
fn a_panicking_handler_is_recorded_flushed_and_still_panics() {
    let c = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = c.client(Tier::Basic, dir.path());
    let t = Telemetry::new(cli(), &client);
    let m = t.try_get_matches_from(["mycli", "status"]).unwrap();
    let r = catch_unwind(AssertUnwindSafe(|| t.run(&m, |_| -> Result<(), ()> { panic!("kaboom") })));
    assert!(r.is_err());
    // Flushed by the panic path itself: no explicit shutdown by the caller.
    assert!(c.contains("cli.command.status") && c.contains("internal") && c.contains("panic"));
}

#[test]
fn a_disabled_client_changes_nothing_for_the_cli() {
    let t = Telemetry::new(cli(), &Client::disabled());
    let m = t.try_get_matches_from(["mycli", "status"]).unwrap();
    assert_eq!(t.run(&m, |_| Ok::<_, ()>(1)), Ok(1));
    assert!(t.try_get_matches_from(["mycli", "nope"]).is_err());
}

#[test]
fn a_marked_service_is_reported_as_a_run_not_a_command() {
    let c = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = c.client(Tier::Basic, dir.path());
    let t = Telemetry::new(cli(), &client).service("status");
    let m = t.try_get_matches_from(["mycli", "status"]).unwrap();
    // The run's start is exported before the handler returns.
    let out: Result<(), &str> = t.run(&m, |_| {
        assert!(c.contains("cli.service.started"), "start flushed before the handler ends");
        Err("bind failed")
    });
    assert!(out.is_err());
    client.shutdown().unwrap();

    assert!(c.contains("cli.service.stopped") && c.contains("error"));
    assert!(c.contains("cli.error.raised"), "a failed service records the error");
    assert!(!c.contains("cli.command.completed"), "no completed command for a service");
    assert!(!c.contains("cli.command.status"), "no command span for a service");
}

#[test]
fn a_panicking_service_stops_with_the_panic_reason() {
    let c = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = c.client(Tier::Basic, dir.path());
    let t = Telemetry::new(cli(), &client).service("deploy push").service_options(Default::default());
    let m = t.try_get_matches_from(["mycli", "deploy", "push"]).unwrap();
    let caught = catch_unwind(AssertUnwindSafe(|| {
        let _: Result<(), ()> = t.run(&m, |_| panic!("boom"));
    }));
    assert!(caught.is_err());
    assert!(c.contains("cli.service.stopped") && c.contains("panic"));
    assert!(!c.contains("cli.command.completed"));
}

#[test]
fn unmarked_commands_are_still_commands() {
    let c = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = c.client(Tier::Basic, dir.path());
    let t = Telemetry::new(cli(), &client).service("deploy.push");
    let m = t.try_get_matches_from(["mycli", "status"]).unwrap();
    let _: Result<(), ()> = t.run(&m, |_| Ok(()));
    client.shutdown().unwrap();
    assert!(c.contains("cli.command.completed"));
    assert!(!c.contains("cli.service.started"));
}

/// A scanner exits 1 both when it found something and when it broke: the CLI
/// tells the two apart.
#[test]
fn the_cli_decides_which_runs_failed() {
    let scanner = |exit: argvio_clap::Exit<'_>| {
        if exit.command_path == "mycli status" && exit.code == 1 && exit.error.is_none() {
            CommandOutcome::Success
        } else {
            CommandOutcome::ByExitCode
        }
    };
    let run = |decide: Option<fn(argvio_clap::Exit<'_>) -> CommandOutcome>, broke: bool| {
        let c = Collector::start();
        let dir = tempfile::tempdir().unwrap();
        let client = c.client(Tier::Basic, dir.path());
        let mut t = Telemetry::new(cli(), &client);
        if let Some(decide) = decide {
            t = t.outcome(decide);
        }
        let m = t.try_get_matches_from(["mycli", "status"]).unwrap();
        if broke {
            assert!(t.run(&m, |_| Err::<(), _>("boom")).is_err());
        } else {
            t.record_exit(&m, 1);
        }
        client.shutdown().unwrap();
        (c.contains("cli.command.outcome"), c.contains("cli.error.raised"))
    };
    assert_eq!(run(None, false), (false, true), "by default any non-zero code fails");
    assert_eq!(run(Some(scanner), false), (true, false), "found something");
    assert_eq!(run(Some(scanner), true), (false, true), "broke with the same code");
    assert_eq!(run(Some(|_| panic!("bug")), false), (false, true), "a panicking function decides nothing");
}
