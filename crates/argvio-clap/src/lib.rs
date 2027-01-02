#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
//! # argvio-clap
//!
//! Wires [argvio](https://docs.rs/argvio) telemetry into a
//! [clap](https://docs.rs/clap) command tree: command path, flags used (names
//! only), exit code, latency, help usage, panics, classified errors and
//! mistyped commands, captured with a few lines in `main`.
//!
//! ```no_run
//! use argvio_clap::Telemetry;
//! use clap::{Arg, Command};
//!
//! fn main() {
//!     let cli = Command::new("mycli")
//!         .version("1.4.0")
//!         .subcommand(Command::new("deploy").arg(Arg::new("force").long("force").num_args(0)));
//!
//!     let client = argvio_clap::client_builder(&cli, std::env::var("ARGVIO_API_KEY").unwrap_or_default())
//!         .endpoint("otel-collector.internal.example.com:4317")
//!         .build(); // never fails: on a problem the client is a safe no-op
//!     let telemetry = Telemetry::new(cli, &client);
//!
//!     // Like `Command::get_matches`: help, version and parse errors print and
//!     // exit as usual, after being recorded and flushed.
//!     let matches = telemetry.get_matches();
//!
//!     let result = telemetry.run(&matches, |_matches| -> Result<(), String> {
//!         // ... dispatch to your subcommands ...
//!         Ok(())
//!     });
//!
//!     let _ = client.shutdown(); // flush before exiting
//!     if result.is_err() {
//!         std::process::exit(1);
//!     }
//! }
//! ```
//!
//! # What clap lets us observe
//!
//! clap, unlike Cobra, has no hooks around a command's run function: parsing
//! returns [`ArgMatches`] and *you* dispatch. So the integration is built from
//! the three places a clap program naturally has:
//!
//! * **Parsing** ([`Telemetry::get_matches`], [`Telemetry::try_get_matches_from`]):
//!   `--help` never produces matches, it returns an error of kind
//!   `DisplayHelp`, which is recorded as help usage. An unknown subcommand is
//!   an error of kind `InvalidSubcommand`, recorded as an unknown command with
//!   the nearest of the CLI's own commands as a suggestion. Every other parse
//!   error is left alone.
//! * **Running** ([`Telemetry::run`]): wraps your handler to record the
//!   session start, the invocation, the completed command with its latency and
//!   exit code, a classified error if the handler returned one, and a panic.
//! * **Exiting** ([`Telemetry::record_exit`], [`Telemetry::record_exit_error`]):
//!   for handlers that end the process themselves.
//!
//! What the user typed is only ever read in memory to find the nearest
//! registered command, by edit distance; it is never sent, logged or stored,
//! and only that command's own name is reported.

use std::cell::RefCell;
use std::ffi::OsString;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::{Duration, Instant};

use argvio::{
    nearest_command, Client, ClientBuilder, CommandCandidate, CommandOutcome, CommandResult, ErrorCategory,
    ServiceOptions, StopReason,
};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::parser::ValueSource;
use clap::{ArgMatches, Command};

/// Starts a [`ClientBuilder`] named and versioned after `root`
/// (`Command::get_name` and `Command::get_version`), so neither is declared a
/// second time. A command without a version is reported as `0.0.0`.
pub fn client_builder(root: &Command, api_key: impl Into<String>) -> ClientBuilder {
    ClientBuilder::new(api_key, root.get_name(), root.get_version().unwrap_or("0.0.0"))
}

/// The category and optional fixed-vocabulary reason an error is recorded with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Classification {
    /// The error's category.
    pub category: ErrorCategory,
    /// A finer, fixed-vocabulary cause within the category (`"no-token"`),
    /// sent as `cli.error.reason` at `Basic` and above. Must be a fixed
    /// identifier chosen in code, never derived from the error's text or from
    /// user input; see [`Client::record_error_with_reason`].
    pub reason: Option<&'static str>,
}

impl Classification {
    /// Classifies an error that states a result rather than a failure, for a
    /// handler that returns `Err` to exit non-zero: such a run succeeded, and
    /// records no error.
    ///
    /// ```
    /// # use argvio::ErrorCategory;
    /// # use argvio_clap::Classification;
    /// # enum MyError { Mismatch, Other }
    /// # let classify =
    /// |err: &MyError| match err {
    ///     MyError::Mismatch => Classification::VERDICT,
    ///     MyError::Other => ErrorCategory::Internal.into(),
    /// }
    /// # ;
    /// ```
    pub const VERDICT: Classification =
        Classification { category: ErrorCategory::Unknown, reason: Some("argvio.verdict") };
}

impl From<ErrorCategory> for Classification {
    fn from(category: ErrorCategory) -> Self {
        Classification { category, reason: None }
    }
}

