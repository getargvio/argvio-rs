# Consent model

This document describes the four-tier consent model from this SDK's
perspective: what each tier unlocks, how the tier for a session gets resolved,
and how to plug in your own storage for the user's choice. It describes the
behaviour this crate implements and tests; the wire values are the ones shared
with `argvio-go` and `argvio-node`.

> **Schema status:** the tier→field mapping mirrors the other two SDKs and the
> server allowlist they were checked against. Search this repo for
> `TODO(schema)` before relying on exact wire values in a production
> integration; the shape of the API (which method requires which tier) is stable
> regardless.

## The four tiers

```rust
pub enum Tier { Anonymous, Basic, Full, OptIn }
```

Tiers are strictly ordered: each is a superset of the tier below it.
`Tier::allows(required)` is how the SDK (and you, if you want) checks this:
`Tier::Full.allows(Tier::Basic)` is true, `Tier::Basic.allows(Tier::Full)` is
false. Wire values (`Tier::as_str`): `anonymous`, `basic`, `full`, `optin_plus`
(`opt-in`, the value older SDK versions wrote, is still read from consent files).

### `Tier::Anonymous` (default)

No persistent or cross-invocation identifiers, no flag names. Every method still
emits *something* at this tier, so vendors get install and usage volume numbers
even from users who've never made a choice.

| Method | What's emitted at Anonymous |
|---|---|
| `record_session_start` | `cli.session.started` with no identifiers, no binary size, startup time, environment, config count or auth state (the install method, if you set one) |
| `record_command_invocation` | `cli.command.invoked` with the command name; no flag names, no session ID |
| `record_command` | the `cli.command.<name>` span, the `cli.command.invocations` and `cli.command.duration` metrics, and `cli.command.completed`, with name, exit code, duration and, when declared, the outcome (`success` or `failure`); no flag names, no resource usage, no IDs |
| `record_step` | a `cli.step.<name>` span: name, status, reason, counts and finding identifiers, all fixed in your code, sharing a random trace ID with the command's span and events |
| `record_help_flag_usage` | `cli.help.viewed` with the command name |
| `record_error` | the `cli.errors` metric by command; no category, no event |
| `record_feature_activated` | nothing |
| `record_unknown_command` | a bare `cli.command.unknown` event: an attempt happened, nothing else |
| `record_counter`, `counter(..).add` | a `cli.counter` data point: name, label or dimensions, command name |
| `record_duration`, `duration(..).record` | a `cli.measure` histogram point, same attributes |
| `value(..).record` | a `cli.value` histogram point, same attributes plus the unit |

Every record also carries the `cli.analytics.tier` attribute, and the resource
carries the CLI name and version, OS, architecture and a CI flag
(`cli.is_ci`, plus `cli.ci_provider` when detected).

### `Tier::Basic`

Adds, on top of Anonymous:

- A per-process **session ID** (`cli.session_id`): 128 random bits generated
  once per `Client`, not persisted, not a user or device identifier.
- A per-install **install ID** (`cli.install_id`): a random UUID stored in the
  CLI's config directory (`argvio-install-id`, next to the consent file, mode
  0600) the first time it is needed, never derived from the user or machine.
  Change where it lives with `install_id_path`, or never create one with
  `without_install_id`. It is read and written on the background worker, never
  on the caller's thread; vendor metrics carry it once it has loaded.
- **Flag names**, never values, on `cli.command.invoked` and the command span.
  The span also has the names of the flags left at their default
  (`cli.flag.defaults`), without the default itself, which can be computed on
  the user's machine.
- **Error types** and **reasons**: `record_error` adds `cli.error.type` and emits
  `cli.error.raised`; `record_error_with_reason` adds `cli.error.reason`.
- **Feature activations**: `record_feature_activated`, once per feature per
  process.
- **Process resource usage** on the command span: peak resident memory
  (`cli.process.peak_rss_bytes`) and CPU time (`cli.process.cpu_time_ms`). They
  cover the whole process, so in a long-lived process they are cumulative.
  Omitted where the platform can't measure them (Windows).
- **Binary size** (`cli.binary.size_bytes`) and **startup overhead**
  (`cli.startup.duration_ms`) on the session start event. Rust has no portable
  process start time: startup is measured from `ClientBuilder::new` (or from
  `argvio::mark_process_start()`, if you call it first in `main`).
