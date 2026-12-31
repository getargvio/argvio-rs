#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
//! # argvio
//!
//! A Rust SDK for emitting CLI usage telemetry to Argvio's ingest server,
//! built around a tiered consent model that this crate enforces on the client
//! side. Works with any Rust CLI; the companion `argvio-clap` crate wires it
//! into a [clap](https://docs.rs/clap) command tree with one call.
//!
//! ```no_run
//! use std::time::Instant;
//!
//! use argvio::{ClientBuilder, CommandResult};
//!
//! let client = ClientBuilder::new(std::env::var("ARGVIO_API_KEY").unwrap_or_default(), "mycli", "1.4.0")
//!     .endpoint("otel-collector.internal.example.com:4317")
//!     .build(); // never fails: on a problem the client is a safe no-op
//!
//! client.record_session_start();
//! let start = Instant::now();
//! let code = 0; // run the command
//! client.record_command(CommandResult {
//!     path: "mycli run".into(),
//!     duration: start.elapsed(),
//!     exit_code: code,
//!     ..CommandResult::default()
//! });
//!
//! let _ = client.shutdown(); // flush before the process exits
//! ```
//!
//! ## Consent tiers
//!
//! Every signal carries a `cli.analytics.tier` attribute and is shaped by the
//! [`Tier`] the session resolved to: [`Tier::Anonymous`] (the default) sends
//! aggregate counts only, [`Tier::Basic`] adds identifiers and flag names,
//! [`Tier::Full`] is reserved, and [`Tier::OptIn`] adds raw error detail,
//! reachable only through [`Client::opt_in`]. The SDK enforces this on the
//! client: it is structurally difficult to call a lower-tier method with a
//! higher-tier field. Server-side allowlist stripping is a backstop, not the
//! primary mechanism.
//!
//! ## Guarantees
//!
//! * **Never blocks the host CLI.** Records go to a bounded background queue;
//!   on overflow they are dropped and counted ([`Client::stats`]).
//! * **Never panics into the host CLI.** Every public method contains panics.
//! * **A disabled client performs zero network calls.** Set
//!   [`ClientBuilder::disabled`], `ARGVIO_DISABLED=1` or `DO_NOT_TRACK=1`.

mod ci;
mod client;
mod consent;
mod consent_env;
mod consent_file;
mod environment;
mod error;
mod install;
mod metrics;
mod operation;
mod options;
mod otlp;
mod resource;
mod run;
mod safety;
mod service;
mod session_state;
mod startup;
mod step;
mod suggest;
mod taxonomy;
mod tier;
mod usage;

pub use ci::*;
pub use client::{Client, CommandResult, OptInScope};
pub use consent::{chain_providers, ConsentProvider, DisabledProvider, StaticProvider};
pub use consent_env::{is_ci, is_do_not_track_requested, EnvConsentProvider};
pub use consent_file::FileConsentProvider;
pub use environment::{
    SHELL_BASH, SHELL_CMD, SHELL_CSH, SHELL_DASH, SHELL_ELVISH, SHELL_FISH, SHELL_KSH, SHELL_NUSHELL, SHELL_OTHER,
    SHELL_POWERSHELL, SHELL_SH, SHELL_TCSH, SHELL_XONSH, SHELL_ZSH, TERMINAL_ALACRITTY, TERMINAL_APPLE_TERMINAL,
    TERMINAL_GHOSTTY, TERMINAL_HYPER, TERMINAL_ITERM2, TERMINAL_JETBRAINS, TERMINAL_KITTY, TERMINAL_KONSOLE,
    TERMINAL_OTHER, TERMINAL_SCREEN, TERMINAL_TMUX, TERMINAL_UNKNOWN, TERMINAL_VSCODE, TERMINAL_VTE, TERMINAL_WARP,
    TERMINAL_WEZTERM, TERMINAL_WINDOWS_TERMINAL,
};
pub use error::Error;
pub use install::INSTALL_ID_ENV_VAR;
pub use metrics::{CounterHandle, DurationHandle, MetricOptions, Unit, ValueHandle};
pub use operation::{
    is_valid_operation_name, OperationKind, Outcome, ATTR_OPERATION_KIND, ATTR_OPERATION_NAME, ATTR_OPERATION_OUTCOME,
    MAX_OPERATION_NAMES, MAX_OPERATION_NAME_LENGTH, METRIC_OPERATION_DURATION, OPERATION_OTHER, OPERATION_UNMATCHED,
};
pub use options::{
    ClientBuilder, DEFAULT_AUTH_HEADER, DEFAULT_EXPORT_TIMEOUT, DEFAULT_QUEUE_SIZE, DEFAULT_SHUTDOWN_TIMEOUT,
};
pub use resource::{
    RESOURCE_ATTR_ARCH, RESOURCE_ATTR_BUILD_DATE, RESOURCE_ATTR_CLI_VERSION, RESOURCE_ATTR_OS,
    RESOURCE_ATTR_VCS_REVISION,
};
pub use safety::Stats;
pub use service::{
    detect_deployment, DeploymentKind, Service, ServiceOptions, StopReason, ATTR_DEPLOYMENT_KIND, ATTR_RSS_BYTES,
    ATTR_SERVICE_HEARTBEAT_INTERVAL, ATTR_SERVICE_STOP_REASON, ATTR_SERVICE_UPTIME_MS, ATTR_SETTING_PREFIX,
    DEFAULT_HEARTBEAT_INTERVAL, EVENT_SERVICE_CONFIG, EVENT_SERVICE_HEARTBEAT, EVENT_SERVICE_STARTED,
    EVENT_SERVICE_STOPPED, MAX_HEARTBEAT_INTERVAL, MAX_SETTINGS, MIN_HEARTBEAT_INTERVAL,
};
pub use session_state::{AuthState, MAX_CONFIG_CUSTOMIZED_COUNT};
pub use startup::mark_process_start;
pub use step::{
    Step, StepStatus, ATTR_STEP_CLEAN_FINDINGS, ATTR_STEP_FAILED_RUNS, ATTR_STEP_FINDINGS, ATTR_STEP_NAME,
    ATTR_STEP_REASON, ATTR_STEP_REQUESTS, ATTR_STEP_RUNS, ATTR_STEP_STATUS, MAX_STEPS, SPAN_STEP_PREFIX,
};
pub use suggest::{nearest_command, CommandCandidate};
pub use taxonomy::*;
pub use tier::{Tier, RESOURCE_ATTR_TIER};