/// How a command ended, for [`Telemetry::outcome`].
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Exit<'a> {
    /// The command path, such as `"mycli scan"`.
    pub command_path: &'a str,
    /// The exit code being recorded.
    pub code: i32,
    /// How the handler's error was classified, `None` when there was no error,
    /// as with [`Telemetry::record_exit`].
    pub error: Option<Classification>,
}

/// A function the vendor supplied.
struct Callback<F: ?Sized>(Arc<F>);

impl<F: ?Sized> Clone for Callback<F> {
    fn clone(&self) -> Self {
        Callback(self.0.clone())
    }
}

impl<F: ?Sized> std::fmt::Debug for Callback<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Callback")
    }
}

type OutcomeFn = Callback<dyn Fn(Exit<'_>) -> CommandOutcome + Send + Sync>;
type ExitCodeFn = Callback<dyn Fn(&str, Classification) -> i32 + Send + Sync>;
type CommandEndFn = Callback<dyn Fn(&str) + Send + Sync>;

/// A [`run`](Telemetry::run) under way on this thread, shared with the ones its
/// handler makes, so that it is recorded once.
struct Execution {
    /// [`Telemetry::id`] of the one running it.
    telemetry: Arc<()>,
    /// The command its handler ran last through `run`, recorded in its place.
    delegated: Option<(String, Flags)>,
    /// How the innermost failing one of those classified its error.
    classification: Option<Classification>,
    /// It was recorded already, by [`Telemetry::record_exit`].
    recorded: bool,
}

thread_local! {
    static EXECUTIONS: RefCell<Vec<Execution>> = const { RefCell::new(Vec::new()) };
}

/// Calls `f` with the run of `telemetry` under way on this thread, if any.
fn with_execution<T>(telemetry: &Arc<()>, f: impl FnOnce(&mut Execution) -> T) -> Option<T> {
    EXECUTIONS.with_borrow_mut(|all| all.iter_mut().rev().find(|e| Arc::ptr_eq(&e.telemetry, telemetry)).map(f))
}

/// Keeps an [`Execution`] on the thread's stack while its handler runs.
struct Running;

impl Running {
    fn enter(telemetry: &Arc<()>) -> Running {
        let execution =
            Execution { telemetry: telemetry.clone(), delegated: None, classification: None, recorded: false };
        EXECUTIONS.with_borrow_mut(|all| all.push(execution));
        Running
    }

    fn leave(self) -> Option<Execution> {
        let execution = EXECUTIONS.with_borrow_mut(Vec::pop);
        std::mem::forget(self);
        execution
    }
}

impl Drop for Running {
    // A panic that isn't captured still leaves the stack as it was.
    fn drop(&mut self) {
        EXECUTIONS.with_borrow_mut(Vec::pop);
    }
}

/// The reason panics are recorded under.
const PANIC_REASON: &str = "panic";
/// The exit code a panicking Rust process reports, matching its default.
const PANIC_EXIT_CODE: i32 = 101;
/// `"serve"`, `"db watch"` and `"db.watch"` all name the same command.
fn service_key(path: &str) -> String {
    path.split(|c: char| c.is_whitespace() || c == '.').filter(|p| !p.is_empty()).collect::<Vec<_>>().join(".")
}

/// How long a panic waits for the flush before the panic continues.
const PANIC_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
/// How long help, version and parse errors wait for the flush before exiting.
const EXIT_FLUSH_TIMEOUT: Duration = Duration::from_secs(3);

/// Instruments a clap command tree. Holds a copy of the tree (to know its
/// commands and flags) and the [`Client`] telemetry goes to.
#[derive(Clone, Debug)]
pub struct Telemetry {
    client: Client,
    root: Command,
    capture_panics: bool,
    capture_help: bool,
    capture_unknown: bool,
    capture_runs: bool,
    services: Vec<String>,
    service_options: ServiceOptions,
    outcome: Option<OutcomeFn>,
    verdicts: Vec<(String, Vec<i32>)>,
    exit_code: Option<ExitCodeFn>,
    command_end: Vec<CommandEndFn>,
    /// Shared by the clones of one `Telemetry`.
    id: Arc<()>,
}

impl Telemetry {
    /// Instruments `root`, recording through `client`. A disabled client makes
    /// every method here a plain pass-through.
    pub fn new(root: Command, client: &Client) -> Telemetry {
        Telemetry {
            client: client.clone(),
            root,
            capture_panics: true,
            capture_help: true,
            capture_unknown: true,
            capture_runs: true,
            services: Vec::new(),
            service_options: ServiceOptions::default(),
            outcome: None,
            verdicts: Vec::new(),
            exit_code: None,
            command_end: Vec::new(),
            id: Arc::new(()),
        }
    }

    /// Marks a long-running subcommand (`serve`, a daemon, a watcher) by its
    /// path below the root: `"serve"`, `"db watch"`. [`run`](Self::run)
    /// reports it as a service run ([`Client::start_service`]) instead of a
    /// command: the run starts before the handler and stops when it returns,
    /// with [`StopReason::Shutdown`] for `Ok`, [`StopReason::Error`] for `Err`
    /// (also recorded as an error) and [`StopReason::Panic`] for a panic. No
    /// command span is recorded for it. Call it once per such command.
    pub fn service(mut self, path: &str) -> Self {
        let key = service_key(path);
        if !key.is_empty() {
            self.services.push(key);
        }
        self
    }

    /// The options every service run started by [`run`](Self::run) uses.
    pub fn service_options(mut self, options: ServiceOptions) -> Self {
        self.service_options = options;
        self
    }

    /// Supplies the function that decides whether a run failed, for a CLI
    /// whose non-zero exit codes are not all failures. By default, and when
    /// `decide` returns [`CommandOutcome::ByExitCode`],
    /// [`verdict`](Self::verdict) and [`Classification::VERDICT`] decide, then
    /// any non-zero exit code is a failure.
    ///
    /// A run declared a success records no error, whatever its exit code,
    /// which is still reported. For example, a scanner that calls
    /// [`record_exit`](Self::record_exit) with 1 when it found something and
    /// returns `Err` when it broke:
    ///
    /// ```
    /// # let (cli, client) = (clap::Command::new("mycli"), argvio::Client::disabled());
    /// use argvio::CommandOutcome;
    ///
    /// let telemetry = argvio_clap::Telemetry::new(cli, &client).outcome(|exit| {
    ///     if exit.code == 1 && exit.error.is_none() {
    ///         CommandOutcome::Success
    ///     } else {
    ///         CommandOutcome::ByExitCode
    ///     }
    /// });
    /// ```
    ///
    /// `decide` is not called for a panic, always a failure, nor for a
    /// [`service`](Self::service). If it panics itself, it declares nothing.
    pub fn outcome(mut self, decide: impl Fn(Exit<'_>) -> CommandOutcome + Send + Sync + 'static) -> Self {
        self.outcome = Some(Callback(Arc::new(decide)));
        self
    }

    /// Says that the command at `path` (below the root, like
    /// [`service`](Self::service), `""` for the root itself) ending with one of
    /// `codes` states a result, such as findings or a failed assertion, rather
    /// than a failure: a scanner or a linter also exits non-zero when it works.
    /// It applies to a run recorded with no error, as
    /// [`record_exit`](Self::record_exit) does; for a handler that returns
    /// `Err`, classify it as [`Classification::VERDICT`]. It is the shorthand
    /// of [`outcome`](Self::outcome) for one command.
    pub fn verdict(mut self, path: &str, codes: &[i32]) -> Self {
        let key = service_key(path);
        self.verdicts.retain(|(k, _)| *k != key);
        self.verdicts.push((key, codes.to_vec()));
        self
    }

    /// Supplies the exit code of an `Err` returned by a handler, for a CLI that
    /// does not exit with 1 for all of them, from the command path and how the
    /// error was classified. It only says what is recorded: your code still
    /// exits by itself. Without it, and when `code` returns 0, the recorded
    /// code is 1.
    ///
    /// ```
    /// # let (cli, client) = (clap::Command::new("mycli"), argvio::Client::disabled());
    /// use argvio::ErrorCategory;
    ///
    /// let telemetry = argvio_clap::Telemetry::new(cli, &client)
    ///     .exit_code(|_path, error| if error.category == ErrorCategory::Network { 2 } else { 1 });
    /// ```
    pub fn exit_code(mut self, code: impl Fn(&str, Classification) -> i32 + Send + Sync + 'static) -> Self {
        self.exit_code = Some(Callback(Arc::new(code)));
        self
    }

    /// Adds a function called with the command path right before a command is
    /// recorded, however it ends (return, [`record_exit`](Self::record_exit),
    /// [`record_exit_error`](Self::record_exit_error) or panic), for what can
    /// only be recorded once it is over, such as steps gathered over several
    /// passes. It is not called for a [`service`](Self::service).
    pub fn command_end(mut self, end: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.command_end.push(Callback(Arc::new(end)));
        self
    }

    /// The outcome of a run: [`outcome`](Self::outcome) first, then the
    /// verdicts.
    fn outcome_of(&self, exit: Exit<'_>) -> CommandOutcome {
        let decided = self
            .outcome
            .as_ref()
            .and_then(|Callback(decide)| catch_unwind(AssertUnwindSafe(|| decide(exit))).ok())
            .unwrap_or_default();
        if decided != CommandOutcome::ByExitCode {
            return decided;
        }
        let verdict = match exit.error {
            Some(error) => error == Classification::VERDICT,
            None => self.is_verdict_code(exit.command_path, exit.code),
        };
        if verdict {
            CommandOutcome::Success
        } else {
            CommandOutcome::ByExitCode
        }
    }

    fn is_verdict_code(&self, path: &str, code: i32) -> bool {
        let key = below_root(path);
        self.verdicts.iter().any(|(k, codes)| *k == key && codes.contains(&code))
    }

    /// The exit code of a run whose handler returned an error.
    fn exit_code_of(&self, path: &str, error: Classification) -> i32 {
        self.exit_code
            .as_ref()
            .and_then(|Callback(code)| catch_unwind(AssertUnwindSafe(|| code(path, error))).ok())
            .filter(|&code| code != 0)
            .unwrap_or(1)
    }

    /// Whether `path` (the root's name first) is a marked service.
    fn is_service(&self, path: &str) -> bool {
        !self.services.is_empty() && self.services.contains(&below_root(path))
    }

    /// The client telemetry is recorded through.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Stops recording a command that panics, which is otherwise recorded as
    /// an internal error with exit code 101 (and flushed) before the panic
    /// continues unchanged.
    pub fn without_panic_capture(mut self) -> Self {
        self.capture_panics = false;
        self
    }

    /// Stops recording help usage.
    pub fn without_help_capture(mut self) -> Self {
        self.capture_help = false;
        self
    }

    /// Stops recording unknown-command attempts.
    pub fn without_unknown_command_capture(mut self) -> Self {
        self.capture_unknown = false;
        self
    }

    /// Makes [`run`](Self::run) a pure pass-through: nothing is recorded for
    /// the command, for a CLI that records commands itself with
    /// [`Client::record_command`].
    pub fn without_run_capture(mut self) -> Self {
        self.capture_runs = false;
        self
    }

    // --- parsing ------------------------------------------------------------

    /// Parses the process arguments like [`Command::get_matches`]: on `--help`,
    /// `--version` or a parse error it prints and exits as clap would, after
    /// recording what applies and flushing the client, since exiting skips any
    /// shutdown you would do afterwards.
    pub fn get_matches(&self) -> ArgMatches {
        self.get_matches_from(std::env::args_os())
    }

    /// [`get_matches`](Self::get_matches) over explicit arguments, the first
    /// of which is the binary name.
    pub fn get_matches_from<I, T>(&self, args: I) -> ArgMatches
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        match self.try_get_matches_from(args) {
            Ok(m) => m,
            Err(e) => {
                let _ = self.client.shutdown_with_timeout(EXIT_FLUSH_TIMEOUT);
                e.exit()
            }
        }
    }

    /// Parses `args` like [`Command::try_get_matches_from`], recording help
    /// usage and unknown commands, and returns clap's result unchanged. The
    /// error is yours to print and exit with; flush the client first.
    pub fn try_get_matches_from<I, T>(&self, args: I) -> Result<ArgMatches, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
        let result = self.root.clone().try_get_matches_from(args.clone());
        if let Err(err) = &result {
            // Whatever goes wrong while recording, the caller still gets
            // clap's own error.
            let _ = catch_unwind(AssertUnwindSafe(|| self.observe_parse_error(err, &args)));
        }
        result
    }

    fn observe_parse_error(&self, err: &clap::Error, args: &[OsString]) {
        match err.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand if self.capture_help => {
                let path = self.help_path(args);
                self.client.record_session_start();
                self.client.record_help_flag_usage(&path);
            }
            ErrorKind::InvalidSubcommand if self.capture_unknown => {
                if let Some(ContextValue::String(typed)) = err.get(ContextKind::InvalidSubcommand) {
                    self.record_unknown(args, typed);
                }
            }
            _ => {}
        }
    }

    /// The command path help was requested for: the registered subcommands
    /// named on the command line, down as far as they go. `help <cmd>` counts
    /// as help for `<cmd>`.
    fn help_path(&self, args: &[OsString]) -> String {
        let (_, tokens) = self.descend(args);
        join_path(self.root.get_name(), &tokens)
    }

    /// Records an attempt at a command that doesn't exist, with the nearest of
    /// the parent's commands as the suggestion. `typed` is used here and
    /// nowhere else: it never leaves this function.
    fn record_unknown(&self, args: &[OsString], typed: &str) {
        let (parent, tokens) = self.descend(args);
        let parent_path = join_path(self.root.get_name(), &tokens);
        let candidates: Vec<CommandCandidate> = parent
            .get_subcommands()
            .filter(|c| !c.is_hide_set())
            .flat_map(|c| {
                let path = format!("{parent_path} {}", c.get_name());
                std::iter::once(c.get_name().to_string())
                    .chain(c.get_visible_aliases().map(str::to_string))
                    .map(move |token| CommandCandidate::new(token, path.clone()))
            })
            .collect();
        let suggestion = nearest_command(typed, &candidates).map(str::to_string);
        // Registered on every attempt rather than once up front, so commands
        // added after construction are known too. The attempt is rare.
        self.client.set_known_commands(&command_paths(&self.root));
        self.client.record_session_start();
        self.client.record_unknown_command(suggestion.as_deref());
    }

    /// Walks `args` (binary name first) down the command tree, following only
    /// tokens that name a registered subcommand or alias. Returns the deepest
    /// command reached and the registered names on the way, never anything the
    /// user typed. Stops at `--`.
    fn descend<'a>(&'a self, args: &[OsString]) -> (&'a Command, Vec<String>) {
        let mut cmd = &self.root;
        let mut path = Vec::new();
        for arg in args.iter().skip(1) {
            let Some(token) = arg.to_str() else { continue };
            if token == "--" {
                break;
            }
            if token.starts_with('-') {
                continue;
            }
            if let Some(sub) = cmd.find_subcommand(token) {
                path.push(sub.get_name().to_string());
                cmd = sub;
            } else if token == "help" && cmd.find_subcommand("help").is_none() {
                continue; // clap's built-in `help <cmd>`
            }
        }
        (cmd, path)
    }

    // --- running ------------------------------------------------------------

    /// Runs `handler` with `matches` and records the command: the session
    /// start, the invocation (command path and the names of the flags the user
    /// set), then the completed command with its latency and exit code, plus
    /// an error of unknown category if the handler returned `Err` (see
    /// [`run_classified`](Self::run_classified)). The handler's result is
    /// returned unchanged. A panic is recorded as an internal error with exit
    /// code 101, the client flushed, and the panic continues.
    ///
    /// A handler that runs another command through `run`, on the same thread,
    /// records one run, as the command it ran.
    pub fn run<T, E>(&self, matches: &ArgMatches, handler: impl FnOnce(&ArgMatches) -> Result<T, E>) -> Result<T, E> {
        self.run_classified(matches, handler, |_| Classification::default())
    }

    /// [`run`](Self::run), classifying the handler's error with `classify`
    /// into the category (and optional reason) recorded on `cli.error.raised`.
    /// The error's text is never sent and `classify` should not derive the
    /// reason from it.
    pub fn run_classified<T, E>(
        &self,
        matches: &ArgMatches,
        handler: impl FnOnce(&ArgMatches) -> Result<T, E>,
        classify: impl FnOnce(&E) -> Classification,
    ) -> Result<T, E> {
        if !self.capture_runs {
            return handler(matches);
        }
        let (path, flags) = self.describe(matches);
        let service = self.is_service(&path);
        if !service {
            let nested = with_execution(&self.id, |e| e.delegated = Some((path.clone(), flags.clone())));
            if nested.is_some() {
                return self.run_nested(matches, handler, classify);
            }
        }
        self.client.record_session_start();
        self.client.record_command_invocation(&path, &flags.set);
        if service {
            return self.run_service(&path, matches, handler, classify);
        }
        let start = Instant::now();
        let started_at = std::time::SystemTime::now();

        let running = Running::enter(&self.id);
        let outcome = catch_unwind(AssertUnwindSafe(|| handler(matches)));
        let execution = running.leave();
        let recorded = execution.as_ref().is_some_and(|e| e.recorded);
        let inner = execution.as_ref().and_then(|e| e.classification);
        let (path, flags) = execution.and_then(|e| e.delegated).unwrap_or((path, flags));
        let result = match outcome {
            Ok(r) => r,
            Err(payload) => {
                if self.capture_panics {
                    if !recorded {
                        self.record_outcome(
                            &path,
                            &flags,
                            started_at,
                            start.elapsed(),
                            PANIC_EXIT_CODE,
                            Some(Classification { category: ErrorCategory::Internal, reason: Some(PANIC_REASON) }),
                            CommandOutcome::ByExitCode,
                        );
                    }
                    let _ = self.client.shutdown_with_timeout(PANIC_FLUSH_TIMEOUT);
                }
                resume_unwind(payload)
            }
        };
        if recorded {
            return result;
        }
        let (code, classification) = match &result {
            Ok(_) => (0, None),
            Err(e) => {
                // A command run by this one knows its own errors better than
                // a caller that doesn't classify them.
                let mut c = classify(e);
                if c == Classification::default() {
                    c = inner.unwrap_or(c);
                }
                (self.exit_code_of(&path, c), Some(c))
            }
        };
        let outcome = self.outcome_of(Exit { command_path: &path, code, error: classification });
        self.record_outcome(&path, &flags, started_at, start.elapsed(), code, classification, outcome);
        result
    }

    /// A `run` made by the handler of another one, which records it: only how
    /// it classifies its error is kept.
    fn run_nested<T, E>(
        &self,
        matches: &ArgMatches,
        handler: impl FnOnce(&ArgMatches) -> Result<T, E>,
        classify: impl FnOnce(&E) -> Classification,
    ) -> Result<T, E> {
        let result = handler(matches);
        if let Err(e) = &result {
            let c = classify(e);
            if c != Classification::default() {
                with_execution(&self.id, |execution| {
                    execution.classification.get_or_insert(c);
                });
            }
        }
        result
    }

    /// The service run of a marked command: started before `handler`, stopped
    /// with the reason its outcome gives.
    fn run_service<T, E>(
        &self,
        path: &str,
        matches: &ArgMatches,
        handler: impl FnOnce(&ArgMatches) -> Result<T, E>,
        classify: impl FnOnce(&E) -> Classification,
    ) -> Result<T, E> {
        let service = self.client.start_service(path, self.service_options.clone());
        let outcome = catch_unwind(AssertUnwindSafe(|| handler(matches)));
        let result = match outcome {
            Ok(r) => r,
            Err(payload) => {
                service.stop(StopReason::Panic, PANIC_EXIT_CODE);
                if self.capture_panics {
                    self.client.record_error_with_reason(path, ErrorCategory::Internal, PANIC_REASON);
                    let _ = self.client.shutdown_with_timeout(PANIC_FLUSH_TIMEOUT);
                }
                resume_unwind(payload)
            }
        };
        match &result {
            Ok(_) => service.stop(StopReason::Shutdown, 0),
            Err(e) => {
                let c = classify(e);
                service.stop(StopReason::Error, self.exit_code_of(path, c));
                self.record_classified(path, c);
            }
        }
        result
    }

    /// Records `matches`' command as having finished with `code`, for
    /// handlers that end the process themselves (`std::process::exit`) from
    /// inside: that bypasses [`run`](Self::run), so nothing would be recorded
    /// otherwise. Call it right before exiting, after
    /// [`record_session_start`](Client::record_session_start) has run (which
    /// [`run`](Self::run) does), then flush the client since nothing
    /// afterwards will:
    ///
    /// ```ignore
    /// if failed {
    ///     telemetry.record_exit(&matches, 1);
    ///     let _ = client.shutdown();
    ///     std::process::exit(1);
    /// }
    /// ```
    ///
    /// A non-zero code is also recorded as an error of unknown category, unless
    /// [`outcome`](Self::outcome) or [`verdict`](Self::verdict) says the
    /// command succeeded; use [`record_exit_error`](Self::record_exit_error)
    /// to classify it.
    ///
    /// Inside [`run`](Self::run), on the same thread, the command is recorded
    /// once: a handler that returns after this call adds nothing.
    pub fn record_exit(&self, matches: &ArgMatches, code: i32) {
        self.record_exit_inner(matches, code, None);
    }

    /// [`record_exit`](Self::record_exit) for a command that ends the process
    /// after a failure, classified as `classification` instead of unknown. A
    /// zero `code` with a classification still records the error.
    pub fn record_exit_error(&self, matches: &ArgMatches, classification: Classification, code: i32) {
        self.record_exit_inner(matches, code, Some(classification));
    }

    fn record_exit_inner(&self, matches: &ArgMatches, code: i32, classification: Option<Classification>) {
        if with_execution(&self.id, |e| std::mem::replace(&mut e.recorded, true)) == Some(true) {
            return;
        }
        let (path, flags) = self.describe(matches);
        let outcome = self.outcome_of(Exit { command_path: &path, code, error: classification });
        let error = classification.or_else(|| (code != 0).then(Classification::default));
        self.record_outcome(&path, &flags, std::time::SystemTime::now(), Duration::ZERO, code, error, outcome);
    }

    #[allow(clippy::too_many_arguments)]
    fn record_outcome(
        &self,
        path: &str,
        flags: &Flags,
        start: std::time::SystemTime,
        duration: Duration,
        exit_code: i32,
        error: Option<Classification>,
        outcome: CommandOutcome,
    ) {
        if !self.is_service(path) {
            for Callback(end) in &self.command_end {
                // One that panics must neither break the CLI nor stop the others.
                let _ = catch_unwind(AssertUnwindSafe(|| end(path)));
            }
        }
        self.client.record_command(CommandResult {
            path: path.to_string(),
            flag_names: flags.set.clone(),
            default_flag_names: flags.defaults.clone(),
            start: Some(start),
            duration,
            exit_code,
            outcome,
        });
        if let Some(c) = error.filter(|_| outcome != CommandOutcome::Success) {
            self.record_classified(path, c);
        }
    }

    fn record_classified(&self, path: &str, mut c: Classification) {
        // A verdict the CLI's outcome function overrode has no reason to send.
        if c == Classification::VERDICT {
            c = Classification::default();
        }
        match c.reason {
            Some(reason) => self.client.record_error_with_reason(path, c.category, reason),
            None => self.client.record_error(path, c.category),
        }
    }

    /// The command path and the flags of the command `matches` selected.
    fn describe(&self, matches: &ArgMatches) -> (String, Flags) {
        let mut tokens = Vec::new();
        let mut flags = Flags::default();
        let (mut cmd, mut m) = (&self.root, matches);
        loop {
            for arg in cmd.get_arguments().filter(|a| !a.is_positional()) {
                let name = flag_name(arg);
                let list = match value_source(m, arg.get_id().as_str()) {
                    Some(ValueSource::CommandLine) => &mut flags.set,
                    None | Some(ValueSource::DefaultValue) if !arg.is_hide_set() => &mut flags.defaults,
                    _ => continue,
                };
                if !list.contains(&name) {
                    list.push(name);
                }
            }
            // Only descend into subcommands the CLI registered: with
            // `allow_external_subcommands` the name is what the user typed.
            let Some((name, sub_matches)) = m.subcommand() else { break };
            let Some(sub) = cmd.find_subcommand(name) else { break };
            tokens.push(sub.get_name().to_string());
            cmd = sub;
            m = sub_matches;
        }
        // A global flag shows up at every level, set at one of them only.
        let Flags { set, defaults } = &mut flags;
        defaults.retain(|name| !set.contains(name) && name != "help" && name != "version");
        (join_path(self.root.get_name(), &tokens), flags)
    }
}

