//! Configuration of a [`Client`].

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use crate::client::{build_client, Client};
use crate::consent::ConsentProvider;
use crate::error::Error;
use crate::install::InstallIdPath;
use crate::resource::{RESOURCE_ATTR_BUILD_DATE, RESOURCE_ATTR_VCS_REVISION};
use crate::session_state::{AuthFn, AuthState, CountFn};
use crate::startup::mark_process_start;
use crate::taxonomy::MAX_INSTALL_METHOD_LENGTH;
use crate::tier::Tier;

/// The header (gRPC metadata) key the API key is sent under.
///
/// TODO(schema): confirm against the ingest server's auth contract, as in the
/// Go and Node SDKs.
pub const DEFAULT_AUTH_HEADER: &str = "x-argvio-api-key";
/// The default bound on a single export attempt.
pub const DEFAULT_EXPORT_TIMEOUT: Duration = Duration::from_secs(10);
/// The default bound on how long `flush` and `shutdown` may block.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
/// The default size of the queues buffering records before new ones are
/// dropped.
pub const DEFAULT_QUEUE_SIZE: usize = 2048;

/// The standard OpenTelemetry environment variable consulted as a fallback
/// when no endpoint is configured. It is the only `OTEL_*` variable argvio
/// itself reads, since a CLI's environment may carry an OTel setup for its
/// own, unrelated instrumentation. The underlying OTel exporters still honour
/// their standard variables (such as `OTEL_EXPORTER_OTLP_CERTIFICATE`) for
/// settings argvio doesn't pass explicitly; the endpoint, headers and timeout
/// are always set explicitly and never taken from them.
pub(crate) const OTEL_ENDPOINT_ENV_VAR: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// Builds a [`Client`].
///
/// ```no_run
/// use argvio::ClientBuilder;
///
/// let client = ClientBuilder::new("api-key", "mycli", "1.4.0")
///     .endpoint("otel-collector.internal.example.com:4317")
///     .build();
/// // `build` never fails: on a problem the client is already a safe no-op.
/// # drop(client);
/// ```
pub struct ClientBuilder {
    pub(crate) api_key: String,
    pub(crate) cli_name: String,
    pub(crate) cli_version: String,
    pub(crate) endpoint: Option<String>,
    pub(crate) auth_header: String,
    pub(crate) use_http: bool,
    pub(crate) insecure: bool,
    pub(crate) disabled: bool,
    pub(crate) default_tier: Tier,
    pub(crate) consent: Option<Arc<dyn ConsentProvider>>,
    pub(crate) disable_otel_env_fallback: bool,
    pub(crate) export_timeout: Duration,
    pub(crate) shutdown_timeout: Duration,
    pub(crate) queue_size: usize,
    pub(crate) extra_resource_attrs: Vec<(String, String)>,
    pub(crate) install_id_path: InstallIdPath,
    pub(crate) install_method: String,
    pub(crate) config_count: Option<CountFn>,
    pub(crate) auth_state: Option<AuthFn>,
}

impl ClientBuilder {
    /// Starts a builder. `api_key`, `cli_name` and `cli_version` are always
    /// required, as is a collector endpoint, via [`endpoint`](Self::endpoint)
    /// or the `OTEL_EXPORTER_OTLP_ENDPOINT` fallback. Everything else has a
    /// sane default.
    pub fn new(api_key: impl Into<String>, cli_name: impl Into<String>, cli_version: impl Into<String>) -> Self {
        mark_process_start();
        ClientBuilder {
            api_key: api_key.into(),
            cli_name: cli_name.into(),
            cli_version: cli_version.into(),
            endpoint: None,
            auth_header: DEFAULT_AUTH_HEADER.to_string(),
            use_http: false,
            insecure: false,
            disabled: false,
            default_tier: Tier::Anonymous,
            consent: None,
            disable_otel_env_fallback: false,
            export_timeout: DEFAULT_EXPORT_TIMEOUT,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
            queue_size: DEFAULT_QUEUE_SIZE,
            extra_resource_attrs: Vec::new(),
            install_id_path: InstallIdPath::Default,
            install_method: String::new(),
            config_count: None,
            auth_state: None,
        }
    }

