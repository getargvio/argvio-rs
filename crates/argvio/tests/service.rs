//! Service mode end to end: a real client exporting OTLP/HTTP to a local fake
//! collector.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use argvio::*;
use common::*;

fn client(c: &Collector, provider: impl ConsentProvider + 'static, dir: &std::path::Path) -> Client {
    ClientBuilder::new("secret-key", "mycli", "1.4.0")
        .endpoint(c.url())
        .http_transport()
        .consent_provider(provider)
        .install_id_path(dir.join("install-id"))
        .try_build()
        .expect("client builds")
}

fn int_attr(attrs: &[opentelemetry_proto::tonic::common::v1::KeyValue], key: &str) -> Option<i64> {
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    attrs.iter().find(|kv| kv.key == key).and_then(|kv| match kv.value.as_ref()?.value.as_ref()? {
        Value::IntValue(i) => Some(*i),
        _ => None,
    })
}

#[test]
fn lifecycle_events_are_flushed_as_they_happen() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, StaticProvider(Tier::Basic), dir.path());

    let svc = client.start_service(
        "mycli serve",
        ServiceOptions::default().deployment(DeploymentKind::Kubernetes).heartbeat_interval(Duration::from_secs(120)),
    );
    // No flush or shutdown: the start event is already exported.
    let logs = collector.logs();
    let started = log_named(&logs, EVENT_SERVICE_STARTED);
    assert_eq!(started.len(), 1);
    let attrs = attr_map(&started[0].attributes);
    assert_eq!(attrs[ATTR_COMMAND_NAME], "serve");
    assert_eq!(attrs[ATTR_DEPLOYMENT_KIND], "kubernetes");
    assert_eq!(int_attr(&started[0].attributes, ATTR_SERVICE_HEARTBEAT_INTERVAL), Some(120_000));
    assert!(has_attr(&started[0].attributes, ATTR_SESSION_ID));
    assert!(has_attr(&started[0].attributes, ATTR_INSTALL_ID));
    assert_eq!(log_named(&logs, EVENT_SESSION_STARTED).len(), 1);

    svc.heartbeat();
    let logs = collector.logs();
    let beat = log_named(&logs, EVENT_SERVICE_HEARTBEAT);
    assert_eq!(beat.len(), 1);
    assert!(int_attr(&beat[0].attributes, ATTR_SERVICE_UPTIME_MS).is_some());
    assert_eq!(attr_map(&beat[0].attributes)[ATTR_SESSION_ID], attrs[ATTR_SESSION_ID]);
    if cfg!(target_os = "linux") {
        assert!(int_attr(&beat[0].attributes, ATTR_RSS_BYTES).unwrap_or(0) > 0);
    }

    svc.stop(StopReason::Error, 3);
    svc.stop(StopReason::Shutdown, 0); // no-op
    svc.heartbeat(); // no-op once stopped
    let logs = collector.logs();
    let stopped = log_named(&logs, EVENT_SERVICE_STOPPED);
    assert_eq!(stopped.len(), 1);
    assert_eq!(attr_map(&stopped[0].attributes)[ATTR_SERVICE_STOP_REASON], "error");
    assert_eq!(int_attr(&stopped[0].attributes, ATTR_EXIT_CODE), Some(3));
    assert_eq!(log_named(&logs, EVENT_SERVICE_HEARTBEAT).len(), 1);
    client.shutdown().unwrap();
    assert!(collector.spans().iter().all(|s| !s.name.contains("serve")), "a service run sends no command span");
}

#[test]
fn dropping_a_running_service_stops_it() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, StaticProvider(Tier::Anonymous), dir.path());
    {
        let _svc = client.start_service("mycli serve", ServiceOptions::default());
    }
    let logs = collector.logs();
    let stopped = log_named(&logs, EVENT_SERVICE_STOPPED);
    assert_eq!(stopped.len(), 1);
    assert_eq!(attr_map(&stopped[0].attributes)[ATTR_SERVICE_STOP_REASON], "other");
    for l in logs.iter().filter(|l| l.event_name.starts_with("cli.service.")) {
        assert!(!has_attr(&l.attributes, ATTR_SESSION_ID), "anonymous tier: no session id");
        assert!(!has_attr(&l.attributes, ATTR_RSS_BYTES), "anonymous tier: no resource usage");
    }
}