/// The key of a command path (the root's name first), as [`service_key`] gives.
fn below_root(path: &str) -> String {
    path.split_whitespace().skip(1).collect::<Vec<_>>().join(".")
}

fn join_path(root_name: &str, tokens: &[String]) -> String {
    std::iter::once(root_name).chain(tokens.iter().map(String::as_str)).collect::<Vec<_>>().join(" ")
}

/// The names, never values, of the flags of one run. A flag filled from an
/// environment variable is in neither list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Flags {
    /// The flags the user set on the command line.
    set: Vec<String>,
    /// The flags left at their default, hidden ones, `--help` and `--version`
    /// aside.
    defaults: Vec<String>,
}

fn value_source(m: &ArgMatches, id: &str) -> Option<ValueSource> {
    m.try_contains_id(id).unwrap_or(false).then(|| m.value_source(id)).flatten()
}

/// A flag's name for telemetry: its long name without dashes, else its short
/// name, else its id. Always something the CLI's author wrote in code.
fn flag_name(arg: &clap::Arg) -> String {
    arg.get_long()
        .map(str::to_string)
        .or_else(|| arg.get_short().map(String::from))
        .unwrap_or_else(|| arg.get_id().to_string())
}

/// The command path of `cmd` and of every command below it.
fn command_paths(root: &Command) -> Vec<String> {
    fn walk(cmd: &Command, prefix: &str, out: &mut Vec<String>) {
        out.push(prefix.to_string());
        for sub in cmd.get_subcommands() {
            walk(sub, &format!("{prefix} {}", sub.get_name()), out);
        }
    }
    let mut out = Vec::new();
    walk(root, root.get_name(), &mut out);
    out
}

