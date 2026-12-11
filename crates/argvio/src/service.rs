//! Service mode: lifecycle telemetry for long-running commands (`serve`, a
//! daemon, a watcher), which a command span sent at exit can't describe.

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use opentelemetry::logs::Severity;
use opentelemetry::KeyValue;

use crate::client::{Client, Core};
use crate::metrics::{MetricOptions, Unit};
use crate::taxonomy::valid_identifier;
use crate::taxonomy::{ATTR_COMMAND_NAME, ATTR_CPU_TIME_MS, ATTR_EXIT_CODE, ATTR_PEAK_RSS_BYTES};
use crate::tier::Tier;
use crate::usage::process_usage;

/// Sent once, when a long-running command begins.
pub const EVENT_SERVICE_STARTED: &str = "cli.service.started";
/// Sent every heartbeat interval while it runs.
pub const EVENT_SERVICE_HEARTBEAT: &str = "cli.service.heartbeat";
/// Sent once, when it ends and can still report.
pub const EVENT_SERVICE_STOPPED: &str = "cli.service.stopped";

/// How long the process has been running, in milliseconds.
pub const ATTR_SERVICE_UPTIME_MS: &str = "cli.service.uptime_ms";
/// How often heartbeats are sent, in milliseconds.
pub const ATTR_SERVICE_HEARTBEAT_INTERVAL: &str = "cli.service.heartbeat_interval_ms";
/// Why the process ended; see [`StopReason`].
pub const ATTR_SERVICE_STOP_REASON: &str = "cli.service.stop_reason";
/// What runs the process; see [`DeploymentKind`].
pub const ATTR_DEPLOYMENT_KIND: &str = "cli.deployment.kind";
/// `Basic`+: the current resident set size, in bytes, on heartbeats.
pub const ATTR_RSS_BYTES: &str = "cli.process.rss_bytes";

/// The settings snapshot of a long-running command.
pub const EVENT_SERVICE_CONFIG: &str = "cli.service.config";
/// Starts each setting attribute: `cli.setting.storage`.
pub const ATTR_SETTING_PREFIX: &str = "cli.setting.";
/// How many settings one snapshot carries; the server keeps no more.
pub const MAX_SETTINGS: usize = 32;

/// `cli.setting.*` attributes: valid entries only, the first
/// [`MAX_SETTINGS`] by key.
fn setting_attrs<K: AsRef<str>, V: AsRef<str>>(settings: impl IntoIterator<Item = (K, V)>) -> Vec<KeyValue> {
    let mut valid: Vec<(String, String)> = settings
        .into_iter()
        .filter(|(k, v)| valid_identifier(k.as_ref()) && valid_identifier(v.as_ref()))
        .map(|(k, v)| (k.as_ref().to_string(), v.as_ref().to_string()))
        .collect();
    valid.sort();
    valid.dedup_by(|a, b| a.0 == b.0);
    valid.truncate(MAX_SETTINGS);
    valid.into_iter().map(|(k, v)| KeyValue::new(format!("{ATTR_SETTING_PREFIX}{k}"), v)).collect()
}

/// A reading sampled at every heartbeat; see [`ServiceOptions::gauge`].
#[derive(Clone)]
struct Gauge {
    name: String,
    unit: Unit,
    read: Arc<dyn Fn() -> f64 + Send + Sync>,
}

impl std::fmt::Debug for Gauge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gauge").field("name", &self.name).field("unit", &self.unit).finish_non_exhaustive()
    }
}

/// The default heartbeat interval.
pub const DEFAULT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// The shortest heartbeat interval accepted.
pub const MIN_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);
/// The longest heartbeat interval accepted.
pub const MAX_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Why a long-running command ended: the server's `cli.service.stop_reason`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// A graceful stop: a signal, an API call, the end of the work.
    Shutdown,
    /// A stop on an error the command returned.
    Error,
    /// A crash the process could still report.
    Panic,
    /// A stop the process chose for lack of work.
    Idle,
    /// A restart into a new version.
    Upgrade,
    /// Any other reason.
    Other,
}

impl StopReason {
    /// The wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            StopReason::Shutdown => "shutdown",
            StopReason::Error => "error",
            StopReason::Panic => "panic",
            StopReason::Idle => "idle",
            StopReason::Upgrade => "upgrade",
            StopReason::Other => "other",
        }
    }

    /// `Shutdown` for `Ok`, `Error` for `Err`.
    pub fn for_result<T, E>(result: &Result<T, E>) -> StopReason {
        if result.is_ok() {
            StopReason::Shutdown
        } else {
            StopReason::Error
        }
    }
}

