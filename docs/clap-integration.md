# clap integration

`argvio-clap` wires automatic telemetry capture into a
[clap](https://docs.rs/clap) 4 command tree. This document covers what it
captures, what it deliberately doesn't, why its shape differs from the Cobra and
yargs integrations, and a worked example.

## The shape

```rust
let cli = Command::new("mycli").version("1.4.0") /* ...subcommands... */;

let client = argvio_clap::client_builder(&cli, api_key)
    .endpoint("otel-collector.internal.example.com:4317")
    .build();
let telemetry = Telemetry::new(cli, &client);

let matches = telemetry.get_matches();
let result = telemetry.run(&matches, |m| dispatch(m));

let _ = client.shutdown();
```

`client_builder` returns an ordinary `argvio::ClientBuilder` named and versioned
after the command (`Command::get_name`, `Command::get_version`), so you don't
declare them twice and every other option works as usual. If you build the client
some other way, pass it to `Telemetry::new` the same.

## Why this isn't a one-liner like `cobrasdk.Instrument`

Cobra runs your command, so a library can wrap `RunE` and hook help. clap doesn't:
`Command::get_matches` returns an `ArgMatches` and **you** dispatch on it. There is
nothing for a library to wrap. So the integration meets your program at the three
points it naturally has:

**1. Parsing: `get_matches`, `get_matches_from`, `try_get_matches_from`.**
These call clap's own parser and look at the result.

- `--help` / `-h` / `help <cmd>` never produce matches: clap returns an error of
  kind `DisplayHelp`. It is recorded as `cli.help.viewed` for the command the
  help was asked for (found by following only tokens that name a *registered*
  subcommand, so an option value that happens to be a word never counts).
- A mistyped subcommand is an error of kind `InvalidSubcommand`. It is recorded as
  `cli.command.unknown`, with the nearest of the parent's visible commands (by edit
  distance, as a suggestion) at `Basic` and above. The CLI's whole command table
  is registered with the client so only a command you actually have can ever be
  sent.
- Every other parse error (an unknown flag, a missing argument, a bad value) is
  left alone, and **clap's behaviour never changes**: `get_matches` prints and
  exits with the same code, and `try_get_matches_from` returns the same error. The
  only addition is that `get_matches` flushes the client before it exits, because
  exiting skips any `shutdown` you'd do afterwards.

**2. Running: `run`, `run_classified`.** Your dispatch function goes inside. They
record, in order: the session start, the invocation (command path, plus the *names*
of the flags the user set), and after your handler returns the completed command
with its latency and exit code (0 for `Ok`, 1 for `Err`). A handler error is
additionally recorded as a classified error. The handler's `Result` is returned
unchanged, so `?` and your own exit handling work as before.

- A **panic** in the handler is recorded (exit code 101, category `internal`,
  reason `panic`), the client is flushed, and the *same panic continues*. Turn it
  off with `without_panic_capture`.
- Only flags the user wrote **on the command line** count: a flag filled from an
  environment variable or a default is not the user setting it, and positional
  arguments are values, not flags. Flag names are the long name (`force` for
  `--force`), else the short name, else the argument id.
- Flags left at their default are reported apart, on the command span, without
  hidden ones, `--help` and `--version`. A flag filled from an environment
  variable is in neither list.
- Subcommand names that come from `allow_external_subcommands` are what the user
  typed, so they are never reported: the command path stops at the last
  *registered* command.

**3. Exiting: `record_exit`, `record_exit_error`.** If a handler calls
`std::process::exit` itself, it bypasses `run`. Record first, flush, then exit:

```rust
telemetry.record_exit_error(&matches, Classification { category: ErrorCategory::Network, reason: Some("timeout") }, 1);
let _ = client.shutdown();
std::process::exit(1);
```

## Classifying errors

By default a handler `Err` is recorded with category `unknown`. `run_classified`
takes a function from your error type to a `Classification`:

```rust
telemetry.run_classified(&matches, dispatch, |err: &MyError| match err {
    MyError::NoToken => Classification { category: ErrorCategory::Auth, reason: Some("no-token") },
    MyError::Timeout => ErrorCategory::Timeout.into(),
    _ => ErrorCategory::Internal.into(),
});
```

The error's own text is never sent, and the closure receives your concrete error
type, so you can `match` on it. The `reason` is a `&'static str` precisely so it
has to be a fixed identifier written in code; it must match
`^[a-z0-9][a-z0-9._-]*$` or the SDK drops it.

## Exit codes that aren't failures

A non-zero exit code is a failure unless `outcome` says otherwise. It is called
with the command path, the exit code and the error's `Classification` (none
after `record_exit`), and a run it calls a `Success` records no error. See
[Outcome of a command](../README.md#outcome-of-a-command).

For the common cases, no function is needed:

| To say | Use |
|---|---|
| `record_exit` with this code is a result, such as findings | `.verdict("scan", &[1])`, `""` for the root command |
| this `Err` is a result | classify it as `Classification::VERDICT` |
| this `Err` makes the CLI exit with another code than 1 | `.exit_code(\|path, error\| …)` |

## Steps gathered over a whole command

`.command_end(|path| …)` runs right before a command is recorded, however it
ends (return, `record_exit`, `record_exit_error` or panic), so steps that are
only complete then can be recorded from it. It is not called for a service.

## Recorded once

`record_exit` followed by a normal return records the command once, and a
handler that runs another command through `telemetry.run` records one run, as
the command it ran, with the caller's error. Both work on the thread `run` was
called on.

## Turning parts off

`without_help_capture`, `without_unknown_command_capture`, `without_panic_capture`
and `without_run_capture` (a pure pass-through, for CLIs that call
`Client::record_command` themselves).

## Long-running commands

Mark the subcommands that run until stopped (`serve`, a daemon, a watcher):

```rust
let telemetry = Telemetry::new(cli(), &client)
    .service("serve")
    .service("db watch")
    .service_options(ServiceOptions::default().heartbeat_interval(Duration::from_secs(300)));
```

`run` then reports them as service runs (`Client::start_service`) instead of
commands: the run starts before the handler and stops when it returns.

| The handler | Stop reason | Error recorded |
|---|---|---|
| returns `Ok` | `shutdown` | no |
| returns `Err` | `error` | yes, classified as usual |
| panics | `panic` | yes, reason `panic` (unless panic capture is off) |

No command span or completed event is sent for them; the invocation event still
is.

## What it does not capture

- Flag **values**, positional arguments and environment values, at any tier.
- What was typed for an unknown command.
- clap parse errors other than an unknown subcommand. They happen before any
  command is chosen, so there is no command to attribute them to.
- Anything about subcommands you dispatch yourself outside `run`.

## A worked example

[`crates/argvio-clap/examples/mycli.rs`](../crates/argvio-clap/examples/mycli.rs)
is a complete CLI: a consent chain (CI cap, then the user's stored choice, then
anonymous), classified errors, and flushing before exit.

```bash
cargo run -p argvio-clap --example mycli -- deploy --force
```

Without an endpoint the client is a safe no-op: the example prints why and
otherwise behaves exactly as it would without telemetry.