#[cfg(test)]
mod tests {
    use clap::Arg;

    use super::*;

    fn cli() -> Command {
        Command::new("mycli")
            .version("1.4.0")
            .arg(Arg::new("verbose").long("verbose").short('v').num_args(0).global(true))
            .subcommand(
                Command::new("deploy")
                    .alias("ship")
                    .arg(Arg::new("force").long("force").num_args(0))
                    .arg(Arg::new("region").long("region").env("MYCLI_REGION_TEST_UNSET").num_args(1))
                    .arg(Arg::new("target").index(1))
                    .subcommand(Command::new("push").arg(Arg::new("tag").short('t').num_args(1))),
            )
            .subcommand(Command::new("status"))
            .subcommand(Command::new("secret-admin").hide(true))
    }

    fn telemetry() -> Telemetry {
        Telemetry::new(cli(), &Client::disabled())
    }

    fn describe(args: &[&str]) -> (String, Flags) {
        let t = telemetry();
        let m = t.root.clone().try_get_matches_from(args.iter().copied()).unwrap();
        t.describe(&m)
    }

    #[test]
    fn describes_the_command_path() {
        assert_eq!(describe(&["mycli"]).0, "mycli");
        assert_eq!(describe(&["mycli", "status"]).0, "mycli status");
        assert_eq!(describe(&["mycli", "deploy", "push"]).0, "mycli deploy push");
        assert_eq!(
            describe(&["mycli", "ship", "push"]).0,
            "mycli deploy push",
            "aliases resolve to the registered name"
        );
    }

