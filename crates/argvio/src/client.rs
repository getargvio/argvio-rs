//! The [`Client`]: construction, the background worker, flush and shutdown,
//! and every `record_*` method.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use opentelemetry::logs::{AnyValue, LogRecord, Logger, LoggerProvider, Severity};
use opentelemetry::metrics::{Counter, Histogram, MeterProvider};
use opentelemetry::trace::{Span, SpanBuilder, SpanContext, Status, Tracer, TracerProvider};
use opentelemetry::{Array, Context, KeyValue, StringValue, Value};
use opentelemetry_sdk::logs::{
    BatchConfigBuilder as LogBatchConfigBuilder, BatchLogProcessor, SdkLogger, SdkLoggerProvider,
};
use opentelemetry_sdk::metrics::{PeriodicReader, SdkMeterProvider};
use opentelemetry_sdk::trace::{
    BatchConfigBuilder as TraceBatchConfigBuilder, BatchSpanProcessor, SdkTracer, SdkTracerProvider,
};

use crate::ci::detect_ci;
use crate::consent::ConsentProvider;
use crate::consent_env::is_do_not_track_requested;
use crate::environment::read_session_environment;
use crate::error::Error;
use crate::install::{load_or_create_install_id, new_session_id, resolve_install_id_path, InstallIdPath};
use crate::operation::{OperationNames, METRIC_OPERATION_DURATION};
use crate::options::{ClientBuilder, OTEL_ENDPOINT_ENV_VAR};
use crate::otlp::{build_exporters, ExporterConfig};
use crate::resource::build_resource;
use crate::run::{start_as, CommandRun, RunIdGenerator};
use crate::safety::{guard, DroppedCounters, OnceFlag, Stats};
use crate::session_state::{AuthFn, CountFn};
use crate::startup::{binary_size, startup_ms};
use crate::taxonomy::*;
use crate::tier::{Tier, RESOURCE_ATTR_TIER};
use crate::usage::process_usage;

const INSTRUMENTATION_NAME: &str = "argvio-rs";

/// The consent provider is given this long to resolve.
const CONSENT_TIMEOUT: Duration = Duration::from_secs(2);

/// A unit of work for the background worker.
pub(crate) type Job = Box<dyn FnOnce(&Core) + Send + 'static>;

pub(crate) struct Providers {
    tracer: SdkTracerProvider,
    meter: SdkMeterProvider,
    logger: SdkLoggerProvider,
}

pub(crate) struct Instruments {
    invocations: Counter<u64>,
    errors: Counter<u64>,
    latency: Histogram<f64>,
    pub(crate) counter: Counter<u64>,
    pub(crate) measure: Histogram<f64>,
    pub(crate) value: Histogram<f64>,
    pub(crate) operation: Histogram<f64>,
}

/// Everything a record needs. Shared by the [`Client`] handles and, weakly, by
/// the worker thread, so that dropping the last `Client` ends the worker.
pub(crate) struct Core {
    disabled: bool,
    /// The tier in force, a [`Tier`] as `u8`. It only ever moves down, when a
    /// long-running process re-reads consent (see [`Client::start_service`]).
    tier: AtomicU8,
    pub(crate) consent: Option<Arc<dyn ConsentProvider>>,
    pub(crate) default_tier: Tier,
    pub(crate) export_timeout: Duration,
    pub(crate) cli_name: String,
    install_id_path: Option<std::path::PathBuf>,
    install_method: String,
    pub(crate) config_count: Option<CountFn>,
    pub(crate) auth_state: Option<AuthFn>,
    shutdown_timeout: Duration,

    providers: Option<Providers>,
    pub(crate) tracer: Option<SdkTracer>,
    logger: Option<SdkLogger>,
    pub(crate) instruments: Option<Instruments>,
    /// Kept alive for as long as the gRPC exporters need it.
    runtime: Mutex<Option<tokio::runtime::Runtime>>,

    pub(crate) counters: DroppedCounters,

    tx: Mutex<Option<SyncSender<Job>>>,
    worker: Mutex<Option<JoinHandle<()>>>,

    install_id: OnceLock<String>,
    install_loading: AtomicBool,
    session_id: OnceLock<String>,
    session_started: OnceFlag,
    pub(crate) current_command: RwLock<Option<Arc<str>>>,
    /// The last command started, `None` before the first.
    command_run: Mutex<Option<Arc<CommandRun>>>,
    activated: Mutex<HashSet<String>>,
    known_commands: RwLock<Option<HashSet<String>>>,
    pub(crate) operation_names: OperationNames,
    shut_down: AtomicBool,

    init_error: Option<Error>,
}

impl Drop for Core {
    fn drop(&mut self) {
        // Dropping a Tokio runtime from async code panics; shutting it down in
        // the background never does.
        if let Ok(mut rt) = self.runtime.lock() {
            if let Some(rt) = rt.take() {
                rt.shutdown_background();
            }
        }
    }
}

/// The entry point for emitting telemetry: cheap to clone and safe to share
/// between threads. Every method is safe to call on a disabled client (one
/// built with [`ClientBuilder::disabled`], or degraded because construction
/// failed), so a vendor never needs to check before using it. No method
/// panics into the host CLI and none blocks on the network except
/// [`flush`](Self::flush) and [`shutdown`](Self::shutdown).
///
/// Telemetry is queued to a bounded background worker; on overflow records
/// are dropped and counted in [`stats`](Self::stats). Call
/// [`shutdown`](Self::shutdown) before the process exits, or whatever is still
/// buffered is lost.
#[derive(Clone)]
pub struct Client {
    pub(crate) core: Arc<Core>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client")
            .field("disabled", &self.core.disabled)
            .field("tier", &self.core.tier())
            .finish_non_exhaustive()
    }
}

