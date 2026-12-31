//! The taxonomy: the fixed set of attribute, event, span and metric names this
//! SDK emits, and the validation shared by everything vendor-chosen.
//!
//! Every name here is taken from the ingest server's allowlist
//! (`schema/allowlist/v1.yaml` in `getargvio/argvio`), which rejects anything
//! else. Change them only together with a server-side schema version.

/// Attribute: the dotted command name, `deploy.push`.
pub const ATTR_COMMAND_NAME: &str = "cli.command.name";
/// Attribute (Basic+): a known command name the user may have meant.
pub const ATTR_SUGGESTION: &str = "cli.command.suggestion";
/// Attribute: the command's exit code.
pub const ATTR_EXIT_CODE: &str = "cli.command.exit_code";
/// Attribute: whether the command did its job, only when the CLI declares it;
/// see [`CommandOutcome`].
pub const ATTR_OUTCOME: &str = "cli.command.outcome";
/// Attribute: the command's duration in milliseconds.
pub const ATTR_DURATION_MS: &str = "cli.command.duration_ms";
/// Attribute (Basic+): the names, never values, of the flags the user set.
pub const ATTR_FLAG_NAMES: &str = "cli.flag.names";
/// Attribute (Basic+): the names, never values, of the flags left at their
/// default. On the command span.
pub const ATTR_FLAG_DEFAULTS: &str = "cli.flag.defaults";
/// Attribute (Basic+): the per-process session ID.
pub const ATTR_SESSION_ID: &str = "cli.session_id";
/// Attribute (Basic+): the per-install ID.
pub const ATTR_INSTALL_ID: &str = "cli.install_id";
/// Attribute: which help flag was used.
pub const ATTR_HELP_FLAG: &str = "cli.help.flag";
/// Attribute: how the CLI was installed.
pub const ATTR_INSTALL_METHOD: &str = "cli.install.method";
/// Attribute (Basic+): the feature a user activated.
pub const ATTR_FEATURE: &str = "cli.activation.feature";
/// Attribute (Basic+): the error category.
pub const ATTR_ERROR_TYPE: &str = "cli.error.type";
/// Attribute (Basic+): the vendor-assigned error reason.
pub const ATTR_ERROR_REASON: &str = "cli.error.reason";
/// Attribute (OptIn only): the raw error message.
pub const ATTR_ERROR_MESSAGE: &str = "cli.error.message";
/// Attribute (OptIn only): a raw stack trace.
pub const ATTR_ERROR_STACK: &str = "cli.error.stacktrace";

/// Attribute: the name of a vendor counter. Accepted at every tier.
pub const ATTR_COUNTER_NAME: &str = "cli.counter.name";
/// Attribute: the label of a vendor counter. Accepted at every tier.
pub const ATTR_COUNTER_LABEL: &str = "cli.counter.label";
/// Attribute: the name of a vendor duration. Accepted at every tier.
pub const ATTR_MEASURE_NAME: &str = "cli.measure.name";
/// Attribute: the label of a vendor duration. Accepted at every tier.
pub const ATTR_MEASURE_LABEL: &str = "cli.measure.label";
/// Attribute: the name of a vendor per-run value. Accepted at every tier.
pub const ATTR_VALUE_NAME: &str = "cli.value.name";
/// Attribute: the unit of a vendor per-run value.
pub const ATTR_VALUE_UNIT: &str = "cli.value.unit";
/// Prefix of the dimension attributes of a counter, duration or value data
/// point, one per declared key: `cli.dim.severity`.
pub const ATTR_DIM_PREFIX: &str = "cli.dim.";

