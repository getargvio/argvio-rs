//! A tiny clap CLI instrumented with argvio-clap.
//!
//! ```text
//! cargo run -p argvio-clap --example mycli -- deploy --force
//! ARGVIO_API_KEY=... OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4317 \
//!     cargo run -p argvio-clap --example mycli -- deploy --force
//! ```
//!
//! Without an endpoint the client is a safe no-op and the CLI behaves exactly
//! as if telemetry weren't there.

use std::fmt;

use argvio::{ErrorCategory, FileConsentProvider, StaticProvider, Tier};
use argvio_clap::{Classification, Telemetry};
use clap::{Arg, ArgMatches, Command};

#[derive(Debug)]
enum CliError {
    NoToken,
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::NoToken => f.write_str("not logged in"),
        }
    }
}

fn cli() -> Command {
    Command::new("mycli")
        .version("1.4.0")
        .subcommand(
            Command::new("deploy")
                .about("Deploy something")
                .arg(Arg::new("force").long("force").num_args(0))
                .arg(Arg::new("token").long("token").num_args(1)),
        )
        .subcommand(Command::new("status").about("Show status"))
}

fn dispatch(matches: &ArgMatches) -> Result<(), CliError> {
    match matches.subcommand() {
        Some(("deploy", m)) if m.get_one::<String>("token").is_none() => Err(CliError::NoToken),
        Some(("deploy", _)) => {
            println!("deployed");
            Ok(())
        }
        Some(("status", _)) => {
            println!("ok");
            Ok(())
        }
        _ => Ok(()),
    }
}

fn main() {
    argvio::mark_process_start();
    let root = cli();

    let client = argvio_clap::client_builder(&root, std::env::var("ARGVIO_API_KEY").unwrap_or_default())
        // The user's stored choice, if any, else anonymous.
        .consent_provider(argvio::chain_providers(vec![
            Box::new(argvio::EnvConsentProvider),
            Box::new(FileConsentProvider::new("mycli")),
            Box::new(StaticProvider(Tier::Anonymous)),
        ]))
        .install_method("example")
        .build();
    if let Some(err) = client.init_error() {
        // Optional: the client is already a safe no-op.
        eprintln!("telemetry off: {err}");
    }

    let telemetry = Telemetry::new(root, &client);
    let matches = telemetry.get_matches();
    let result = telemetry.run_classified(&matches, dispatch, |err| match err {
        CliError::NoToken => Classification { category: ErrorCategory::Auth, reason: Some("no-token") },
    });

    let _ = client.shutdown(); // flush before the process exits
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
