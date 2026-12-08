//! Operations a long-running process handles: HTTP routes, RPC methods, jobs.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use opentelemetry::KeyValue;

use crate::client::Client;
use crate::taxonomy::ATTR_COMMAND_NAME;
use crate::tier::Tier;

/// The operation histogram, in milliseconds.
pub const METRIC_OPERATION_DURATION: &str = "cli.operation.duration";
/// The operation's name: a template, never a concrete value.
pub const ATTR_OPERATION_NAME: &str = "cli.operation.name";
/// The operation's kind; see [`OperationKind`].
pub const ATTR_OPERATION_KIND: &str = "cli.operation.kind";
/// How the operation ended; see [`Outcome`].
pub const ATTR_OPERATION_OUTCOME: &str = "cli.operation.outcome";

/// The name of requests that matched no route.
pub const OPERATION_UNMATCHED: &str = "unmatched";
/// What new names are recorded as once a client has used
/// [`MAX_OPERATION_NAMES`] distinct ones.
pub const OPERATION_OTHER: &str = "other";
/// Distinct operation names one client records before folding new ones.
pub const MAX_OPERATION_NAMES: usize = 200;
/// The server's maximum length for [`ATTR_OPERATION_NAME`].
pub const MAX_OPERATION_NAME_LENGTH: usize = 128;

/// What kind of operation a name refers to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationKind {
    /// An HTTP route.
    Http,
    /// A gRPC method.
    Grpc,
    /// Another RPC method (JSON-RPC, a language server request).
    Rpc,
    /// A job or task.
    Job,
    /// An event handled.
    Event,
    /// Anything else.
    Other,
}

impl OperationKind {
    /// The wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            OperationKind::Http => "http",
            OperationKind::Grpc => "grpc",
            OperationKind::Rpc => "rpc",
            OperationKind::Job => "job",
            OperationKind::Event => "event",
            OperationKind::Other => "other",
        }
    }
}

/// How an operation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A success.
    Ok,
    /// A failure the caller caused (an HTTP 4xx, a bad gRPC request).
    ClientError,
    /// A failure on the process's side (an HTTP 5xx, a gRPC Internal).
    ServerError,
    /// A caller that gave up first.
    Canceled,
}

impl Outcome {
    /// The wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::ClientError => "client_error",
            Outcome::ServerError => "server_error",
            Outcome::Canceled => "canceled",
        }
    }

    /// 5xx is a server error, 4xx a client error, anything else a success.
    pub fn for_http_status(status: u16) -> Outcome {
        match status {
            500.. => Outcome::ServerError,
            400..=499 => Outcome::ClientError,
            _ => Outcome::Ok,
        }
    }

    /// Maps a gRPC status code (the `grpc-status` value): 0 OK is a success,
    /// 1 Cancelled a canceled call, the codes that describe a bad request
    /// (InvalidArgument, NotFound, AlreadyExists, PermissionDenied,
    /// FailedPrecondition, OutOfRange, Unauthenticated) a client error, and
    /// every other code a server error.
    pub fn for_grpc_status(code: i32) -> Outcome {
        match code {
            0 => Outcome::Ok,
            1 => Outcome::Canceled,
            3 | 5 | 6 | 7 | 9 | 11 | 16 => Outcome::ClientError,
            _ => Outcome::ServerError,
        }
    }
}

/// Whether `name` matches the server's pattern for `cli.operation.name`:
/// `^[A-Za-z0-9/][A-Za-z0-9 ._/{}:*-]*$`, 128 bytes at most.
pub fn is_valid_operation_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else { return false };
    name.len() <= MAX_OPERATION_NAME_LENGTH
        && (first.is_ascii_alphanumeric() || first == '/')
        && chars.all(|c| c.is_ascii_alphanumeric() || " ._/{}:*-".contains(c))
}

/// The distinct names a client has recorded, capped at [`MAX_OPERATION_NAMES`].
#[derive(Default)]
pub(crate) struct OperationNames(Mutex<HashSet<String>>);

impl OperationNames {
    fn admit(&self, name: &str) -> String {
        let Ok(mut seen) = self.0.lock() else { return OPERATION_OTHER.to_string() };
        if seen.contains(name) {
            return name.to_string();
        }
        if seen.len() >= MAX_OPERATION_NAMES {
            return OPERATION_OTHER.to_string();
        }
        seen.insert(name.to_string());
        name.to_string()
    }
}

impl Client {
    /// Records one operation a long-running process handled: an HTTP route,
    /// an RPC method, a job. Calls are aggregated per name, kind, outcome and
    /// command into a histogram of their durations (the `cli.measure` bucket
    /// bounds, in milliseconds), exported periodically, so a call per
    /// request is cheap and never produces one record per request. The
    /// `argvio-tower` layer calls it for you.
    ///
    /// # Names are templates
    ///
    /// `name` must be a template from the product's code or router
    /// (`"GET /users/{id}"`, `"/pkg.Service/Method"`, `"job.reindex"`), never
    /// a concrete path or query string: operations are accepted at the
    /// anonymous tier. The SDK does not scrub names: it drops a call whose
    /// name fails [`is_valid_operation_name`], and once the client has
    /// recorded [`MAX_OPERATION_NAMES`] distinct names it records new ones as
    /// `other`. At `Basic`+ the data point carries the install ID, so the
    /// server can count the installs using each operation.
    pub fn record_operation(&self, name: &str, kind: OperationKind, outcome: Outcome, duration: Duration) {
        let core = &self.core;
        if !core.gate(Tier::Anonymous) || !is_valid_operation_name(name) {
            return;
        }
        let Some(instruments) = &core.instruments else { return };
        let mut attrs = vec![
            core.tier_attr(),
            KeyValue::new(ATTR_OPERATION_NAME, core.operation_names.admit(name)),
            KeyValue::new(ATTR_OPERATION_KIND, kind.as_str()),
            KeyValue::new(ATTR_OPERATION_OUTCOME, outcome.as_str()),
        ];
        if let Some(cmd) = core.current_command() {
            attrs.push(KeyValue::new(ATTR_COMMAND_NAME, cmd.to_string()));
        }
        attrs.extend(core.metric_install_attrs());
        instruments.operation.record(duration.as_secs_f64() * 1000.0, &attrs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_names() {
        for ok in ["GET /users/{id}", "/pkg.Svc/Get", "textDocument/hover", "job.reindex", "GET /files/*"] {
            assert!(is_valid_operation_name(ok), "{ok}");
        }
        for bad in ["", "/users?id=1", " leading", "naïve", &"a".repeat(129)] {
            assert!(!is_valid_operation_name(bad), "{bad}");
        }
    }

    #[test]
    fn caps_names() {
        let names = OperationNames::default();
        for i in 0..MAX_OPERATION_NAMES {
            assert_eq!(names.admit(&format!("n{i}")), format!("n{i}"));
        }
        assert_eq!(names.admit("one-more"), OPERATION_OTHER);
        assert_eq!(names.admit("n0"), "n0");
    }

    #[test]
    fn maps_statuses() {
        assert_eq!(Outcome::for_http_status(204), Outcome::Ok);
        assert_eq!(Outcome::for_http_status(404), Outcome::ClientError);
        assert_eq!(Outcome::for_http_status(503), Outcome::ServerError);
        assert_eq!(Outcome::for_grpc_status(0), Outcome::Ok);
        assert_eq!(Outcome::for_grpc_status(1), Outcome::Canceled);
        assert_eq!(Outcome::for_grpc_status(5), Outcome::ClientError);
        assert_eq!(Outcome::for_grpc_status(14), Outcome::ServerError);
    }
}