/// Attribute (Basic+): peak resident memory of the process, in bytes.
pub const ATTR_PEAK_RSS_BYTES: &str = "cli.process.peak_rss_bytes";
/// Attribute (Basic+): CPU time of the process, user + system, in milliseconds.
pub const ATTR_CPU_TIME_MS: &str = "cli.process.cpu_time_ms";
/// Attribute (Basic+): size of the executable in bytes.
pub const ATTR_BINARY_SIZE_BYTES: &str = "cli.binary.size_bytes";
/// Attribute (Basic+): startup overhead in milliseconds.
pub const ATTR_STARTUP_MS: &str = "cli.startup.duration_ms";
/// Attribute (Basic+): the user's shell, from a fixed vocabulary.
pub const ATTR_SHELL: &str = "cli.shell";
/// Attribute (Basic+): the terminal emulator, from a fixed vocabulary.
pub const ATTR_TERMINAL: &str = "cli.terminal";
/// Attribute (Basic+): whether stdout is a terminal.
pub const ATTR_STDOUT_IS_TTY: &str = "cli.stdout.is_tty";
/// Attribute (Basic+): the language runtime, always `"rust"` here.
pub const ATTR_RUNTIME_NAME: &str = "cli.runtime.name";
/// Attribute (Basic+): the Rust toolchain release, such as `"1.88.0"`.
pub const ATTR_RUNTIME_VERSION: &str = "cli.runtime.version";
/// Attribute (Basic+): how many config keys differ from their defaults.
pub const ATTR_CONFIG_CUSTOMIZED_COUNT: &str = "cli.config.customized_count";
/// Attribute (Basic+): whether the user is signed in.
pub const ATTR_AUTH_STATE: &str = "cli.auth.state";

/// Log event: a session started.
pub const EVENT_SESSION_STARTED: &str = "cli.session.started";
/// Log event: a command began executing.
pub const EVENT_COMMAND_INVOKED: &str = "cli.command.invoked";
/// Log event: a command finished.
pub const EVENT_COMMAND_COMPLETED: &str = "cli.command.completed";
/// Log event: help output was requested.
pub const EVENT_HELP_VIEWED: &str = "cli.help.viewed";
/// Log event: an error was raised.
pub const EVENT_ERROR_RAISED: &str = "cli.error.raised";
/// Log event: a feature was activated.
pub const EVENT_FEATURE_ACTIVATED: &str = "cli.feature.activated";
/// Log event: an unknown command was attempted.
pub const EVENT_COMMAND_UNKNOWN: &str = "cli.command.unknown";

/// Prefix of the span emitted for each command: `cli.command.deploy.push`.
pub const SPAN_COMMAND_PREFIX: &str = "cli.command.";

/// Metric: completed command invocations.
pub const METRIC_COMMAND_INVOCATIONS: &str = "cli.command.invocations";
/// Metric: command duration, in milliseconds.
pub const METRIC_COMMAND_DURATION: &str = "cli.command.duration";
/// Metric: recorded errors.
pub const METRIC_ERRORS: &str = "cli.errors";
/// Metric: vendor counters.
pub const METRIC_COUNTER: &str = "cli.counter";
/// Metric: vendor durations, in milliseconds.
pub const METRIC_MEASURE: &str = "cli.measure";
/// Metric: vendor per-run values.
pub const METRIC_VALUE: &str = "cli.value";

/// Histogram bucket boundaries of [`METRIC_MEASURE`], in milliseconds.
pub const MEASURE_BUCKETS_MS: &[f64] =
    &[1.0, 5.0, 10.0, 50.0, 100.0, 500.0, 1000.0, 5000.0, 10_000.0, 60_000.0, 300_000.0];

/// Histogram bucket boundaries of [`METRIC_VALUE`].
pub const VALUE_BUCKETS: &[f64] =
    &[0.0, 1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 5000.0, 10_000.0, 100_000.0];

/// The server's `max_length` for `cli.command.name`.
pub(crate) const MAX_COMMAND_NAME_LENGTH: usize = 128;
/// The server's `max_items` for `cli.flag.defaults`.
pub(crate) const MAX_DEFAULT_FLAG_NAMES: usize = 256;
/// The server's `max_length` for `cli.activation.feature`.
pub(crate) const MAX_FEATURE_LENGTH: usize = 64;
/// The server's `max_length` for `cli.error.reason`, counter, measure and
/// value names, labels and dimension keys and values.
pub(crate) const MAX_IDENTIFIER_LENGTH: usize = 64;
/// The server's `max_length` for `cli.install.method`.
pub(crate) const MAX_INSTALL_METHOD_LENGTH: usize = 32;

