# argvio-rs

A Rust SDK for emitting CLI usage telemetry to Argvio's ingest server, built
around a tiered consent model that this crate enforces on the client side.
Works standalone for any Rust CLI; the `argvio-clap` crate drops into a
[clap](https://docs.rs/clap) CLI with a few lines in `main`.

This is the Rust sibling of [argvio-go](https://github.com/getargvio/argvio-go)
and [argvio-node](https://github.com/getargvio/argvio-node): the same taxonomy,
tiers, wire values and validation rules, so a CLI reports the same way whichever
language it is written in.

> **Status:** pre-v0.1.0. The wire values mirror the other two SDKs and the
> ingest server's allowlist. Treat the public API shape as stable until 0.1.0
> ships, and the exact wire values as provisional until they are checked against
> the server's schema file directly (see the `TODO(schema)` comment in
> `options.rs`).

| Crate | What it is |
|---|---|
| [`argvio`](crates/argvio) | The core SDK: client, consent tiers, taxonomy, OTLP export |
| [`argvio-clap`](crates/argvio-clap) | Automatic capture for a clap command tree |

## Install

```toml
[dependencies]
argvio = "0.1"
argvio-clap = "0.1" # only for clap CLIs
```

A recent stable Rust is required (the OpenTelemetry crates it builds on move
quickly; CI builds on stable).

## Quickstart: clap

```rust
use argvio_clap::Telemetry;
use clap::{Arg, Command};

fn main() {
    let cli = Command::new("mycli")
        .version("1.4.0")
        .subcommand(Command::new("deploy").arg(Arg::new("force").long("force").num_args(0)));

    // Name and version come from the clap command, so you don't declare them twice.
    let client = argvio_clap::client_builder(&cli, std::env::var("ARGVIO_API_KEY").unwrap_or_default())
        .endpoint("otel-collector.internal.example.com:4317")
        .build(); // never fails: on a problem the client is a safe no-op

    let telemetry = Telemetry::new(cli, &client);
    let matches = telemetry.get_matches(); // like Command::get_matches
    let result = telemetry.run(&matches, |_matches| -> Result<(), String> {
        // ... dispatch to your subcommands as usual ...
        Ok(())
    });

    let _ = client.shutdown(); // flush before the process exits
    if result.is_err() {
        std::process::exit(1);
    }
}
```

That captures the command path, the names of the flags used, exit code,
latency, help usage, panics, classified errors and mistyped commands. See
[docs/clap-integration.md](docs/clap-integration.md) for exactly what it hooks
and why clap needs a different shape than Cobra or yargs.

## Quickstart: without clap

```rust
use std::time::Instant;
use argvio::{ClientBuilder, CommandResult, ErrorCategory};

let client = ClientBuilder::new(api_key, "mycli", "1.4.0")
    .endpoint("otel-collector.internal.example.com:4317")
    .build();

client.record_session_start();
let start = Instant::now();
let outcome = run_command();
client.record_command(CommandResult {
    path: "mycli run".into(),
    duration: start.elapsed(),
    exit_code: if outcome.is_ok() { 0 } else { 1 },
    ..CommandResult::default()
});
if outcome.is_err() {
    client.record_error("mycli run", ErrorCategory::Internal);
}
let _ = client.shutdown();
```

## Consent tiers

Every signal this SDK emits carries a `cli.analytics.tier` attribute and is
shaped by the tier the current session resolved to:

| Tier | Adds |
|---|---|
| `Anonymous` (default) | aggregate invocation, exit-code, latency and error counts only, no identifiers; vendor product counters, durations and values; command steps (`record_step`) |
| `Basic` | command path, names of the flags set and left at their default, session and install IDs, error types and reasons, feature activations, process resource usage, binary size and startup overhead, shell, terminal, stdout TTY and Rust toolchain version, config customization count and auth state, when you report them |
| `Full` | reserved: nothing beyond `Basic` in this SDK |
| `OptIn` | raw error messages and stack traces, via `Client::opt_in()` only |

The SDK enforces this client-side: it is structurally difficult to call a
lower-tier method with a higher-tier field (`record_error` has no parameter for
a stack trace at all; that only exists on the `OptInScope` returned by
`Client::opt_in()`, which only exists at `Tier::OptIn`). Server-side allowlist
stripping is a backstop, not the primary mechanism. See
[docs/consent.md](docs/consent.md) for the full model, how a
`ConsentProvider` resolves the tier, and how to write your own.

## Config customization and auth state

Two session facts only your CLI knows, both optional, sent on the session start
event at `Basic` and above:

```rust
let client = ClientBuilder::new(api_key, "mycli", version)
    // How many config keys differ from their defaults (a count, never names).
    .config_customized_count_fn(|| cfg.count_non_default() as i64)
    // authenticated, anonymous or unknown.
    .auth_state_fn(|| if token.is_empty() { AuthState::Anonymous } else { AuthState::Authenticated })
    .build();
```

`config_customized_count(n)` and `auth_state(state)` take a fixed value instead.
The `_fn` forms run once, at session start and only at `Basic` and above; a
callback that panics just leaves its attribute out. The count is clamped to
0-1000. Only the number and the enum can be passed: never key names or values,
and never a user name, account ID or token.

## Error reasons

`record_error_with_reason("mycli deploy", ErrorCategory::Auth, "no-token")`: a
fixed-vocabulary cause within the error's category, sent as `cli.error.reason`
at `Basic` and above. It must match `^[a-z0-9][a-z0-9._-]*$` (at most 64 bytes)
or it is dropped. Never derive it from the error's text or user input; the SDK
does not scrub it.

## Product counters

```rust
client.record_counter_with_label("openapi.scheme", 1, "bearer");
```

Counts something specific to your product, with an optional label. Calls are
summed in memory and sent as one data point per name and label when the client
flushes, so a hot loop is cheap. A zero `n`, or a name or label that is not
`^[a-z0-9][a-z0-9._-]*$` or is over 64 bytes, is dropped (not scrubbed).

> **Warning: counters are accepted at the anonymous tier.** They are sent even
> from CI and when the user has made no consent choice. The name and label go
> out as-is, so they must be fixed identifiers chosen in code, **never user
> input, file paths, host names, URLs, tokens or anything derived from them.**
> What is sent: the name, the label, the command name, and the usual CLI
> version, OS, architecture and CI flag; no session ID, and the install ID only
> at `Basic` and above (for reach). See [docs/consent.md](docs/consent.md).

### Counters with dimensions

```rust
use argvio::MetricOptions;

let vulns = client.counter("vulns.found", MetricOptions::new().dims(["severity", "check"]));
vulns.add(1, &["high", "bola"]);
```

When one label isn't enough, declare a handle once with up to three named
dimensions (`MAX_DIMS`) and pass one value per key, in the same order, on each
call. Each is sent as a `cli.dim.<key>` attribute; the server breaks the counter
down by any of them. A call with the wrong number of values, or an invalid one,
is dropped. `client.duration("scan.run", MetricOptions::new().dims(["target"]))`
does the same for durations, with `.record(duration, &[values])`. Same warning
as above.

### Per-run values

```rust
let per_scan = client.value("scan.findings", MetricOptions::new().dims(["severity"]));
per_scan.record(found as f64, &[sev]); // once per run, zeros included

client.value("spec.size", MetricOptions::new().unit(Unit::Bytes)).record(spec.len() as f64, &[]);
```

A quantity recorded once per run is sent as the `cli.value` histogram, so the
server keeps its distribution. **Record zeros**: a run that records nothing
isn't counted at all. Units are `Count` (default), `Bytes` and `Percent`.
Values must be finite and not negative. Same anonymous-tier warning.

## Product durations

```rust
client.record_duration_with_label("john.run", start.elapsed(), "hmac-sha256");
```

Aggregated in memory into a histogram (milliseconds) and sent as one data point
per name and label when the client flushes. A zero duration, or an invalid name
or label, is dropped. Same anonymous-tier warning as counters.

## Long-running commands (service mode)

A command that runs for hours or days (`serve`, a daemon, a watcher) is
reported as a **service run** instead of a command. A command span sent at
exit would show nothing while it runs, nothing if it is killed, and skew
command latency.

```rust
let service = client.start_service("mycli serve", ServiceOptions::default());
let result = server.run();
service.stop(StopReason::for_result(&result), if result.is_ok() { 0 } else { 1 });
```

With `argvio-clap`, mark the command and `Telemetry::run` does it for you,
including `StopReason::Panic` on a panic:

```rust
let telemetry = Telemetry::new(cli(), &client).service("serve");
```

| Event | When | Carries |
|---|---|---|
| `cli.service.started` | once | command, heartbeat interval, deployment kind (`kubernetes`, `container`, `systemd`, `launchd`, `unmanaged`; see `detect_deployment`, or `ServiceOptions::deployment`) |
| `cli.service.heartbeat` | every interval (default 15 min, 1 min to 1 h), and on `Service::heartbeat` | uptime; at `Basic`+ current (Linux) and peak resident memory and CPU time |
| `cli.service.stopped` | on `stop`, or when the `Service` is dropped (`panic` while unwinding, `other` otherwise) | uptime, stop reason, exit code; at `Basic`+ peak memory and CPU time |

Each lifecycle event is flushed when sent. A process killed before `stop`
stops sending heartbeats, and the server counts it as lost after three
intervals. At each heartbeat the client asks its `ConsentProvider` again: a
lower tier applies from then on, a higher one takes a restart.

In containers, whose file system (and stored install ID) is lost on restart,
set `ARGVIO_INSTALL_ID` to a UUID that stays the same for the deployment.

Metrics are exported as deltas, so a process that exports every period never
has the same count added twice.

### Settings and gauges

Send a snapshot of the service's settings when it starts, and again after a
configuration reload, and sample readings at every heartbeat:

```rust
let service = client.start_service(
    "mycli serve",
    ServiceOptions::default()
        .setting("storage", "postgres")
        .setting("tls", "on")
        .gauge("conns.open", Unit::Count, move || pool.size() as f64),
);
// after a reload:
service.report_settings([("storage", "sqlite"), ("tls", "off")]);
```

> **Settings are sent at every tier.** Keys and values must be fixed
> identifiers from code (`^[a-z0-9][a-z0-9._-]*$`, 64 bytes): a backend name,
> `on`/`off`, a mode. Never a path, host, URL, port, user-typed size or secret.
> Invalid entries are dropped, and only the first 32 settings by key are sent.

A gauge's reading is recorded as a `cli.value` data point at every heartbeat,
so the server reports its distribution over the service's life. Negative,
non-finite or panicking readings are skipped.

### Operations

A long-running process handles many operations: HTTP routes, RPC methods,
jobs. `record_operation` aggregates them in the process (a histogram per name,
kind and outcome, exported periodically), so a call per request is cheap and
never sends one record per request:

```rust
client.record_operation("job.reindex", OperationKind::Job, Outcome::Ok, elapsed);
```

The `argvio-tower` crate records them for any tower service:

```rust
// axum (feature "axum"): named after the matched route, "GET /users/{id}".
let app = Router::new().route("/users/{id}", get(user)).layer(OperationLayer::http(client.clone()));
// tonic: named after the method, "/pkg.Users/Get", outcome from grpc-status.
Server::builder().layer(OperationLayer::grpc(client.clone())).add_service(svc);
```

> **Operation names are templates.** They are accepted at every tier, so a
> name must come from the product's code or router, never a concrete path or
> query string. Names failing the server's pattern are dropped; past 200
> distinct names in a process, new ones are recorded as `other`. Requests that
> match no route are recorded as `unmatched`, calls whose future is dropped as
> `canceled`.

## Outcome of a command

A non-zero exit code counts as a failure by default. A scanner or a linter
also exits non-zero to say it found something, often with the same code as
when it breaks, so each CLI can decide:

```rust
let telemetry = Telemetry::new(cli, &client).outcome(|exit| {
    if exit.code == 1 && exit.error.is_none() { // found something; a failure has an error
        CommandOutcome::Success
    } else {
        CommandOutcome::ByExitCode
    }
});
```

A run declared a success records no error and doesn't count in the error rate.
Its exit code is still reported. Without clap, set `CommandResult::outcome`.

Most commands need no function. Mark the exit codes that state a result, or
classify the handler's error as one:

```rust
// exiting 1 through record_exit is a success
let telemetry = Telemetry::new(cli, &client).verdict("scan", &[1]);

telemetry.run_classified(&matches, dispatch, |err| match err {
    MyError::Mismatch => Classification::VERDICT,
    _ => ErrorCategory::Internal.into(),
});
```

An `Err` is recorded with exit code 1. A CLI that exits with another one for
some errors says which with `exit_code`; it still exits by itself:

```rust
let telemetry = Telemetry::new(cli, &client)
    .exit_code(|_path, error| if error.category == ErrorCategory::Network { 2 } else { 1 });
```

A handler that runs another command through `telemetry.run`, on the same
thread, records one run, as the command it ran.

## Steps of a command

A command that does several distinct things (the checks of a scan, the phases
of a build) can report each one, so a trace of the run shows what it did, how
long each part took and how it ended:

```rust
client.record_step(Step {
    name: "jwt.alg_none".into(),
    status: StepStatus::Ok, // or Skipped, Error with a reason
    start: Some(started_at),
    duration: start.elapsed(),
    runs: 12, // one step over 12 items, reported once
    findings: vec!["jwt-alg-none".into()],
    clean_findings: vec!["jwt-weak-secret".into()],
    ..Step::default()
});
```

Each step is a `cli.step.<name>` span under the command's own span. Record
steps before the command ends (`argvio-clap` records the command for you). At
most 400 are sent per command, so report a step repeated over many items once,
with `runs`.

When a step is only complete once the command is over, such as a check run on
several targets, record it from `Telemetry::command_end`, which runs right
before the command is recorded, however it ends.

> **Steps are accepted at every tier**, anonymous included, like counters.
> Names, reasons and findings must be identifiers fixed in your code, never
> user input. Values that don't match `^[a-z0-9][a-z0-9._-]*$` are dropped.

## Pointing at a collector

There is no hosted default endpoint: pass `.endpoint(..)` explicitly. If it's
omitted, the builder falls back to the standard `OTEL_EXPORTER_OTLP_ENDPOINT`
environment variable; if that's also unset, `build()` returns a disabled no-op
`Client` that carries an error (`client.init_error()`), and `try_build()`
returns that error.

```rust
ClientBuilder::new(api_key, "mycli", "1.4.0").endpoint("otel-collector.internal.example.com:4317")
```

For a collector on `localhost` without TLS, also pass `.insecure()`.
`.endpoint(..)` also accepts a URL (`https://collector.example.com:4317`); an
`http://` scheme implies insecure. If the target only accepts OTLP/HTTP rather
than gRPC (common behind corporate proxies), add `.http_transport()` and pass a
base URL: the per-signal path (`/v1/traces`, `/v1/metrics`, `/v1/logs`) is
appended for you.

The gRPC transport runs on a small Tokio runtime that the client creates and
owns (one worker thread), so it works from a plain `fn main` and from inside an
async runtime alike, and never touches your own runtime. The HTTP transport
needs no runtime. TLS (both transports) is on by default via the `tls` feature;
disable default features for a plaintext-only build.

> **Note:** `OTEL_EXPORTER_OTLP_ENDPOINT` is the only `OTEL_*` variable argvio
> itself reads. The endpoint, auth header and timeouts are always set
> explicitly, so your CLI's own OpenTelemetry configuration can't redirect
> them. The underlying exporters still apply standard variables for settings
> argvio leaves unset. If your CLI's environment defines
> `OTEL_EXPORTER_OTLP_ENDPOINT` for unrelated instrumentation, pass
> `.disable_otel_env_fallback()` so a missing `.endpoint(..)` always fails
> construction instead of silently picking it up.

## Disabling telemetry

```rust
let client = ClientBuilder::new(api_key, "mycli", "1.4.0").disabled().build();
```

or set `ARGVIO_DISABLED=1`. Either produces a `Client` that performs **zero
network calls** and adds negligible overhead; `disabled_client_makes_zero_network_calls`
in `crates/argvio/tests/http_wire.rs` asserts it against a real listener.

The `DO_NOT_TRACK` environment variable ([convention](https://do-not-track.dev))
is also honored automatically: if set to a truthy value, the client disables
itself the same way. Running in CI (common CI env vars detected automatically)
caps the tier at `Anonymous` when you use `EnvConsentProvider`, rather than
disabling outright.

## Performance

Telemetry is dispatched to a bounded background queue and never blocks command
execution; on overflow, records are dropped and counted in-process
(`Client::stats().queue_overflow_dropped`), never applying backpressure to the
host CLI. Measured in release mode on a developer laptop
(`cargo test -p argvio --release --test bench -- --ignored --nocapture`):

```
disabled: record_command_invocation                 3 ns/call
disabled: record_counter                           11 ns/call
enabled/basic: record_command_invocation          726 ns/call
enabled/basic: record_counter                     245 ns/call
enabled/basic: counter handle .add (2 dims)       273 ns/call
```

Everything on the network path happens on background threads. Export and
shutdown are bounded by timeouts (`export_timeout`, `shutdown_timeout`), and the
resilience tests prove it against an unreachable collector and one that accepts
connections and never answers.

## Reliability

No public method panics into the host CLI: each one contains panics internally
(counted in `Client::stats().recovered_panics`, and printed to stderr only with
`ARGVIO_DEBUG=1`). A panic hook installed by your program, or Rust's default
one, still runs for a contained panic; there are no known panic paths.
`Client` is `Clone + Send + Sync`, and every method works on a disabled client.

`flush` and `shutdown` block the calling thread (bounded by the shutdown
timeout, 5 seconds by default). From async code, call them through
`spawn_blocking`. Call `shutdown` before the process exits: anything still
buffered when the process ends is lost, and exiting through
`std::process::exit` skips destructors.

## Documentation

- [docs/consent.md](docs/consent.md): the tier model in depth
- [docs/clap-integration.md](docs/clap-integration.md): what `argvio-clap`
  captures automatically, what still needs a manual call, and why
- [CONTRIBUTING.md](CONTRIBUTING.md): ground rules for changes here (this SDK
  is embedded in many vendors' CLIs; treat it accordingly)

## License

MIT, see [LICENSE](LICENSE).