struct Switch(Arc<AtomicU8>);

impl ConsentProvider for Switch {
    fn resolve(&self) -> Result<Tier, Error> {
        Ok(match self.0.load(Ordering::SeqCst) {
            0 => Tier::Anonymous,
            1 => Tier::Basic,
            _ => Tier::OptIn,
        })
    }
}

#[test]
fn heartbeats_lower_the_tier_but_never_raise_it() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let tier = Arc::new(AtomicU8::new(1));
    let client = client(&collector, Switch(tier.clone()), dir.path());
    assert_eq!(client.tier(), Tier::Basic);
    let svc = client.start_service("mycli serve", ServiceOptions::default());

    tier.store(0, Ordering::SeqCst);
    svc.heartbeat();
    assert_eq!(client.tier(), Tier::Anonymous);
    let logs = collector.logs();
    assert!(!has_attr(&log_named(&logs, EVENT_SERVICE_HEARTBEAT)[0].attributes, ATTR_SESSION_ID));

    tier.store(2, Ordering::SeqCst);
    svc.heartbeat();
    assert_eq!(client.tier(), Tier::Anonymous);
    svc.stop(StopReason::Shutdown, 0);
}

#[test]
fn disabled_client_service_is_a_noop() {
    let client = Client::disabled();
    let svc = client.start_service("mycli serve", ServiceOptions::default());
    assert!(!svc.is_running());
    svc.heartbeat();
    svc.stop(StopReason::Shutdown, 0);
}

#[test]
fn metrics_are_exported_as_deltas() {
    use opentelemetry_proto::tonic::metrics::v1::metric::Data;
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, StaticProvider(Tier::Anonymous), dir.path());
    client.record_counter("things", 2);
    client.flush().unwrap();
    client.record_counter("things", 3);
    client.shutdown().unwrap();
    let mut values = Vec::new();
    for m in collector.metrics().into_iter().filter(|m| m.name == METRIC_COUNTER) {
        let Some(Data::Sum(sum)) = m.data else { panic!("counter is a sum") };
        assert_eq!(sum.aggregation_temporality, 1, "delta");
        values.extend(sum.data_points.iter().map(|p| match p.value {
            Some(opentelemetry_proto::tonic::metrics::v1::number_data_point::Value::AsInt(i)) => i,
            _ => 0,
        }));
    }
    assert_eq!(values, vec![2, 3]);
}

#[test]
fn install_id_from_the_environment() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    // Only this test sets the variable, and tests in this file don't share
    // install id paths.
    std::env::set_var(INSTALL_ID_ENV_VAR, "6F1C2E5A-0B7D-4C3E-9A8B-1D2E3F4A5B6C");
    let client = client(&collector, StaticProvider(Tier::Basic), dir.path());
    client.record_session_start();
    client.shutdown().unwrap();
    std::env::remove_var(INSTALL_ID_ENV_VAR);
    let logs = collector.logs();
    let started = log_named(&logs, EVENT_SESSION_STARTED);
    assert_eq!(attr_map(&started[0].attributes)[ATTR_INSTALL_ID], "6f1c2e5a-0b7d-4c3e-9a8b-1d2e3f4a5b6c");
    assert!(!dir.path().join("install-id").exists());
}

#[test]
fn operations_are_aggregated_with_the_service_command() {
    use opentelemetry_proto::tonic::metrics::v1::metric::Data;
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, StaticProvider(Tier::Anonymous), dir.path());
    let svc = client.start_service("mycli serve", ServiceOptions::default());
    for _ in 0..3 {
        client.record_operation("GET /users/{id}", OperationKind::Http, Outcome::Ok, Duration::from_millis(20));
    }
    client.record_operation("/users?id=1", OperationKind::Http, Outcome::Ok, Duration::from_millis(1)); // invalid
    svc.stop(StopReason::Shutdown, 0);
    client.shutdown().unwrap();

    let mut points = Vec::new();
    for m in collector.metrics().into_iter().filter(|m| m.name == METRIC_OPERATION_DURATION) {
        let Some(Data::Histogram(h)) = m.data else { panic!("operations are a histogram") };
        assert_eq!(h.aggregation_temporality, 1, "delta");
        points.extend(h.data_points);
    }
    assert_eq!(points.len(), 1, "one data point for three calls; the invalid name dropped");
    let attrs = attr_map(&points[0].attributes);
    assert_eq!(points[0].count, 3);
    assert_eq!(attrs[ATTR_OPERATION_NAME], "GET /users/{id}");
    assert_eq!(attrs[ATTR_OPERATION_KIND], "http");
    assert_eq!(attrs[ATTR_OPERATION_OUTCOME], "ok");
    assert_eq!(attrs[ATTR_COMMAND_NAME], "serve");
}