/// What runs a long-running process: the server's `cli.deployment.kind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeploymentKind {
    /// A Kubernetes pod.
    Kubernetes,
    /// Another container runtime.
    Container,
    /// A systemd service.
    Systemd,
    /// A launchd job.
    Launchd,
    /// A Windows service.
    WindowsService,
    /// None of these.
    Unmanaged,
}

impl DeploymentKind {
    /// The wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            DeploymentKind::Kubernetes => "kubernetes",
            DeploymentKind::Container => "container",
            DeploymentKind::Systemd => "systemd",
            DeploymentKind::Launchd => "launchd",
            DeploymentKind::WindowsService => "windows_service",
            DeploymentKind::Unmanaged => "unmanaged",
        }
    }
}

/// Detects what runs the current process, from the environment and a few
/// file checks, without reading any value it would send: a Kubernetes pod
/// (`KUBERNETES_SERVICE_HOST` is set), another container (`/.dockerenv`,
/// `/run/.containerenv`, or the `container` variable systemd-nspawn and
/// Podman set), a systemd service (stderr is the journal stream systemd
/// announces in `JOURNAL_STREAM`), a launchd job (on macOS, the parent is
/// launchd), or none of these. Windows services aren't detected: pass
/// [`ServiceOptions::deployment`].
pub fn detect_deployment() -> DeploymentKind {
    detect_with(&|k| std::env::var(k).ok(), &|p| std::path::Path::new(p).exists(), stderr_id, parent_is_init())
}

fn detect_with(
    env: &dyn Fn(&str) -> Option<String>,
    exists: &dyn Fn(&str) -> bool,
    stderr_id: fn() -> Option<String>,
    parent_is_init: bool,
) -> DeploymentKind {
    let set = |k: &str| env(k).is_some_and(|v| !v.is_empty());
    if set("KUBERNETES_SERVICE_HOST") {
        return DeploymentKind::Kubernetes;
    }
    if exists("/.dockerenv") || exists("/run/.containerenv") || set("container") {
        return DeploymentKind::Container;
    }
    if cfg!(target_os = "linux") {
        if let Some(stream) = env("JOURNAL_STREAM").filter(|s| !s.is_empty()) {
            if stderr_id().as_deref() == Some(stream.as_str()) {
                return DeploymentKind::Systemd;
            }
        }
    }
    if cfg!(target_os = "macos") && parent_is_init {
        return DeploymentKind::Launchd;
    }
    DeploymentKind::Unmanaged
}

#[cfg(target_os = "linux")]
fn stderr_id() -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata("/proc/self/fd/2").ok()?;
    Some(format!("{}:{}", m.dev(), m.ino()))
}

#[cfg(not(target_os = "linux"))]
fn stderr_id() -> Option<String> {
    None
}

#[cfg(unix)]
fn parent_is_init() -> bool {
    std::os::unix::process::parent_id() == 1
}

#[cfg(not(unix))]
fn parent_is_init() -> bool {
    false
}

/// The process's resident set size now, in bytes, or 0 where it can't be
/// read (only Linux is supported).
#[cfg(target_os = "linux")]
fn current_rss() -> i64 {
    let Ok(statm) = std::fs::read_to_string("/proc/self/statm") else { return 0 };
    let Some(pages) = statm.split_whitespace().nth(1).and_then(|p| p.parse::<i64>().ok()) else { return 0 };
    pages.saturating_mul(4096).max(0)
}

#[cfg(not(target_os = "linux"))]
fn current_rss() -> i64 {
    0
}

/// Options for [`Client::start_service`].
#[derive(Clone, Default)]
pub struct ServiceOptions {
    heartbeat_interval: Option<Duration>,
    deployment: Option<DeploymentKind>,
    settings: Option<Vec<(String, String)>>,
    gauges: Vec<Gauge>,
}

impl std::fmt::Debug for ServiceOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceOptions")
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("deployment", &self.deployment)
            .field("settings", &self.settings)
            .field("gauges", &self.gauges)
            .finish()
    }
}

impl ServiceOptions {
    /// How often to send a heartbeat, clamped to 1 minute to 1 hour. The
    /// default is 15 minutes.
    pub fn heartbeat_interval(mut self, d: Duration) -> Self {
        self.heartbeat_interval = Some(d);
        self
    }

    /// Reports `kind` instead of what [`detect_deployment`] finds.
    pub fn deployment(mut self, kind: DeploymentKind) -> Self {
        self.deployment = Some(kind);
        self
    }