    #[test]
    fn flag_names_only_never_values_or_positionals() {
        let (_, flags) = describe(&["mycli", "deploy", "--force", "--region", "eu-secret-1", "my-target"]);
        assert_eq!(flags.set, vec!["force", "region"]);
        assert_eq!(flags.defaults, vec!["verbose"]);
    }

    #[test]
    fn short_and_global_flags_are_named_once() {
        let (path, flags) = describe(&["mycli", "-v", "deploy", "push", "-t", "v1", "--verbose"]);
        assert_eq!(path, "mycli deploy push");
        assert_eq!(flags.set, vec!["verbose", "t"]);
        assert_eq!(flags.defaults, vec!["force", "region"]);
    }

    #[test]
    fn flags_from_env_or_defaults_are_not_the_user_setting_them() {
        std::env::set_var("MYCLI_REGION_TEST_SET", "x");
        let cmd = Command::new("c").arg(Arg::new("region").long("region").env("MYCLI_REGION_TEST_SET").num_args(1));
        let t = Telemetry::new(cmd, &Client::disabled());
        let m = t.root.clone().try_get_matches_from(["c"]).unwrap();
        assert!(m.contains_id("region"));
        assert_eq!(t.describe(&m).1, Flags::default(), "nor left at their default");
    }

    #[test]
    fn default_flags_leave_out_hidden_ones() {
        let cmd = Command::new("c")
            .arg(Arg::new("rate").long("rate").default_value("/home/someone/x").num_args(1))
            .arg(Arg::new("debug").long("debug").num_args(0).hide(true));
        let t = Telemetry::new(cmd, &Client::disabled());
        let m = t.root.clone().try_get_matches_from(["c"]).unwrap();
        assert_eq!(t.describe(&m).1, Flags { set: vec![], defaults: vec!["rate".into()] });
    }