impl Core {
    fn disabled(init_error: Option<Error>) -> Core {
        Core {
            disabled: true,
            tier: AtomicU8::new(Tier::Anonymous as u8),
            consent: None,
            default_tier: Tier::Anonymous,
            export_timeout: crate::options::DEFAULT_EXPORT_TIMEOUT,
            cli_name: String::new(),
            install_id_path: None,
            install_method: String::new(),
            config_count: None,
            auth_state: None,
            shutdown_timeout: crate::options::DEFAULT_SHUTDOWN_TIMEOUT,
            providers: None,
            tracer: None,
            logger: None,
            instruments: None,
            runtime: Mutex::new(None),
            counters: DroppedCounters::default(),
            tx: Mutex::new(None),
            worker: Mutex::new(None),
            install_id: OnceLock::new(),
            install_loading: AtomicBool::new(false),
            session_id: OnceLock::new(),
            session_started: OnceFlag::default(),
            current_command: RwLock::new(None),
            command_run: Mutex::new(None),
            activated: Mutex::new(HashSet::new()),
            known_commands: RwLock::new(None),
            operation_names: OperationNames::default(),
            shut_down: AtomicBool::new(false),
            init_error,
        }
    }

    /// The tier in force.
    pub(crate) fn tier(&self) -> Tier {
        Tier::from_u8(self.tier.load(Ordering::Acquire))
    }

    /// Moves the tier in force down to `t`, never up: a consent change while
    /// the process runs may withdraw permission, but granting more takes a
    /// restart, so one process never sends more than it started with.
    pub(crate) fn lower_tier(&self, t: Tier) {
        self.tier.fetch_min(t as u8, Ordering::AcqRel);
    }

    /// Re-reads the consent provider, if there is one, and lowers the tier in
    /// force when the user lowered theirs.
    pub(crate) fn recheck_consent(&self) {
        if let Some(provider) = &self.consent {
            self.lower_tier(resolve_with(provider.clone(), self.default_tier));
        }
    }

    /// Reports whether this is a live, non-disabled, not-yet-shut-down client.
    pub(crate) fn enabled(&self) -> bool {
        !self.disabled && !self.shut_down.load(Ordering::Acquire)
    }