    /// Adds a setting to the configuration snapshot sent right after the
    /// service starts. See [`Service::report_settings`] for the rules.
    pub fn setting(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.settings.get_or_insert_with(Vec::new).push((key.into(), value.into()));
        self
    }

    /// Samples `read` at every heartbeat and records the reading as a
    /// `cli.value` data point named `name` (see [`Client::value`]), for a
    /// quantity that changes over the service's life: open connections,
    /// queue depth, items watched. `name` follows the `Client::value` rules:
    /// a fixed identifier from code. A negative or non-finite reading is
    /// skipped, and so is one whose `read` panics.
    pub fn gauge(
        mut self,
        name: impl Into<String>,
        unit: Unit,
        read: impl Fn() -> f64 + Send + Sync + 'static,
    ) -> Self {
        self.gauges.push(Gauge { name: name.into(), unit, read: Arc::new(read) });
        self
    }
}

/// The shortest interval allowed; lowered by tests to run heartbeats fast.
#[cfg(not(test))]
fn min_interval() -> Duration {
    MIN_HEARTBEAT_INTERVAL
}
#[cfg(test)]
fn min_interval() -> Duration {
    Duration::from_millis(5)
}

/// One run of a long-running command, from [`Client::start_service`] to
/// [`stop`](Self::stop). While it runs a background thread sends a heartbeat
/// every interval, so the server can show what is running now and tell a
/// crash (heartbeats stop without a stop event) from a graceful stop.
///
/// Dropping a `Service` that wasn't stopped stops it: with
/// [`StopReason::Panic`] while the thread is unwinding from a panic,
/// [`StopReason::Other`] otherwise. Every method is safe on a service from a
/// disabled client (a no-op).
#[derive(Debug)]
pub struct Service {
    client: Client,
    command: String,
    start: Instant,
    interval: Duration,
    stop_tx: Mutex<Option<Sender<()>>>,
    heartbeats: Mutex<Option<JoinHandle<()>>>,
    gauges: Mutex<Arc<[Gauge]>>,
}

impl Client {
    /// Begins a service run for a long-running command: the counterpart, for
    /// a process that runs for hours or days, of the
    /// [`record_command`](Self::record_command) a short command gets when it
    /// ends. `command_path` is the full command path, as for
    /// [`record_command_invocation`](Self::record_command_invocation).
    ///
    /// It records the session start (if not done yet), sends
    /// `cli.service.started` with the heartbeat interval and the deployment
    /// kind, and from then on a `cli.service.heartbeat` every interval with
    /// the uptime and, at `Basic`+, the current and peak resident memory and
    /// CPU time. Each lifecycle event is flushed when sent. Call
    /// [`Service::stop`] when the command ends; a process killed before that
    /// stops sending heartbeats, which the server counts as lost.
    ///
    /// Don't call `record_command` for the same command (`argvio-clap`
    /// doesn't): a service run is not a command invocation, and its duration
    /// would skew command latency.
    ///
    /// At each heartbeat the client re-reads consent from its provider: a
    /// lower tier applies from then on to every record the client sends, a
    /// higher one takes a restart.
    pub fn start_service(&self, command_path: &str, options: ServiceOptions) -> Service {
        let interval = options
            .heartbeat_interval
            .unwrap_or(DEFAULT_HEARTBEAT_INTERVAL)
            .clamp(min_interval(), MAX_HEARTBEAT_INTERVAL);
        let svc = Service {
            client: self.clone(),
            command: self.core.command_name(command_path),
            start: Instant::now(),
            interval,
            stop_tx: Mutex::new(None),
            heartbeats: Mutex::new(None),
            gauges: Mutex::new(Arc::from(Vec::new())),
        };
        if !self.core.enabled() {
            return svc;
        }
        self.record_session_start();
        if let Ok(mut current) = self.core.current_command.write() {
            *current = Some(Arc::from(svc.command.as_str()));
        }
        let deployment = options.deployment.unwrap_or_else(detect_deployment);
        let mut attrs = svc.base_attrs();
        attrs.push(KeyValue::new(ATTR_DEPLOYMENT_KIND, deployment.as_str()));
        svc.emit(EVENT_SERVICE_STARTED, attrs);
        if let Some(settings) = &options.settings {
            svc.emit_settings(settings.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        }
        svc.flush();
        let gauges: Arc<[Gauge]> = options.gauges.into();

        let (tx, rx) = mpsc::channel::<()>();
        let weak = Arc::downgrade(&self.core);
        let (command, start, thread_gauges) = (svc.command.clone(), svc.start, gauges.clone());
        let spawned = std::thread::Builder::new().name("argvio-heartbeat".into()).spawn(move || loop {
            match rx.recv_timeout(interval) {
                Err(RecvTimeoutError::Timeout) => {
                    if !heartbeat(&weak, &command, start, interval, &thread_gauges) {
                        return;
                    }
                }
                _ => return,
            }
        });
        if let Ok(mut g) = svc.gauges.lock() {
            *g = gauges;
        }
        if let Ok(handle) = spawned {
            if let (Ok(mut t), Ok(mut h)) = (svc.stop_tx.lock(), svc.heartbeats.lock()) {
                *t = Some(tx);
                *h = Some(handle);
            }
        }
        svc
    }
}

/// Sends one heartbeat for a live client; false once the client is gone.
fn heartbeat(weak: &Weak<Core>, command: &str, start: Instant, interval: Duration, gauges: &[Gauge]) -> bool {
    let Some(core) = weak.upgrade() else { return false };
    if !core.enabled() {
        return false;
    }
    core.recheck_consent();
    let client = Client { core };
    for g in gauges {
        let read = g.read.clone();
        if let Ok(v) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read())) {
            client.value(&g.name, MetricOptions::new().unit(g.unit)).record(v, &[]);
        }
    }
    let core = client.core;
    let mut attrs = vec![
        KeyValue::new(ATTR_COMMAND_NAME, command.to_string()),
        KeyValue::new(ATTR_SERVICE_HEARTBEAT_INTERVAL, millis(interval)),
        KeyValue::new(ATTR_SERVICE_UPTIME_MS, millis(start.elapsed())),
    ];
    if core.tier().allows(Tier::Basic) {
        attrs.extend(usage_attrs(true));
    }
    let client = Client { core };
    emit_with_identity(&client, EVENT_SERVICE_HEARTBEAT, attrs);
    let _ = client.flush_with_timeout(client.core.export_timeout);
    true
}

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