#[test]
fn settings_are_sent_at_start_and_on_report() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, StaticProvider(Tier::Basic), dir.path());
    let svc = client.start_service(
        "mycli serve",
        ServiceOptions::default()
            .setting("storage", "postgres")
            .setting("tls", "on")
            .setting("url", "https://db.internal:5432")
            .setting("Bad Key", "on"),
    );
    let logs = collector.logs();
    let config = log_named(&logs, EVENT_SERVICE_CONFIG);
    assert_eq!(config.len(), 1, "flushed with the start");
    let attrs = attr_map(&config[0].attributes);
    assert_eq!(attrs[&format!("{ATTR_SETTING_PREFIX}storage")], "postgres");
    assert_eq!(attrs[&format!("{ATTR_SETTING_PREFIX}tls")], "on");
    assert_eq!(attrs.keys().filter(|k| k.starts_with(ATTR_SETTING_PREFIX)).count(), 2);
    assert!(has_attr(&config[0].attributes, ATTR_SESSION_ID));
    assert!(!has_attr(&config[0].attributes, ATTR_SERVICE_HEARTBEAT_INTERVAL));

    let many: Vec<(String, &str)> = (0..MAX_SETTINGS + 5).map(|i| (format!("k{i:02}"), "on")).collect();
    svc.report_settings(many);
    let logs = collector.logs();
    let config = log_named(&logs, EVENT_SERVICE_CONFIG);
    assert_eq!(config.len(), 2);
    let second = attr_map(&config[1].attributes);
    assert_eq!(second.keys().filter(|k| k.starts_with(ATTR_SETTING_PREFIX)).count(), MAX_SETTINGS);
    assert!(!second.contains_key(&format!("{ATTR_SETTING_PREFIX}k{MAX_SETTINGS}")));

    svc.stop(StopReason::Shutdown, 0);
    svc.report_settings([("storage", "sqlite")]);
    client.shutdown().unwrap();
    assert_eq!(log_named(&collector.logs(), EVENT_SERVICE_CONFIG).len(), 2, "nothing after stop");
}

#[test]
fn gauges_are_sampled_at_each_heartbeat() {
    use opentelemetry_proto::tonic::metrics::v1::metric::Data;
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, StaticProvider(Tier::Anonymous), dir.path());
    let open = Arc::new(AtomicU8::new(3));
    let reading = open.clone();
    let svc = client.start_service(
        "mycli serve",
        ServiceOptions::default()
            .gauge("conns.open", Unit::Count, move || f64::from(reading.load(Ordering::SeqCst)))
            .gauge("queue.bytes", Unit::Bytes, || 2048.0)
            .gauge("broken", Unit::Count, || panic!("no reading"))
            .gauge("nan", Unit::Count, || f64::NAN),
    );
    svc.heartbeat();
    open.store(5, Ordering::SeqCst);
    svc.heartbeat();
    svc.stop(StopReason::Shutdown, 0);
    client.shutdown().unwrap();

    let mut samples = std::collections::HashMap::<String, (u64, f64, String)>::new();
    for m in collector.metrics().into_iter().filter(|m| m.name == METRIC_VALUE) {
        let Some(Data::Histogram(h)) = m.data else { panic!("values are a histogram") };
        for p in h.data_points {
            let attrs = attr_map(&p.attributes);
            let e = samples.entry(attrs[ATTR_VALUE_NAME].clone()).or_default();
            e.0 += p.count;
            e.1 += p.sum.unwrap_or(0.0);
            e.2 = attrs[ATTR_VALUE_UNIT].clone();
        }
    }
    assert_eq!(samples["conns.open"].0, 2);
    assert_eq!(samples["conns.open"].1, 8.0, "3 then 5");
    assert_eq!(samples["queue.bytes"].2, "By");
    assert!(!samples.contains_key("broken") && !samples.contains_key("nan"));
}