/// How many dimensions a counter, duration or value handle may declare. The
/// server rejects data points with more than its `public.max_metric_dims`
/// (3 by default).
pub const MAX_DIMS: usize = 3;

/// Reports whether `s` matches the server's pattern for vendor-chosen
/// identifiers, `^[a-z0-9][a-z0-9._-]*$`, and is at most 64 bytes. Values that
/// don't are dropped rather than scrubbed, so free text never reaches the
/// wire.
pub(crate) fn valid_identifier(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_IDENTIFIER_LENGTH {
        return false;
    }
    s.bytes().enumerate().all(|(i, ch)| match ch {
        b'a'..=b'z' | b'0'..=b'9' => true,
        b'.' | b'_' | b'-' => i > 0,
        _ => false,
    })
}

/// Cuts `s` to at most `max` bytes without splitting a multi-byte character,
/// which the server could reject as invalid UTF-8.
pub(crate) fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// A coarse, vendor-assigned classification of an error: deliberately not the
/// error's message or type name, both of which can carry arbitrary (and
/// potentially sensitive) text. This SDK never infers a category from an
/// error value; the vendor's own error handling already knows which applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ErrorCategory {
    /// Not classified.
    #[default]
    Unknown,
    /// Bad input, invalid flags or arguments.
    User,
    /// Input that failed validation.
    Validation,
    /// A network failure.
    Network,
    /// An authentication or authorization failure.
    Auth,
    /// A bug or unexpected internal failure.
    Internal,
    /// A timeout.
    Timeout,
    /// The user cancelled.
    Canceled,
}

impl ErrorCategory {
    /// The wire value sent as `cli.error.type`.
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCategory::Unknown => "unknown",
            ErrorCategory::User => "user",
            ErrorCategory::Validation => "validation",
            ErrorCategory::Network => "network",
            ErrorCategory::Auth => "auth",
            ErrorCategory::Internal => "internal",
            ErrorCategory::Timeout => "timeout",
            ErrorCategory::Canceled => "canceled",
        }
    }
}

/// Whether a command did its job, for a CLI whose exit code doesn't say it: a
/// scanner or a linter that exits 1 because it found something succeeded,
/// while the same code after a network error is a failure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CommandOutcome {
    /// Left to the exit code: any non-zero one is a failure.
    #[default]
    ByExitCode,
    /// It did its job, whatever its exit code.
    Success,
    /// It did not, whatever its exit code.
    Failure,
}

impl CommandOutcome {
    /// Reports whether a command that ended with this outcome and `exit_code`
    /// failed.
    pub const fn failed(self, exit_code: i32) -> bool {
        match self {
            CommandOutcome::ByExitCode => exit_code != 0,
            CommandOutcome::Success => false,
            CommandOutcome::Failure => true,
        }
    }

    /// The wire value sent as `cli.command.outcome`, `None` when the exit code
    /// decides.
    pub const fn as_str(self) -> Option<&'static str> {
        match self {
            CommandOutcome::ByExitCode => None,
            CommandOutcome::Success => Some("success"),
            CommandOutcome::Failure => Some("failure"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers() {
        for ok in ["a", "openapi.scheme", "bearer", "a-b_c.d", "0abc", &"a".repeat(64)] {
            assert!(valid_identifier(ok), "{ok}");
        }
        for bad in ["", ".a", "-a", "_a", "A", "a b", "a/b", "é", "a:b", &"a".repeat(65), "a\n"] {
            assert!(!valid_identifier(bad), "{bad:?}");
        }
    }

    #[test]
    fn truncation_keeps_utf8_valid() {
        assert_eq!(truncate_utf8("hello", 10), "hello");
        assert_eq!(truncate_utf8("hello", 3), "hel");
        // "é" is two bytes: cutting between them must back off.
        assert_eq!(truncate_utf8("aé", 2), "a");
        assert_eq!(truncate_utf8("éé", 3), "é");
        assert_eq!(truncate_utf8("é", 0), "");
    }

    #[test]
    fn error_category_wire_values() {
        assert_eq!(ErrorCategory::default().as_str(), "unknown");
        assert_eq!(ErrorCategory::Canceled.as_str(), "canceled");
    }
}