fn usage_attrs(with_current: bool) -> Vec<KeyValue> {
    let mut attrs = Vec::new();
    if with_current {
        let rss = current_rss();
        if rss > 0 {
            attrs.push(KeyValue::new(ATTR_RSS_BYTES, rss));
        }
    }
    let (peak, cpu) = process_usage();
    if peak > 0 {
        attrs.push(KeyValue::new(ATTR_PEAK_RSS_BYTES, peak));
    }
    if cpu > 0 {
        attrs.push(KeyValue::new(ATTR_CPU_TIME_MS, cpu));
    }
    attrs
}

/// Queues `event` with the session and install ids the tier allows.
fn emit_with_identity(client: &Client, event: &'static str, attrs: Vec<KeyValue>) {
    let core = &client.core;
    let session_id = core.ensure_session_id();
    let ts = SystemTime::now();
    core.dispatch(move |core| {
        let mut attrs = attrs;
        attrs.extend(core.identity_attrs(&session_id));
        core.emit_event_now(event, Severity::Info, ts, attrs);
    });
}

impl Service {
    fn base_attrs(&self) -> Vec<KeyValue> {
        vec![
            KeyValue::new(ATTR_COMMAND_NAME, self.command.clone()),
            KeyValue::new(ATTR_SERVICE_HEARTBEAT_INTERVAL, millis(self.interval)),
        ]
    }

    pub(crate) fn emit(&self, event: &'static str, attrs: Vec<KeyValue>) {
        emit_with_identity(&self.client, event, attrs);
    }