    /// Sets the OTLP collector endpoint: a bare `host:port`, or a URL such as
    /// `https://collector.example.com:4317` whose scheme selects TLS (`http`
    /// implies [`insecure`](Self::insecure)). With
    /// [`http_transport`](Self::http_transport) a URL is a base URL and the
    /// per-signal path (`/v1/traces` and so on) is appended. If omitted, the
    /// builder falls back to `OTEL_EXPORTER_OTLP_ENDPOINT` (see
    /// [`disable_otel_env_fallback`](Self::disable_otel_env_fallback)); with
    /// neither, the client is a disabled no-op and carries an error.
    pub fn endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    /// Turns off the `OTEL_EXPORTER_OTLP_ENDPOINT` fallback, for a host CLI
    /// whose environment may define it for its own unrelated OTel setup.
    pub fn disable_otel_env_fallback(mut self) -> Self {
        self.disable_otel_env_fallback = true;
        self
    }

    /// Disables transport security for a bare `host:port` endpoint. Only for
    /// local development against a collector without TLS.
    pub fn insecure(mut self) -> Self {
        self.insecure = true;
        self
    }

    /// Switches the exporters from gRPC (the default) to OTLP/HTTP, for
    /// environments that block outbound gRPC but allow HTTPS.
    pub fn http_transport(mut self) -> Self {
        self.use_http = true;
        self
    }

    /// Overrides the header (gRPC metadata) key the API key is sent under.
    /// Rarely needed. An empty header is ignored.
    pub fn auth_header(mut self, header: impl Into<String>) -> Self {
        let header = header.into();
        if !header.is_empty() {
            self.auth_header = header;
        }
        self
    }

    /// Sets the tier used when no [`ConsentProvider`] is supplied, and the
    /// fallback when one errors.
    pub fn default_tier(mut self, tier: Tier) -> Self {
        self.default_tier = tier;
        self
    }

    /// Sets the [`ConsentProvider`] that resolves the session's tier at
    /// construction time. If unset, the [`default_tier`](Self::default_tier)
    /// (anonymous unless changed) is used directly.
    pub fn consent_provider(mut self, provider: impl ConsentProvider + 'static) -> Self {
        self.consent = Some(Arc::new(provider));
        self
    }