    /// Reports whether `required` is satisfied by the resolved tier. When it
    /// isn't, counts the drop and returns false: callers return immediately.
    pub(crate) fn gate(&self, required: Tier) -> bool {
        if !self.enabled() {
            return false;
        }
        if !self.tier().allows(required) {
            self.counters.below_tier.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        true
    }

    pub(crate) fn tier_attr(&self) -> KeyValue {
        KeyValue::new(RESOURCE_ATTR_TIER, self.tier().as_str())
    }

    /// Queues `job` for the background worker. Never blocks: if the queue is
    /// full the job is dropped and counted rather than applying backpressure.
    pub(crate) fn dispatch(&self, job: impl FnOnce(&Core) + Send + 'static) {
        if !self.enabled() {
            return;
        }
        let Ok(tx) = self.tx.lock() else { return };
        let Some(tx) = tx.as_ref() else { return };
        match tx.try_send(Box::new(job)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.counters.queue_overflow.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    pub(crate) fn current_command(&self) -> Option<Arc<str>> {
        self.current_command.read().ok().and_then(|c| c.clone())
    }

    /// Starts a new command, whose steps and events follow.
    fn begin_run(&self) -> Option<Arc<CommandRun>> {
        let run = Arc::new(CommandRun::new());
        *self.command_run.lock().ok()? = Some(run.clone());
        Some(run)
    }

    /// The command being run, started here if none is. `None` only if the
    /// lock is poisoned.
    pub(crate) fn active_run(&self) -> Option<Arc<CommandRun>> {
        let mut current = self.command_run.lock().ok()?;
        match current.as_ref() {
            Some(run) if !run.ended() => Some(run.clone()),
            _ => Some(current.insert(Arc::new(CommandRun::new())).clone()),
        }
    }

    /// The span of the last command started, for an event that belongs to it:
    /// also one recorded right after it ended, as its error is.
    fn run_span(&self) -> Option<SpanContext> {
        self.command_run.lock().ok()?.as_ref().map(|run| run.span.clone())
    }

    /// The command name for a command path as a CLI framework reports it
    /// (`"mycli deploy push"`), as the dotted `cli.command.name` the server
    /// expects (`"deploy.push"`). The CLI's own name is dropped, since every
    /// record already carries it as `service.name`, except for the root
    /// command itself, which keeps it so it still has a name.
    pub(crate) fn command_name(&self, command_path: &str) -> String {
        let mut parts: Vec<&str> = command_path.split_whitespace().collect();
        if parts.len() > 1 && parts[0] == self.cli_name {
            parts.remove(0);
        }
        let mut name = parts.join(".");
        if name.is_empty() {
            name = self.cli_name.clone();
        }
        if name.is_empty() {
            name = "root".to_string();
        }
        truncate_utf8(&name, MAX_COMMAND_NAME_LENGTH).to_string()
    }

    /// Lazily generates the session correlation ID at `Basic`+: a random,
    /// non-persistent identifier scoped to this process, not a user or device
    /// identifier. Empty below `Basic`.
    pub(crate) fn ensure_session_id(&self) -> String {
        if !self.tier().allows(Tier::Basic) {
            return String::new();
        }
        self.session_id.get_or_init(new_session_id).clone()
    }

    /// Reads or creates the install ID once. May touch the file system: call
    /// it from the worker, never from a record call.
    fn load_install_id(&self) -> &str {
        self.install_id.get_or_init(|| load_or_create_install_id(self.install_id_path.as_deref()))
    }

    /// The session and install ID attributes for a record, empty below
    /// `Basic`. May read or create the install ID file, so call it from the
    /// worker.
    pub(crate) fn identity_attrs(&self, session_id: &str) -> Vec<KeyValue> {
        let mut attrs = Vec::new();
        if !session_id.is_empty() {
            attrs.push(KeyValue::new(ATTR_SESSION_ID, session_id.to_string()));
        }
        if self.tier().allows(Tier::Basic) {
            let id = self.load_install_id();
            if !id.is_empty() {
                attrs.push(KeyValue::new(ATTR_INSTALL_ID, id.to_string()));
            }
        }
        attrs
    }

    /// The install ID attribute for a vendor metric data point, so the server
    /// can count the installs a metric reached: only at `Basic`+, and only
    /// once the ID is loaded. It is never loaded here, on the caller's
    /// thread: the first call asks the worker to, so data points recorded
    /// before that finishes go without it, which the server reports as lower
    /// coverage.
    pub(crate) fn metric_install_attrs(&self) -> Vec<KeyValue> {
        if !self.tier().allows(Tier::Basic) {
            return Vec::new();
        }
        if let Some(id) = self.install_id.get() {
            return if id.is_empty() { Vec::new() } else { vec![KeyValue::new(ATTR_INSTALL_ID, id.clone())] };
        }
        if !self.install_loading.swap(true, Ordering::AcqRel) {
            self.dispatch(|core| {
                core.load_install_id();
            });
        }
        Vec::new()
    }

    pub(crate) fn emit_event_now(&self, name: &'static str, severity: Severity, ts: SystemTime, attrs: Vec<KeyValue>) {
        self.emit_event_in(None, name, severity, ts, attrs);
    }

    /// [`emit_event_now`](Self::emit_event_now) for an event of the command
    /// whose span is `span`.
    fn emit_event_in(
        &self,
        span: Option<&SpanContext>,
        name: &'static str,
        severity: Severity,
        ts: SystemTime,
        attrs: Vec<KeyValue>,
    ) {
        let Some(logger) = &self.logger else { return };
        let mut rec = logger.create_log_record();
        rec.set_timestamp(ts);
        rec.set_observed_timestamp(ts);
        rec.set_event_name(name);
        rec.set_severity_number(severity);
        if let Some(span) = span {
            rec.set_trace_context(span.trace_id(), span.span_id(), Some(span.trace_flags()));
        }
        let tier = self.tier_attr();
        rec.add_attribute(tier.key, to_any_value(tier.value));
        for kv in attrs {
            rec.add_attribute(kv.key, to_any_value(kv.value));
        }
        logger.emit(rec);
    }

    fn emit_event(&self, name: &'static str, severity: Severity, attrs: Vec<KeyValue>) {
        let ts = SystemTime::now();
        self.dispatch(move |core| core.emit_event_now(name, severity, ts, attrs));
    }
}

/// Converts a trace/metric attribute value into a log attribute value.
fn to_any_value(v: Value) -> AnyValue {
    match v {
        Value::Bool(b) => AnyValue::Boolean(b),
        Value::I64(i) => AnyValue::Int(i),
        Value::F64(f) => AnyValue::Double(f),
        Value::String(s) => AnyValue::String(s),
        Value::Array(Array::Bool(a)) => a.into_iter().map(AnyValue::Boolean).collect(),
        Value::Array(Array::I64(a)) => a.into_iter().map(AnyValue::Int).collect(),
        Value::Array(Array::F64(a)) => a.into_iter().map(AnyValue::Double).collect(),
        Value::Array(Array::String(a)) => a.into_iter().map(AnyValue::String).collect(),
        // `Array` is non-exhaustive: an array type added later is dropped
        // rather than guessed at.
        _ => AnyValue::String(StringValue::from("")),
    }
}

fn string_array(values: &[String]) -> Value {
    Value::Array(Array::String(values.iter().cloned().map(StringValue::from).collect()))
}

fn disabled_client(err: Option<Error>) -> Client {
    Client { core: Arc::new(Core::disabled(err)) }
}

/// Resolves the consent tier, failing closed to `default` on an error, a
/// panic or a timeout.
fn resolve_consent_tier(builder: &ClientBuilder) -> Tier {
    let Some(provider) = builder.consent.clone() else { return builder.default_tier };
    resolve_with(provider, builder.default_tier)
}

/// Runs `provider` on its own thread, failing closed to `default` on an
/// error, a panic or a timeout.
fn resolve_with(provider: Arc<dyn ConsentProvider>, default: Tier) -> Tier {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("argvio-consent".into()).spawn(move || {
        let _ = tx.send(guard(None, || provider.resolve()));
    });
    if spawned.is_err() {
        return default;
    }
    match rx.recv_timeout(CONSENT_TIMEOUT) {
        Ok(Some(Ok(t))) => t,
        _ => default,
    }
}

/// Mirrors the Go SDK's `New`: never panics, never fails to return a client.
pub(crate) fn build_client(builder: ClientBuilder) -> Client {
    match guard(None, || build_checked(builder)) {
        Some(c) => c,
        None => disabled_client(Some(Error::RecoveredPanic)),
    }
}

fn build_checked(mut builder: ClientBuilder) -> Client {
    let env_disabled = std::env::var("ARGVIO_DISABLED").is_ok_and(|v| v == "1");
    if builder.disabled || env_disabled || is_do_not_track_requested() {
        return disabled_client(None);
    }

    let mut endpoint = builder.endpoint.clone().unwrap_or_default();
    if endpoint.is_empty() && !builder.disable_otel_env_fallback {
        endpoint = std::env::var(OTEL_ENDPOINT_ENV_VAR).unwrap_or_default();
    }
    if endpoint.is_empty() {
        return disabled_client(Some(Error::NoEndpoint));
    }

    let ci = detect_ci().unwrap_or_default();
    let tier = resolve_consent_tier(&builder);

    // gRPC needs a Tokio runtime to create and drive its channel; OTLP/HTTP
    // uses a blocking client and needs none. The runtime is private to the
    // client, so a host CLI's own runtime (or lack of one) is irrelevant.
    let runtime = if builder.use_http {
        None
    } else {
        match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("argvio-grpc")
            .enable_all()
            .build()
        {
            Ok(rt) => Some(rt),
            Err(e) => return disabled_client(Some(Error::Exporter(format!("runtime: {e}")))),
        }
    };
    let _entered = runtime.as_ref().map(|rt| rt.enter());

    let exporters = match build_exporters(&ExporterConfig {
        endpoint,
        auth_header: builder.auth_header.clone(),
        api_key: builder.api_key.clone(),
        use_http: builder.use_http,
        insecure: builder.insecure,
        timeout: builder.export_timeout,
    }) {
        Ok(e) => e,
        Err(e) => return disabled_client(Some(e)),
    };

    let resource = build_resource(&builder.cli_name, &builder.cli_version, &ci, &builder.extra_resource_attrs);

    let tracer_provider = SdkTracerProvider::builder()
        .with_resource(resource.clone())
        .with_id_generator(RunIdGenerator::default())
        .with_span_processor(
            BatchSpanProcessor::builder(exporters.trace)
                .with_batch_config(
                    TraceBatchConfigBuilder::default()
                        .with_max_queue_size(builder.queue_size)
                        .with_max_export_batch_size(builder.queue_size.min(512))
                        .build(),
                )
                .build(),
        )
        .build();
    let meter_provider = SdkMeterProvider::builder()
        .with_resource(resource.clone())
        .with_reader(PeriodicReader::builder(exporters.metric).build())
        .build();
    let logger_provider = SdkLoggerProvider::builder()
        .with_resource(resource)
        .with_log_processor(
            BatchLogProcessor::builder(exporters.log)
                .with_batch_config(
                    LogBatchConfigBuilder::default()
                        .with_max_queue_size(builder.queue_size)
                        .with_max_export_batch_size(builder.queue_size.min(512))
                        .build(),
                )
                .build(),
        )
        .build();

    let meter = meter_provider.meter(INSTRUMENTATION_NAME);
    let instruments = Instruments {
        invocations: meter
            .u64_counter(METRIC_COMMAND_INVOCATIONS)
            .with_unit("1")
            .with_description("Count of completed CLI command invocations.")
            .build(),
        errors: meter
            .u64_counter(METRIC_ERRORS)
            .with_unit("1")
            .with_description("Count of recorded CLI errors.")
            .build(),
        latency: meter
            .f64_histogram(METRIC_COMMAND_DURATION)
            .with_unit("ms")
            .with_description("Duration of a CLI command invocation.")
            .build(),
        counter: meter
            .u64_counter(METRIC_COUNTER)
            .with_unit("1")
            .with_description("Vendor-defined product counter.")
            .build(),
        measure: meter
            .f64_histogram(METRIC_MEASURE)
            .with_unit("ms")
            .with_description("Vendor-defined duration.")
            .with_boundaries(MEASURE_BUCKETS_MS.to_vec())
            .build(),
        operation: meter
            .f64_histogram(METRIC_OPERATION_DURATION)
            .with_unit("ms")
            .with_description("Operations a long-running process handled.")
            .with_boundaries(MEASURE_BUCKETS_MS.to_vec())
            .build(),
        value: meter
            .f64_histogram(METRIC_VALUE)
            .with_unit("1")
            .with_description("Vendor-defined per-run value.")
            .with_boundaries(VALUE_BUCKETS.to_vec())
            .build(),
    };

    let (tx, rx) = mpsc::sync_channel::<Job>(builder.queue_size);
    let install_id_path = resolve_install_id_path(
        &std::mem::replace(&mut builder.install_id_path, InstallIdPath::Default),
        &builder.cli_name,
    );

    let core = Arc::new(Core {
        disabled: false,
        tier: AtomicU8::new(tier as u8),
        consent: builder.consent.clone(),
        default_tier: builder.default_tier,
        export_timeout: builder.export_timeout,
        cli_name: builder.cli_name,
        install_id_path,
        install_method: builder.install_method,
        config_count: builder.config_count,
        auth_state: builder.auth_state,
        shutdown_timeout: builder.shutdown_timeout,
        tracer: Some(tracer_provider.tracer(INSTRUMENTATION_NAME)),
        logger: Some(logger_provider.logger(INSTRUMENTATION_NAME)),
        providers: Some(Providers { tracer: tracer_provider, meter: meter_provider, logger: logger_provider }),
        instruments: Some(instruments),
        runtime: Mutex::new(runtime),
        counters: DroppedCounters::default(),
        tx: Mutex::new(Some(tx)),
        worker: Mutex::new(None),
        install_id: OnceLock::new(),
        install_loading: AtomicBool::new(false),
        session_id: OnceLock::new(),
        session_started: OnceFlag::default(),
        current_command: RwLock::new(None),
        command_run: Mutex::new(None),
        activated: Mutex::new(HashSet::new()),
        known_commands: RwLock::new(None),
        operation_names: OperationNames::default(),
        shut_down: AtomicBool::new(false),
        init_error: None,
    });

    let weak = Arc::downgrade(&core);
    match std::thread::Builder::new().name("argvio-worker".into()).spawn(move || worker(weak, rx)) {
        Ok(handle) => {
            if let Ok(mut w) = core.worker.lock() {
                *w = Some(handle);
            }
        }
        Err(e) => return disabled_client(Some(Error::Exporter(format!("worker thread: {e}")))),
    }
    Client { core }
}

/// The background worker: runs queued jobs until every sender is gone, which
/// happens when the last [`Client`] is dropped or on shutdown.
fn worker(core: Weak<Core>, rx: Receiver<Job>) {
    while let Ok(job) = rx.recv() {
        let Some(core) = core.upgrade() else { return };
        guard(Some(&core.counters), || job(&core));
    }
}

impl Client {
    /// Starts a [`ClientBuilder`].
    pub fn builder(
        api_key: impl Into<String>,
        cli_name: impl Into<String>,
        cli_version: impl Into<String>,
    ) -> ClientBuilder {
        ClientBuilder::new(api_key, cli_name, cli_version)
    }

    /// A client that does nothing, for tests and for code paths that need one
    /// before configuration is known.
    pub fn disabled() -> Client {
        disabled_client(None)
    }

    /// The consent tier resolved for this session.
    pub fn tier(&self) -> Tier {
        self.core.tier()
    }

    /// Reports whether this client is a no-op: explicitly disabled,
    /// disabled by `ARGVIO_DISABLED` or `DO_NOT_TRACK`, degraded by a
    /// construction error, or shut down.
    pub fn is_disabled(&self) -> bool {
        !self.core.enabled()
    }

    /// Why construction degraded this client to a no-op, if it did.
    pub fn init_error(&self) -> Option<&Error> {
        self.core.init_error.as_ref()
    }

    /// A snapshot of in-process counters about dropped records. Never sent
    /// over the network.
    pub fn stats(&self) -> Stats {
        self.core.counters.snapshot()
    }

    /// Runs `f` with panics contained and counted: no panic ever escapes into
    /// the host CLI.
    pub(crate) fn run(&self, f: impl FnOnce()) {
        guard(Some(&self.core.counters), f);
    }

    // --- flush and shutdown -------------------------------------------------

    /// Blocks until everything queued so far has been handed to the
    /// exporters and an export attempt has completed, or `shutdown_timeout`
    /// (5 seconds by default) has passed. A no-op returning `Ok` on a
    /// disabled client. Blocks the calling thread: from async code, use
    /// `spawn_blocking`.
    pub fn flush(&self) -> Result<(), Error> {
        self.flush_with_timeout(self.core.shutdown_timeout)
    }

    /// [`flush`](Self::flush) bounded by `timeout`.
    pub fn flush_with_timeout(&self, timeout: Duration) -> Result<(), Error> {
        guard(Some(&self.core.counters), || {
            if !self.core.enabled() {
                return Ok(());
            }
            self.drain(Instant::now() + timeout)?;
            let Some(p) = &self.core.providers else { return Ok(()) };
            let mut errs = Vec::new();
            if let Err(e) = p.tracer.force_flush() {
                errs.push(format!("traces: {e:?}"));
            }
            if let Err(e) = p.meter.force_flush() {
                errs.push(format!("metrics: {e:?}"));
            }
            if let Err(e) = p.logger.force_flush() {
                errs.push(format!("logs: {e:?}"));
            }
            join_errors(errs)
        })
        .unwrap_or(Err(Error::RecoveredPanic))
    }

    /// Blocks until every job dispatched before the call has run on the
    /// worker, or `deadline` passes.
    fn drain(&self, deadline: Instant) -> Result<(), Error> {
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let mut sentinel: Option<Job> = Some(Box::new(move |_| {
            let _ = done_tx.send(());
        }));
        loop {
            {
                let tx = self.core.tx.lock().map_err(|_| Error::RecoveredPanic)?;
                let Some(tx) = tx.as_ref() else { return Ok(()) };
                let Some(job) = sentinel.take() else { break };
                match tx.try_send(job) {
                    Ok(()) => break,
                    Err(TrySendError::Full(j)) => sentinel = Some(j),
                    Err(TrySendError::Disconnected(_)) => return Ok(()),
                }
            }
            // The queue is full of real work: wait for room rather than racing
            // ahead of the backlog, but never past the caller's deadline.
            if Instant::now() >= deadline {
                return Err(Error::Export("flush timed out".to_string()));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        done_rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| Error::Export("flush timed out".to_string()))
    }

    /// Flushes queued telemetry (best effort, bounded by the shutdown
    /// timeout, 5 seconds by default) and releases the worker thread and
    /// exporter connections. Afterwards the client permanently behaves as a
    /// disabled no-op. Safe to call on a disabled client and more than once.
    /// Blocks the calling thread: from async code, use `spawn_blocking`.
    pub fn shutdown(&self) -> Result<(), Error> {
        self.shutdown_with_timeout(self.core.shutdown_timeout)
    }

    /// [`shutdown`](Self::shutdown) bounded by `timeout`.
    pub fn shutdown_with_timeout(&self, timeout: Duration) -> Result<(), Error> {
        guard(Some(&self.core.counters), || {
            let core = &self.core;
            if core.disabled || core.shut_down.swap(true, Ordering::AcqRel) {
                return Ok(());
            }
            let deadline = Instant::now() + timeout;
            // Jobs already queued still run; `drain`'s sentinel is behind them.
            // `enabled()` is already false, but drain writes to the queue
            // directly, so it still goes through.
            let _ = self.drain(deadline);
            // Closing the queue ends the worker once it has run what is left.
            if let Ok(mut tx) = core.tx.lock() {
                tx.take();
            }
            if let Ok(mut w) = core.worker.lock() {
                if let Some(handle) = w.take() {
                    join_until(handle, deadline);
                }
            }

            let mut errs = Vec::new();
            if let Some(p) = &core.providers {
                let remaining = deadline.saturating_duration_since(Instant::now());
                // Not a failure if something else already shut a provider down.
                if let Err(e) = p.tracer.shutdown_with_timeout(remaining) {
                    errs.push(format!("traces: {e:?}"));
                }
                if let Err(e) = p.meter.shutdown_with_timeout(remaining) {
                    errs.push(format!("metrics: {e:?}"));
                }
                if let Err(e) = p.logger.shutdown_with_timeout(remaining) {
                    errs.push(format!("logs: {e:?}"));
                }
            }
            if let Ok(mut rt) = core.runtime.lock() {
                if let Some(rt) = rt.take() {
                    rt.shutdown_background();
                }
            }
            join_errors(errs)
        })
        .unwrap_or(Err(Error::RecoveredPanic))
    }

    // --- session ------------------------------------------------------------

    /// Records the start of a CLI process session, which is what the server
    /// counts sessions, active installs and retention from. Call it as early
    /// as possible (the clap integration does it for you). Only the first call
    /// per client emits anything, so calling it from several entry points is
    /// fine.
    ///
    /// At [`Tier::Anonymous`] the event carries no identifiers. At
    /// [`Tier::Basic`] and above it also carries the per-process session ID
    /// and the install ID (a random UUID persisted in the CLI's config
    /// directory the first time it is needed, never derived from the user or
    /// machine), the executable's size in bytes and the startup overhead in
    /// milliseconds (see [`mark_process_start`](crate::mark_process_start)),
    /// the environment (shell, terminal, whether stdout is a terminal, and the
    /// Rust toolchain release), and the two facts the vendor reports itself:
    /// the config customization count and the auth state. A value that can't
    /// be measured is omitted rather than sent as zero. Shell and terminal are
    /// each one of a small fixed vocabulary; no path or raw environment value
    /// is ever sent.
    pub fn record_session_start(&self) {
        self.run(|| {
            let core = &self.core;
            if !core.enabled() || !core.session_started.first() {
                return;
            }
            let session_id = core.ensure_session_id();
            let basic = core.tier().allows(Tier::Basic);
            let mut startup = -1;
            let mut vendor_attrs = Vec::new();
            if basic {
                // Read here, not in the job, so queueing behind other work
                // doesn't count as startup.
                startup = startup_ms();
                // Also here: the vendor's callbacks may read state (config,
                // credentials) that is only safe to touch from the caller's
                // thread.
                vendor_attrs = core.vendor_session_attrs();
            }
            let ts = SystemTime::now();
            core.dispatch(move |core| {
                let mut attrs = core.identity_attrs(&session_id);
                if !core.install_method.is_empty() {
                    attrs.push(KeyValue::new(ATTR_INSTALL_METHOD, core.install_method.clone()));
                }
                if basic {
                    if let Some(size) = binary_size() {
                        attrs.push(KeyValue::new(ATTR_BINARY_SIZE_BYTES, size));
                    }
                    if startup >= 0 {
                        attrs.push(KeyValue::new(ATTR_STARTUP_MS, startup));
                    }
                    attrs.extend(read_session_environment());
                    attrs.extend(vendor_attrs);
                }
                core.emit_event_now(EVENT_SESSION_STARTED, Severity::Info, ts, attrs);
            });
        });
    }

    // --- commands -----------------------------------------------------------

    /// Records that a command began executing. `command_path` is the full
    /// command path (`"mycli sub subsub"`), reported as the dotted command
    /// name (`"sub.subsub"`). `flag_names` are the names of the flags the user
    /// set, never their values: flag values are arbitrary free-form input this
    /// SDK deliberately never accepts.
    ///
    /// The command name is recorded at every tier; flag names and the session
    /// ID at [`Tier::Basic`] and above.
    pub fn record_command_invocation(&self, command_path: &str, flag_names: &[String]) {
        self.run(|| {
            let core = &self.core;
            if !core.enabled() {
                return;
            }
            let name = core.command_name(command_path);
            if let Ok(mut cur) = core.current_command.write() {
                *cur = Some(Arc::from(name.as_str()));
            }
            let mut attrs = vec![KeyValue::new(ATTR_COMMAND_NAME, name)];
            if core.tier().allows(Tier::Basic) && !flag_names.is_empty() {
                attrs.push(KeyValue::new(ATTR_FLAG_NAMES, string_array(flag_names)));
            }
            let session_id = core.ensure_session_id();
            let span = core.begin_run().map(|run| run.span.clone());
            let ts = SystemTime::now();
            core.dispatch(move |core| {
                attrs.extend(core.identity_attrs(&session_id));
                core.emit_event_in(span.as_ref(), EVENT_COMMAND_INVOKED, Severity::Info, ts, attrs);
            });
        });
    }

    /// Records a completed command: a `cli.command.<name>` span covering its
    /// execution, plus the `cli.command.invocations` and `cli.command.duration`
    /// metrics. This is what the server's command frequency, latency,
    /// error-rate and exit-code dashboards are built from, so call it once for
    /// every command that ran (the clap integration does).
    ///
    /// Available at every tier; flag names and process resource usage are only
    /// attached at [`Tier::Basic`] and above. The span then carries the
    /// process's peak resident memory in bytes and its CPU time (user plus
    /// system) in milliseconds, read once when this is called. They cover the
    /// whole process, not just this command, so in a long-lived or
    /// multi-command process they are cumulative. A measure the platform
    /// can't provide (Windows has neither) is omitted rather than sent as
    /// zero.
    pub fn record_command(&self, result: CommandResult) {
        self.run(|| {
            let core = &self.core;
            if !core.enabled() {
                return;
            }
            let duration = result.duration;
            let start = result
                .start
                .unwrap_or_else(|| SystemTime::now().checked_sub(duration).unwrap_or(SystemTime::UNIX_EPOCH));
            let name = core.command_name(&result.path);
            let attrs = vec![
                core.tier_attr(),
                KeyValue::new(ATTR_COMMAND_NAME, name.clone()),
                KeyValue::new(ATTR_EXIT_CODE, i64::from(result.exit_code)),
            ];
            let outcome = result.outcome;
            // Not on the metrics.
            let outcome_attr = outcome.as_str().map(|o| KeyValue::new(ATTR_OUTCOME, o));
            let mut span_attrs = attrs.clone();
            span_attrs.extend(outcome_attr.clone());
            span_attrs.push(KeyValue::new(ATTR_DURATION_MS, duration_ms_i64(duration)));
            if core.tier().allows(Tier::Basic) {
                if !result.flag_names.is_empty() {
                    span_attrs.push(KeyValue::new(ATTR_FLAG_NAMES, string_array(&result.flag_names)));
                }
                let defaults = &result.default_flag_names;
                if !defaults.is_empty() {
                    let defaults = &defaults[..defaults.len().min(MAX_DEFAULT_FLAG_NAMES)];
                    span_attrs.push(KeyValue::new(ATTR_FLAG_DEFAULTS, string_array(defaults)));
                }
                let (peak_rss, cpu_ms) = process_usage();
                if peak_rss > 0 {
                    span_attrs.push(KeyValue::new(ATTR_PEAK_RSS_BYTES, peak_rss));
                }
                if cpu_ms > 0 {
                    span_attrs.push(KeyValue::new(ATTR_CPU_TIME_MS, cpu_ms));
                }
            }
            let session_id = core.ensure_session_id();
            let exit_code = result.exit_code;
            let Some(run) = core.active_run() else { return };
            run.end();
            let ts = SystemTime::now();
            core.dispatch(move |core| {
                if let Some(tracer) = &core.tracer {
                    let builder = SpanBuilder::from_name(format!("{SPAN_COMMAND_PREFIX}{name}"))
                        .with_start_time(start)
                        .with_attributes(span_attrs);
                    let mut span = start_as(&run, || tracer.build_with_context(builder, &Context::new()));
                    if outcome.failed(exit_code) {
                        span.set_status(Status::error(""));
                    }
                    span.end_with_timestamp(start + duration);
                }
                if let Some(i) = &core.instruments {
                    i.invocations.add(1, &attrs);
                    i.latency.record(duration.as_secs_f64() * 1000.0, &attrs);
                }
                // The completed event ties the outcome to the session and
                // install, which the span can't carry; the server's
                // activation and friction views are built from it.
                let mut event = vec![
                    KeyValue::new(ATTR_COMMAND_NAME, name),
                    KeyValue::new(ATTR_EXIT_CODE, i64::from(exit_code)),
                    KeyValue::new(ATTR_DURATION_MS, duration_ms_i64(duration)),
                ];
                event.extend(outcome_attr);
                event.extend(core.identity_attrs(&session_id));
                core.emit_event_in(Some(&run.span), EVENT_COMMAND_COMPLETED, Severity::Info, ts, event);
            });
        });
    }

    /// Records that a command's help output was requested (`-h`/`--help` or
    /// an explicit help command).
    pub fn record_help_flag_usage(&self, command_path: &str) {
        self.run(|| {
            let core = &self.core;
            if !core.gate(Tier::Anonymous) {
                return;
            }
            core.emit_event(
                EVENT_HELP_VIEWED,
                Severity::Info,
                vec![
                    KeyValue::new(ATTR_COMMAND_NAME, core.command_name(command_path)),
                    KeyValue::new(ATTR_HELP_FLAG, "help"),
                ],
            );
        });
    }

    // --- features -----------------------------------------------------------

    /// Records that the user used one of the CLI's features, so vendors can
    /// see which features an install has actually adopted. The event carries
    /// the feature name, the name of the command last passed to
    /// [`record_command_invocation`](Self::record_command_invocation) (when
    /// there was one), and the session and install IDs.
    ///
    /// `feature` must be a fixed identifier chosen by the vendor in code (for
    /// example `"deploy.dry-run"`), never user input: it is sent as-is and
    /// this SDK does not scrub it. It is cut to 64 bytes, the server's limit,
    /// and an empty feature is ignored.
    ///
    /// Each distinct feature is reported at most once per client (once per
    /// process), to keep volume down; the server works out the first time an
    /// install used a feature on its own. The event needs [`Tier::Basic`],
    /// since it is only useful tied to an install; below that nothing is
    /// emitted and the feature is not remembered.
    pub fn record_feature_activated(&self, feature: &str) {
        self.run(|| {
            let core = &self.core;
            if !core.gate(Tier::Basic) {
                return;
            }
            let feature = truncate_utf8(feature, MAX_FEATURE_LENGTH);
            if feature.is_empty() {
                return;
            }
            match core.activated.lock() {
                Ok(mut seen) => {
                    if !seen.insert(feature.to_string()) {
                        return;
                    }
                }
                Err(_) => return,
            }
            let mut attrs = vec![KeyValue::new(ATTR_FEATURE, feature.to_string())];
            if let Some(cmd) = core.current_command() {
                attrs.push(KeyValue::new(ATTR_COMMAND_NAME, cmd.to_string()));
            }
            let session_id = core.ensure_session_id();
            let span = core.run_span();
            let ts = SystemTime::now();
            core.dispatch(move |core| {
                attrs.extend(core.identity_attrs(&session_id));
                core.emit_event_in(span.as_ref(), EVENT_FEATURE_ACTIVATED, Severity::Info, ts, attrs);
            });
        });
    }

    // --- unknown commands ---------------------------------------------------

    /// Registers the CLI's own command set: the command paths (as for
    /// [`record_command_invocation`](Self::record_command_invocation), such as
    /// `"mycli deploy push"` or `"deploy.push"`) that
    /// [`record_unknown_command`](Self::record_unknown_command) may report as
    /// a suggestion. Replaces any set given before. The clap integration calls
    /// this for you; call it yourself only when you record unknown commands by
    /// hand.
    pub fn set_known_commands<S: AsRef<str>>(&self, command_paths: &[S]) {
        self.run(|| {
            let core = &self.core;
            if !core.enabled() {
                return;
            }
            let known: HashSet<String> = command_paths
                .iter()
                .map(AsRef::as_ref)
                .filter(|p| !p.trim().is_empty())
                .map(|p| core.command_name(p))
                .collect();
            if let Ok(mut k) = core.known_commands.write() {
                *k = Some(known);
            }
        });
    }

    /// The registered command name `path` refers to, or `None`. What it
    /// returns is the registered string itself, never the caller's, so nothing
    /// the caller passed in can reach the wire.
    fn known_command(&self, path: &str) -> Option<String> {
        let core = &self.core;
        if path.is_empty() || path.len() > 4 * MAX_COMMAND_NAME_LENGTH {
            return None;
        }
        let known = core.known_commands.read().ok()?;
        let known = known.as_ref()?;
        let name = core.command_name(path);
        known.get(&name).cloned()
    }

    /// Records one attempt to run a command that does not exist, so vendors
    /// can see how often users mistype commands and which ones they were
    /// reaching for. It emits `cli.command.unknown`, which carries no command
    /// name, flags, session or install ID and an empty body.
    ///
    /// The typed text is deliberately not a parameter: a mistyped command is
    /// arbitrary user input and may be a secret, a path or a sentence, so this
    /// SDK accepts none of it, nor anything derived from it (a prefix, a hash,
    /// a length). `suggestion` is the nearest command the CLI itself knows,
    /// chosen by the CLI from its own command table; pass `None` when no
    /// command is close enough. It is sent only if it names a command
    /// registered with [`set_known_commands`](Self::set_known_commands) and at
    /// [`Tier::Basic`] and above; anything else is dropped and the attempt is
    /// still recorded without it.
    ///
    /// At [`Tier::Anonymous`] the event is a bare count of attempts.
    pub fn record_unknown_command(&self, suggestion: Option<&str>) {
        self.run(|| {
            let core = &self.core;
            if !core.gate(Tier::Anonymous) {
                return;
            }
            let mut attrs = Vec::new();
            if core.tier().allows(Tier::Basic) {
                if let Some(name) = suggestion.and_then(|s| self.known_command(s)) {
                    attrs.push(KeyValue::new(ATTR_SUGGESTION, name));
                }
            }
            core.emit_event(EVENT_COMMAND_UNKNOWN, Severity::Info, attrs);
        });
    }

    // --- errors -------------------------------------------------------------

    /// Records that a command failed with an error, classified by category
    /// rather than its raw message or stack trace. This is deliberately the
    /// only error-recording capability available below [`Tier::OptIn`]: it is
    /// structurally impossible to pass a stack trace or raw error message
    /// through this signature. Raw error detail is only reachable through
    /// [`opt_in`](Self::opt_in), which only returns a recorder when the
    /// resolved tier is actually [`Tier::OptIn`].
    ///
    /// At every tier this counts the error on the `cli.errors` metric by
    /// command. At [`Tier::Basic`] and above the category is attached as the
    /// error type and a `cli.error.raised` event is emitted too, tied to the
    /// session and install.
    pub fn record_error(&self, command_path: &str, category: ErrorCategory) {
        self.record_error_inner(command_path, category, None);
    }

    /// [`record_error`](Self::record_error) with a vendor-assigned reason: a
    /// finer, fixed-vocabulary cause within the category (`"no-token"`,
    /// `"invalid-url"`), sent as `cli.error.reason` at [`Tier::Basic`] and
    /// above.
    ///
    /// `reason` must be a fixed identifier chosen by the vendor in code, never
    /// the error's message or anything derived from user input. It is sent
    /// as-is and this SDK does not scrub it, but it must match
    /// `^[a-z0-9][a-z0-9._-]*$` and be at most 64 bytes: a reason that doesn't
    /// is dropped, and the error is still recorded without one.
    pub fn record_error_with_reason(&self, command_path: &str, category: ErrorCategory, reason: &str) {
        self.record_error_inner(command_path, category, Some(reason));
    }

    fn record_error_inner(&self, command_path: &str, category: ErrorCategory, reason: Option<&str>) {
        self.run(|| {
            let core = &self.core;
            if !core.enabled() {
                return;
            }
            let mut attrs = vec![KeyValue::new(ATTR_COMMAND_NAME, core.command_name(command_path))];
            let basic = core.tier().allows(Tier::Basic);
            if basic {
                attrs.push(KeyValue::new(ATTR_ERROR_TYPE, category.as_str()));
                if let Some(r) = reason.filter(|r| valid_identifier(r)) {
                    attrs.push(KeyValue::new(ATTR_ERROR_REASON, r.to_string()));
                }
            }
            let mut metric_attrs = vec![core.tier_attr()];
            metric_attrs.extend(attrs.iter().cloned());
            let session_id = core.ensure_session_id();
            let span = core.run_span();
            let ts = SystemTime::now();
            core.dispatch(move |core| {
                if let Some(i) = &core.instruments {
                    i.errors.add(1, &metric_attrs);
                }
                if basic {
                    attrs.extend(core.identity_attrs(&session_id));
                    core.emit_event_in(span.as_ref(), EVENT_ERROR_RAISED, Severity::Error, ts, attrs);
                }
            });
        });
    }

    /// Returns an [`OptInScope`] if, and only if, the client's resolved
    /// consent tier is [`Tier::OptIn`]; otherwise `None`:
    ///
    /// ```
    /// # let client = argvio::Client::disabled();
    /// # let err = std::io::Error::other("boom");
    /// if let Some(scope) = client.opt_in() {
    ///     scope.record_error_detail("mycli deploy", &err);
    /// }
    /// ```
    pub fn opt_in(&self) -> Option<OptInScope> {
        (self.core.enabled() && self.core.tier() == Tier::OptIn).then(|| OptInScope { client: self.clone() })
    }
}

/// Telemetry capabilities that require the user's explicit [`Tier::OptIn`]
/// consent, structurally separated from [`Client`] so raw error content
/// (messages, stack traces) can never be passed through a lower-tier code path
/// by mistake: no method anywhere outside this type accepts that data. Get one
/// from [`Client::opt_in`].
#[derive(Clone, Debug)]
pub struct OptInScope {
    client: Client,
}

impl OptInScope {
    /// Records an error's message at full fidelity. Re-checks the tier
    /// defensively, not just when the scope was created.
    pub fn record_error_detail(&self, command_path: &str, err: &dyn std::error::Error) {
        self.record(command_path, &err.to_string(), None);
    }

    /// [`record_error_detail`](Self::record_error_detail) with a raw stack
    /// trace attached. A separate, explicitly named method so call sites make
    /// an affirmative, visible choice to capture stack traces.
    pub fn record_error_detail_with_stack(&self, command_path: &str, err: &dyn std::error::Error, stack: &str) {
        self.record(command_path, &err.to_string(), Some(stack));
    }

    fn record(&self, command_path: &str, message: &str, stack: Option<&str>) {
        self.client.run(|| {
            let core = &self.client.core;
            if !core.gate(Tier::OptIn) {
                return;
            }
            let mut attrs = vec![
                KeyValue::new(ATTR_COMMAND_NAME, core.command_name(command_path)),
                KeyValue::new(ATTR_ERROR_MESSAGE, message.to_string()),
            ];
            if let Some(stack) = stack.filter(|s| !s.is_empty()) {
                attrs.push(KeyValue::new(ATTR_ERROR_STACK, stack.to_string()));
            }
            let (span, ts) = (core.run_span(), SystemTime::now());
            core.dispatch(move |core| {
                core.emit_event_in(span.as_ref(), EVENT_ERROR_RAISED, Severity::Error, ts, attrs);
            });
        });
    }
}

/// One completed command, for [`Client::record_command`].
#[derive(Clone, Debug, Default)]
pub struct CommandResult {
    /// The full command path, as for [`Client::record_command_invocation`].
    pub path: String,
    /// The names (never values) of the flags the user set. Only sent at
    /// [`Tier::Basic`] and above.
    pub flag_names: Vec<String>,
    /// The names of the other flags the command accepts, which it ran with
    /// the default of. Never their values, which may be computed on the user's
    /// machine. Only sent at [`Tier::Basic`] and above, at most 256.
    pub default_flag_names: Vec<String>,
    /// When the command began. `None` means `duration` before now.
    pub start: Option<SystemTime>,
    /// How long the command ran.
    pub duration: Duration,
    /// The command's exit code. It is always reported as given.
    pub exit_code: i32,
    /// Whether the command failed, when `exit_code` doesn't say it.
    pub outcome: CommandOutcome,
}

fn duration_ms_i64(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

fn join_errors(errs: Vec<String>) -> Result<(), Error> {
    if errs.is_empty() {
        Ok(())
    } else {
        Err(Error::Export(errs.join("; ")))
    }
}

/// Waits for `handle` to finish, but no later than `deadline`.
fn join_until(handle: JoinHandle<()>, deadline: Instant) {
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return; // detach: never hang the host CLI on shutdown
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = handle.join();
}