    fn emit_settings<'a>(&self, settings: impl IntoIterator<Item = (&'a str, &'a str)>) {
        let mut attrs = vec![KeyValue::new(ATTR_COMMAND_NAME, self.command.clone())];
        attrs.extend(setting_attrs(settings));
        self.emit(EVENT_SERVICE_CONFIG, attrs);
    }

    /// Sends a snapshot of the service's settings as `cli.service.config`,
    /// for example after a configuration reload (give the first one to
    /// [`Client::start_service`] with [`ServiceOptions::setting`]). The
    /// server keeps the latest snapshot of each run and reports how many runs
    /// use each value. Does nothing once the run is stopped.
    ///
    /// # WARNING: keys and values are sent as-is, at every tier
    ///
    /// Each entry becomes the attribute `cli.setting.<key>`. Keys and values
    /// must be fixed identifiers chosen in the product's code, matching
    /// `^[a-z0-9][a-z0-9._-]*$` (64 bytes at most): a backend name
    /// (`"postgres"`), `"on"`/`"off"`, a mode. Never a path, a host, a URL, a
    /// port, a size the user typed or a secret, even reduced to that format.
    /// An invalid entry is dropped (the rest is sent), and past
    /// [`MAX_SETTINGS`] settings, in key order, the rest are dropped.
    pub fn report_settings<K: AsRef<str>, V: AsRef<str>>(&self, settings: impl IntoIterator<Item = (K, V)>) {
        if !self.is_running() {
            return;
        }
        let owned: Vec<(String, String)> =
            settings.into_iter().map(|(k, v)| (k.as_ref().to_string(), v.as_ref().to_string())).collect();
        self.emit_settings(owned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        self.flush();
    }

    pub(crate) fn flush(&self) {
        let _ = self.client.flush_with_timeout(self.client.core.export_timeout);
    }

    /// The command this run is for, as the dotted `cli.command.name`.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// How long the service has been running.
    pub fn uptime(&self) -> Duration {
        self.start.elapsed()
    }

    /// Whether the run is still going: started on a live client and not yet
    /// stopped.
    pub fn is_running(&self) -> bool {
        self.stop_tx.lock().map(|t| t.is_some()).unwrap_or(false)
    }

    /// Sends a heartbeat now, besides the scheduled ones: for example right
    /// after a configuration reload, so the new state shows without waiting
    /// for the interval. Does nothing once the run is stopped.
    pub fn heartbeat(&self) {
        if self.is_running() {
            let gauges = self.gauges.lock().map(|g| g.clone()).unwrap_or_else(|_| Arc::from(Vec::new()));
            heartbeat(&Arc::downgrade(&self.client.core), &self.command, self.start, self.interval, &gauges);
        }
    }

    /// Ends the run: stops the heartbeats, sends `cli.service.stopped` with
    /// the uptime, the reason, the exit code and, at `Basic`+, the peak
    /// resident memory and CPU time, then flushes, bounded by the client's
    /// export timeout. Only the first call does anything.
    pub fn stop(&self, reason: StopReason, exit_code: i32) {
        let tx = self.stop_tx.lock().ok().and_then(|mut t| t.take());
        let Some(tx) = tx else { return };
        let _ = tx.send(());
        if let Some(handle) = self.heartbeats.lock().ok().and_then(|mut h| h.take()) {
            let _ = handle.join();
        }
        let core = &self.client.core;
        if !core.enabled() {
            return;
        }
        let mut attrs = self.base_attrs();
        attrs.push(KeyValue::new(ATTR_SERVICE_UPTIME_MS, millis(self.uptime())));
        attrs.push(KeyValue::new(ATTR_SERVICE_STOP_REASON, reason.as_str()));
        attrs.push(KeyValue::new(ATTR_EXIT_CODE, i64::from(exit_code)));
        if core.tier().allows(Tier::Basic) {
            attrs.extend(usage_attrs(false));
        }
        self.emit(EVENT_SERVICE_STOPPED, attrs);
        self.flush();
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let reason = if std::thread::panicking() { StopReason::Panic } else { StopReason::Other };
        let code = if reason == StopReason::Panic { 101 } else { 0 };
        self.stop(reason, code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_deployments() {
        let none = |_: &str| false;
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(key, _)| *key == k).map(|(_, v)| v.to_string())
        };
        assert_eq!(
            detect_with(&env(&[("KUBERNETES_SERVICE_HOST", "10.0.0.1")]), &none, || None, false),
            DeploymentKind::Kubernetes
        );
        assert_eq!(detect_with(&env(&[]), &|p| p == "/.dockerenv", || None, false), DeploymentKind::Container);
        assert_eq!(detect_with(&env(&[("container", "podman")]), &none, || None, false), DeploymentKind::Container);
        assert_eq!(detect_with(&env(&[]), &none, || None, false), DeploymentKind::Unmanaged);
        let journal = detect_with(&env(&[("JOURNAL_STREAM", "8:1")]), &none, || Some("8:1".into()), false);
        let terminal = detect_with(&env(&[("JOURNAL_STREAM", "8:1")]), &none, || Some("9:2".into()), false);
        assert_eq!(terminal, DeploymentKind::Unmanaged);
        if cfg!(target_os = "linux") {
            assert_eq!(journal, DeploymentKind::Systemd);
        }
    }

    #[test]
    fn stop_reason_for_result() {
        assert_eq!(StopReason::for_result::<(), ()>(&Ok(())), StopReason::Shutdown);
        assert_eq!(StopReason::for_result::<(), ()>(&Err(())), StopReason::Error);
    }
}