- **Environment** on the session start event: shell (`cli.shell`), terminal
  (`cli.terminal`), whether stdout is a terminal (`cli.stdout.is_tty`),
  `cli.runtime.name` (always `rust`) and `cli.runtime.version` (the `rustc`
  release the CLI was built with, build suffixes stripped). Shell and terminal
  each come from a small fixed vocabulary, `other` for anything unrecognised and
  `unknown` for a terminal nothing identifies; **no path or raw environment value
  is ever sent**, so a spoofed variable can at worst read as `other`. Detection
  reads environment variables and checks stdout once, with no subprocesses.
- **Config customization and auth state** (below).
- The suggestion on **unknown commands** (below).

### `Tier::Full`

Reserved for fields the server allowlist permits at this level. This SDK sends
nothing extra at `Full` beyond `Basic`.

### `Tier::OptIn`

The explicit opt-in tier: raw error detail. Never the default; a vendor or user
must positively select it. It is reachable only through `Client::opt_in()`, which
returns `Some(OptInScope)` if and only if the resolved tier is `OptIn`:

```rust
if let Some(scope) = client.opt_in() {
    scope.record_error_detail("mycli deploy", &err);
    // or, with a stack trace you chose to capture:
    scope.record_error_detail_with_stack("mycli deploy", &err, &stack);
}
```

There is no method anywhere outside `OptInScope` that accepts an error message
or stack trace, so raw content cannot be passed through a lower-tier path by
mistake. The scope re-checks the tier on every call.

## Config customization and auth state

Two session facts only your CLI knows, sent on the session start event at `Basic`
and above, set on the builder:

- `config_customized_count(n)` / `config_customized_count_fn(f)`: how many config
  keys differ from their defaults, as `cli.config.customized_count`, clamped to
  0-1000.
- `auth_state(state)` / `auth_state_fn(f)`: `AuthState::{Authenticated, Anonymous,
  Unknown}`, as `cli.auth.state`.

The types are the privacy control: an integer and a fixed enum can't carry a key
name, a value, a user name or a token. The `_fn` forms run once, on the caller's
thread, only at `Basic` and above, so a user who hasn't consented never has their
config or credentials read on telemetry's behalf; a callback that panics just
leaves its attribute out.

## Error reasons

`record_error_with_reason` takes a reason, sent as `cli.error.reason` at `Basic`
and above. It must match `^[a-z0-9][a-z0-9._-]*$` and be at most 64 bytes, or it
is dropped (the error is still recorded without it). It must be a fixed
identifier chosen in code, never the error's message or anything derived from
user input: the SDK validates its shape, it can't tell whether you derived it
from something sensitive.

## Product counters are accepted at the anonymous tier

`record_counter` sends the `cli.counter` metric at **every** tier, including
`Anonymous`, so it is reported from CI and from users who granted no consent.
What is sent: the counter's name, the label if any, the command name last passed
to `record_command_invocation` if any, and the usual CLI version, OS,
architecture and CI flag. No session ID. At `Basic` and above, also the install
ID, so the server can count the installs a metric reached.

Because of that, name and label **must be fixed identifiers chosen in code**
(`"openapi.scheme"`, `"bearer"`), never user input, file paths, host names, URLs,
tokens or anything derived from them. The SDK doesn't scrub them: it only drops
a call whose name or label doesn't match `^[a-z0-9][a-z0-9._-]*$` or is over 64
bytes. A call with an invalid label is dropped rather than sent without it, so a
bad label can't silently merge into the unlabelled counter.

## Product durations are accepted at the anonymous tier

`record_duration` is the same, for the `cli.measure` histogram in milliseconds,
with the same rules and the same warning.

## Product values are accepted at the anonymous tier

`value(..).record(v, ..)` sends the `cli.value` histogram: a quantity recorded
once per run, with its unit (`1`, `By` or `%`). Values must be finite and not
negative. Record zeros: a run that records nothing isn't counted. Same rules and
the same warning.

## Dimensions are accepted at the anonymous tier