    #[test]
    fn external_subcommand_names_are_never_reported() {
        let cmd = Command::new("c").allow_external_subcommands(true).subcommand(Command::new("known"));
        let t = Telemetry::new(cmd, &Client::disabled());
        let m = t.root.clone().try_get_matches_from(["c", "my-secret-plugin", "--token", "hunter2"]).unwrap();
        assert_eq!(t.describe(&m).0, "c");
    }

    #[test]
    fn help_path_follows_registered_commands_only() {
        let t = telemetry();
        let path = |a: &[&str]| t.help_path(&a.iter().map(OsString::from).collect::<Vec<_>>());
        assert_eq!(path(&["mycli", "--help"]), "mycli");
        assert_eq!(path(&["mycli", "deploy", "--help"]), "mycli deploy");
        assert_eq!(path(&["mycli", "deploy", "push", "-h"]), "mycli deploy push");
        assert_eq!(path(&["mycli", "help", "deploy"]), "mycli deploy");
        assert_eq!(path(&["mycli", "deploy", "--region", "nowhere", "--help"]), "mycli deploy");
        assert_eq!(path(&["mycli", "--help", "--", "status"]), "mycli");
    }

    #[test]
    fn command_table_lists_every_command() {
        assert_eq!(
            command_paths(&cli()),
            vec!["mycli", "mycli deploy", "mycli deploy push", "mycli status", "mycli secret-admin"]
        );
    }