    /// Fully disables the client: it performs zero network calls and every
    /// `record_*` method is a no-op with negligible overhead. Equivalent to
    /// `ARGVIO_DISABLED=1`; `DO_NOT_TRACK` does the same automatically.
    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }

    /// Bounds how long a single export attempt may take. Zero is ignored.
    pub fn export_timeout(mut self, d: Duration) -> Self {
        if !d.is_zero() {
            self.export_timeout = d;
        }
        self
    }

    /// Bounds how long `flush` and `shutdown` block waiting for in-flight
    /// data. Zero is ignored.
    pub fn shutdown_timeout(mut self, d: Duration) -> Self {
        if !d.is_zero() {
            self.shutdown_timeout = d;
        }
        self
    }

    /// Bounds the number of pending records buffered before new ones are
    /// dropped (and counted in [`Client::stats`], never blocking). Applies to
    /// the job queue and to the trace and log batch processors. Zero is
    /// ignored.
    pub fn queue_size(mut self, n: usize) -> Self {
        if n > 0 {
            self.queue_size = n;
        }
        self
    }

    /// Attaches a static resource attribute (a build channel or distribution
    /// identifier, say). Not tier-gated and not part of the taxonomy: use it
    /// sparingly, for attributes describing the CLI build itself rather than
    /// any individual invocation. An empty key is ignored.
    pub fn resource_attribute(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        if !key.is_empty() {
            self.extra_resource_attrs.push((key, value.into()));
        }
        self
    }

    /// Attaches the VCS revision (a git commit SHA) the CLI was built from. A
    /// blank commit is ignored.
    pub fn commit(self, commit: impl Into<String>) -> Self {
        let commit = commit.into();
        if commit.is_empty() {
            return self;
        }
        self.resource_attribute(RESOURCE_ATTR_VCS_REVISION, commit)
    }

    /// Attaches the CLI's build date. A blank date is ignored.
    pub fn build_date(self, date: impl Into<String>) -> Self {
        let date = date.into();
        if date.is_empty() {
            return self;
        }
        self.resource_attribute(RESOURCE_ATTR_BUILD_DATE, date)
    }

    /// Stores the install ID at `path` instead of next to the consent file.
    pub fn install_id_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.install_id_path = InstallIdPath::Path(path.into());
        self
    }

    /// Never reads or writes an install ID: none is sent.
    pub fn without_install_id(mut self) -> Self {
        self.install_id_path = InstallIdPath::None;
        self
    }

    /// Records how the CLI was installed (`"homebrew"`, `"cargo"`, `"script"`)
    /// on the session start event. Cut to 32 bytes.
    pub fn install_method(mut self, method: impl Into<String>) -> Self {
        let method = method.into();
        self.install_method = crate::taxonomy::truncate_utf8(&method, MAX_INSTALL_METHOD_LENGTH).to_string();
        self
    }

    /// Reports how many of the CLI's configuration keys differ from their
    /// defaults, as `cli.config.customized_count` on the session start event
    /// at `Basic` and above. Only the count is ever sent, never key names or
    /// values; it is clamped to 0-1000.
    pub fn config_customized_count(mut self, n: i64) -> Self {
        self.config_count = Some(Box::new(move || n));
        self
    }

    /// [`config_customized_count`](Self::config_customized_count) computed
    /// lazily: `f` runs once, when `record_session_start` is called, and only
    /// at `Basic` and above, so it never runs for a user who hasn't
    /// consented. It runs on the caller's thread: keep it fast. If it panics,
    /// no count is sent. The last of the two forms set wins.
    pub fn config_customized_count_fn(mut self, f: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.config_count = Some(Box::new(f));
        self
    }

    /// Reports whether the user is signed in to the vendor's service, as
    /// `cli.auth.state` on the session start event at `Basic` and above.
    /// Nothing about the account (name, ID, token) is accepted.
    pub fn auth_state(mut self, state: AuthState) -> Self {
        self.auth_state = Some(Box::new(move || state));
        self
    }

    /// [`auth_state`](Self::auth_state) resolved lazily, once, at
    /// `record_session_start` and only at `Basic` and above. It runs on the
    /// caller's thread: keep it fast. If it panics, nothing is sent. The last
    /// of the two forms set wins.
    pub fn auth_state_fn(mut self, f: impl Fn() -> AuthState + Send + Sync + 'static) -> Self {
        self.auth_state = Some(Box::new(f));
        self
    }

    /// Builds the client. Never panics and always returns a usable client:
    /// if construction hits a problem (no endpoint, an exporter that can't be
    /// built) the client is already degraded to a disabled no-op, and
    /// [`Client::init_error`] says why. Use [`try_build`](Self::try_build) to
    /// get that error directly.
    pub fn build(self) -> Client {
        build_client(self)
    }

    /// Like [`build`](Self::build), but returns the construction error
    /// instead of a degraded client.
    pub fn try_build(self) -> Result<Client, Error> {
        let client = build_client(self);
        match client.init_error() {
            Some(e) => Err(e.clone()),
            None => Ok(client),
        }
    }
}

impl std::fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The API key is deliberately not printed.
        f.debug_struct("ClientBuilder")
            .field("cli_name", &self.cli_name)
            .field("cli_version", &self.cli_version)
            .field("endpoint", &self.endpoint)
            .field("http_transport", &self.use_http)
            .finish_non_exhaustive()
    }
}