`counter`, `duration` and `value` handles take up to `MAX_DIMS` (3) named
dimensions via `MetricOptions::dims`. Each key is sent as a `cli.dim.<key>`
attribute. Keys and values follow the same rules as names; a handle with an
invalid or repeated key, or a call with the wrong number of values or an invalid
one, drops. Same warning: keys and values go out at the anonymous tier and must
be fixed identifiers from code.

## Unknown commands

`record_unknown_command(suggestion)` records one attempt to run a command that
doesn't exist, as a `cli.command.unknown` event with no command name, flags,
session or install ID and an empty body.

The typed text is deliberately not a parameter: a mistyped command is arbitrary
user input and may be a secret, a path or a sentence, so the SDK accepts none of
it, nor anything derived from it (a prefix, a hash, a length). `suggestion` is the
nearest command *your CLI* knows, chosen from your own command table (see
`nearest_command`). It is sent only if it names a command registered with
`set_known_commands`, and only at `Basic` and above; the SDK reports the
*registered* string, never the one you passed, so nothing the caller supplied
can reach the wire. `argvio-clap` does all of this for you.

## What's never captured, at any tier

- Flag **values**, positional arguments, environment variable values.
- What the user typed for an unknown command.
- Error messages and stack traces (except at `OptIn`, through `OptInScope`).
- File paths, host names, user names, account IDs, tokens.
- Any free-form string you didn't write in code.

## How the tier gets resolved

1. `ARGVIO_DISABLED=1`, `DO_NOT_TRACK` (any value except empty, `0`, `false`) or
   `ClientBuilder::disabled()` disable the client entirely: zero network calls.
2. Otherwise the builder's `ConsentProvider` is asked, once, at construction. A
   provider that errors, panics or takes over 2 seconds falls back to
   `default_tier` (`Anonymous` unless you changed it).
3. With no provider, `default_tier` is used directly.

The tier never goes up for the life of the `Client`; consent is not expected to
change mid-invocation of a short-lived CLI command.

**Long-running commands** are the exception. A service run
(`Client::start_service`) can last days, so at every heartbeat the client asks
the provider again (an error, panic or timeout counts as `default_tier`). A
lower tier applies at once to every record the client sends from then on; a
higher one is ignored until the process restarts.

## `ConsentProvider`

```rust
pub trait ConsentProvider: Send + Sync {
    fn resolve(&self) -> Result<Tier, Error>;
}
```

A closure `Fn() -> Result<Tier, Error>` is a provider too. Provided
implementations: `StaticProvider(tier)`, `DisabledProvider` (always Anonymous),
`EnvConsentProvider` (Anonymous in CI, an error otherwise), `FileConsentProvider`.

### Composing providers

```rust
let provider = argvio::chain_providers(vec![
    Box::new(argvio::EnvConsentProvider),                 // CI caps at Anonymous
    Box::new(argvio::FileConsentProvider::new("mycli")),  // the user's stored choice
    Box::new(argvio::StaticProvider(argvio::Tier::Anonymous)),
]);
```

`chain_providers` returns the first success; a provider that panics is skipped;
if all fail it errors, which the client treats as the default tier.

### The reference file-based provider

`FileConsentProvider` reads `{"tier":"basic"}` from `<config dir>/<cli name>/argvio-consent.json`
(`$XDG_CONFIG_HOME` or `~/.config` on Linux, `~/Library/Application Support` on
macOS, `%AppData%` on Windows), the same location and format the Go and Node SDKs
use. `store(tier)` writes it (creating the directory, mode 0700, file 0600) for a
first-run consent prompt. A missing, unreadable or malformed file is an error,
never a panic.

### `DO_NOT_TRACK` and CI

`DO_NOT_TRACK` is a standing, cross-tool opt-out a user sets deliberately, so it
means "no telemetry" (a full disable), not "least telemetry". CI is different: CI
runs are unattended, share no human's stored consent and can run at high volume,
but anonymous aggregate counts have real product value and carry no identifying
fields by construction, so `EnvConsentProvider` caps CI at `Anonymous` rather
than disabling. Vendors who want CI fully silent can call `is_ci()` and use
`ClientBuilder::disabled()`.

### Writing your own `ConsentProvider`

Implement `resolve` against wherever your CLI already keeps the user's choice
(your own config file, a keychain, an enterprise policy). Keep it fast and don't
block: the client gives it 2 seconds and then ignores it. Return an error, not a
guess, when you can't tell: that fails closed.