    #[test]
    fn client_builder_uses_the_commands_name_and_version() {
        let b = client_builder(&cli(), "key");
        assert!(format!("{b:?}").contains("mycli") && format!("{b:?}").contains("1.4.0"));
        assert!(!format!("{b:?}").contains("key"), "the API key is never printed");
    }

    #[test]
    fn handler_results_pass_through_unchanged() {
        let t = telemetry();
        let m = t.root.clone().try_get_matches_from(["mycli", "status"]).unwrap();
        assert_eq!(t.run(&m, |_| Ok::<_, String>(7)), Ok(7));
        assert_eq!(t.run(&m, |_| Err::<i32, _>("bad".to_string())), Err("bad".to_string()));
    }

    #[test]
    fn panics_continue_after_being_recorded() {
        let t = telemetry();
        let m = t.root.clone().try_get_matches_from(["mycli", "status"]).unwrap();
        let r = catch_unwind(AssertUnwindSafe(|| t.run(&m, |_| -> Result<(), ()> { panic!("handler bug") })));
        assert!(r.is_err(), "the original panic must continue");
    }

    #[test]
    fn parse_errors_come_back_unchanged() {
        let t = telemetry();
        let err = t.try_get_matches_from(["mycli", "--no-such-flag"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnknownArgument);
        let err = t.try_get_matches_from(["mycli", "deploi"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidSubcommand);
        let err = t.try_get_matches_from(["mycli", "--help"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::DisplayHelp);
    }
}
