//! End-to-end: a real client exporting OTLP/HTTP to a local fake collector,
//! with the protobuf bodies decoded and asserted tier by tier.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use argvio::*;
use common::*;

fn client(c: &Collector, tier: Tier, dir: &std::path::Path) -> Client {
    ClientBuilder::new("secret-key", "mycli", "1.4.0")
        .endpoint(c.url())
        .http_transport()
        .consent_provider(StaticProvider(tier))
        .install_id_path(dir.join("install-id"))
        .install_method("cargo")
        .config_customized_count(3)
        .auth_state(AuthState::Authenticated)
        .commit("abc123")
        .try_build()
        .expect("client builds")
}

fn exercise(client: &Client) {
    client.record_session_start();
    client.record_command_invocation("mycli deploy push", &["--force".to_string(), "--region".to_string()]);
    client.record_feature_activated("deploy.dry-run");
    client.record_feature_activated("deploy.dry-run"); // deduplicated
    client.record_counter("openapi.scheme", 2);
    client.record_counter_with_label("openapi.scheme", 1, "bearer");
    client.record_duration("john.run", Duration::from_millis(40));
    client.counter("vulns.found", MetricOptions::new().dims(["severity", "check"])).add(5, &["high", "bola"]);
    client.value("scan.findings", MetricOptions::new().unit(Unit::Count)).record(0.0, &[]);
    client.record_help_flag_usage("mycli deploy");
    client.record_unknown_command(None);
    client.record_error_with_reason("mycli deploy push", ErrorCategory::Auth, "no-token");
    client.record_command(CommandResult {
        path: "mycli deploy push".into(),
        flag_names: vec!["--force".into()],
        duration: Duration::from_millis(250),
        exit_code: 1,
        ..CommandResult::default()
    });
    client.shutdown().expect("shutdown flushes");
}

#[test]
fn anonymous_tier_sends_no_identifiers() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, Tier::Anonymous, dir.path());
    exercise(&client);

    // The API key rides on every request.
    let reqs = collector.requests();
    assert!(!reqs.is_empty());
    assert!(reqs.iter().all(|r| r.headers.get("x-argvio-api-key").map(String::as_str) == Some("secret-key")));

    // Resource: identity of the CLI and host, on every signal.
    for path in ["/v1/traces", "/v1/logs", "/v1/metrics"] {
        let res = collector.resource_attrs(path);
        assert_eq!(res["service.name"], "mycli", "{path}");
        assert_eq!(res["cli.version"], "1.4.0");
        assert_eq!(res["telemetry.sdk.language"], "rust");
        assert_eq!(res["vcs.repository.ref.revision"], "abc123");
        assert!(res.contains_key("cli.os") && res.contains_key("cli.arch") && res.contains_key("cli.is_ci"));
    }

    let logs = collector.logs();
    let started = log_named(&logs, EVENT_SESSION_STARTED);
    assert_eq!(started.len(), 1);
    let attrs = attr_map(&started[0].attributes);
    assert_eq!(attrs[RESOURCE_ATTR_TIER], "anonymous");
    assert_eq!(attrs[ATTR_INSTALL_METHOD], "cargo");
    for forbidden in
        [ATTR_SESSION_ID, ATTR_INSTALL_ID, ATTR_SHELL, ATTR_RUNTIME_NAME, ATTR_AUTH_STATE, ATTR_BINARY_SIZE_BYTES]
    {
        assert!(!attrs.contains_key(forbidden), "{forbidden} leaked at anonymous");
    }

    let invoked = log_named(&logs, EVENT_COMMAND_INVOKED);
    let attrs = attr_map(&invoked[0].attributes);
    assert_eq!(attrs[ATTR_COMMAND_NAME], "deploy.push", "own CLI name dropped, dotted");
    assert!(!attrs.contains_key(ATTR_FLAG_NAMES) && !attrs.contains_key(ATTR_SESSION_ID));

    // Below Basic: no feature event, no error event, no flag names on the span.
    assert!(log_named(&logs, EVENT_FEATURE_ACTIVATED).is_empty());
    assert!(log_named(&logs, EVENT_ERROR_RAISED).is_empty());
    assert_eq!(log_named(&logs, EVENT_HELP_VIEWED).len(), 1);
    assert_eq!(log_named(&logs, EVENT_COMMAND_UNKNOWN).len(), 1);

    let spans = collector.spans();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].name, "cli.command.deploy.push");
    let attrs = attr_map(&spans[0].attributes);
    assert_eq!(attrs[ATTR_EXIT_CODE], "1");
    assert_eq!(attrs[ATTR_DURATION_MS], "250");
    assert!(!attrs.contains_key(ATTR_FLAG_NAMES) && !attrs.contains_key(ATTR_PEAK_RSS_BYTES));
    assert_eq!(spans[0].status.as_ref().map(|s| s.code), Some(2), "non-zero exit is an error status");
    assert_eq!(
        (spans[0].end_time_unix_nano - spans[0].start_time_unix_nano) / 1_000_000,
        250,
        "span covers the command's duration"
    );

    // Vendor metrics are accepted at the anonymous tier, without an install ID.
    let metrics = collector.metrics();
    let names: Vec<&str> = metrics.iter().map(|m| m.name.as_str()).collect();
    for want in [
        METRIC_COMMAND_INVOCATIONS,
        METRIC_COMMAND_DURATION,
        METRIC_ERRORS,
        METRIC_COUNTER,
        METRIC_MEASURE,
        METRIC_VALUE,
    ] {
        assert!(names.contains(&want), "missing metric {want}: {names:?}");
    }
    assert!(!dir.path().join("install-id").exists(), "no install ID is created below Basic");
}

#[test]
fn basic_tier_adds_identifiers_and_environment() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, Tier::Basic, dir.path());
    exercise(&client);

    let logs = collector.logs();
    let started = attr_map(&log_named(&logs, EVENT_SESSION_STARTED)[0].attributes);
    assert_eq!(started[RESOURCE_ATTR_TIER], "basic");
    assert_eq!(started[ATTR_SESSION_ID].len(), 32);
    assert_eq!(started[ATTR_INSTALL_ID].len(), 36);
    assert_eq!(started[ATTR_RUNTIME_NAME], "rust");
    assert!(started[ATTR_RUNTIME_VERSION].starts_with("1."));
    assert_eq!(started[ATTR_CONFIG_CUSTOMIZED_COUNT], "3");
    assert_eq!(started[ATTR_AUTH_STATE], "authenticated");
    assert!(started.contains_key(ATTR_TERMINAL) && started.contains_key(ATTR_STDOUT_IS_TTY));
    assert!(started[ATTR_BINARY_SIZE_BYTES].parse::<i64>().unwrap() > 0);
    assert!(started.contains_key(ATTR_STARTUP_MS));

    // The install ID is persisted and reused.
    let stored = std::fs::read_to_string(dir.path().join("install-id")).unwrap();
    assert_eq!(stored.trim(), started[ATTR_INSTALL_ID]);

    let invoked = attr_map(&log_named(&logs, EVENT_COMMAND_INVOKED)[0].attributes);
    assert_eq!(invoked[ATTR_FLAG_NAMES], "--force,--region");
    assert_eq!(invoked[ATTR_SESSION_ID], started[ATTR_SESSION_ID]);

    let features = log_named(&logs, EVENT_FEATURE_ACTIVATED);
    assert_eq!(features.len(), 1, "a feature is reported once per process");
    let f = attr_map(&features[0].attributes);
    assert_eq!(f[ATTR_FEATURE], "deploy.dry-run");
    assert_eq!(f[ATTR_COMMAND_NAME], "deploy.push");

    let errors = log_named(&logs, EVENT_ERROR_RAISED);
    assert_eq!(errors.len(), 1);
    let e = attr_map(&errors[0].attributes);
    assert_eq!(e[ATTR_ERROR_TYPE], "auth");
    assert_eq!(e[ATTR_ERROR_REASON], "no-token");
    assert!(!e.contains_key(ATTR_ERROR_MESSAGE) && !e.contains_key(ATTR_ERROR_STACK));

    let span = attr_map(&collector.spans()[0].attributes);
    assert_eq!(span[ATTR_FLAG_NAMES], "--force");
    #[cfg(unix)]
    assert!(span[ATTR_PEAK_RSS_BYTES].parse::<i64>().unwrap() > 0);

    let completed = attr_map(&log_named(&logs, EVENT_COMMAND_COMPLETED)[0].attributes);
    assert_eq!(completed[ATTR_SESSION_ID], started[ATTR_SESSION_ID]);
    assert_eq!(completed[ATTR_INSTALL_ID], started[ATTR_INSTALL_ID]);
}

#[test]
fn opt_in_detail_only_at_the_opt_in_tier() {
    let err = std::io::Error::other("connection refused to db.internal");

    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let basic = client(&collector, Tier::Basic, dir.path());
    assert!(basic.opt_in().is_none(), "no recorder below OptIn");
    basic.shutdown().unwrap();
    let logs = collector.logs();
    assert!(log_named(&logs, EVENT_ERROR_RAISED).is_empty());

    let collector = Collector::start();
    let optin = client(&collector, Tier::OptIn, dir.path());
    let scope = optin.opt_in().expect("OptIn tier yields a recorder");
    scope.record_error_detail_with_stack("mycli deploy", &err, "stack line 1\nstack line 2");
    optin.shutdown().unwrap();
    let logs = collector.logs();
    let raised = log_named(&logs, EVENT_ERROR_RAISED);
    assert_eq!(raised.len(), 1);
    let a = attr_map(&raised[0].attributes);
    assert_eq!(a[RESOURCE_ATTR_TIER], "optin_plus");
    assert_eq!(a[ATTR_ERROR_MESSAGE], "connection refused to db.internal");
    assert_eq!(a[ATTR_ERROR_STACK], "stack line 1\nstack line 2");
}

#[test]
fn unknown_command_suggestion_only_for_registered_commands() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, Tier::Basic, dir.path());
    client.set_known_commands(&["mycli deploy push", "mycli status"]);
    client.record_unknown_command(Some("mycli deploy push"));
    client.record_unknown_command(Some("secret-token-the-user-typed"));
    client.record_unknown_command(None);
    client.shutdown().unwrap();

    let logs = collector.logs();
    let unknown = log_named(&logs, EVENT_COMMAND_UNKNOWN);
    assert_eq!(unknown.len(), 3);
    let mut suggestions: Vec<Option<String>> =
        unknown.iter().map(|l| attr_map(&l.attributes).get(ATTR_SUGGESTION).cloned()).collect();
    suggestions.sort();
    assert_eq!(suggestions, vec![None, None, Some("deploy.push".to_string())]);
    assert!(
        collector.requests().iter().all(|r| !String::from_utf8_lossy(&r.body).contains("secret-token")),
        "what the user typed never reaches the wire"
    );
}

#[test]
fn invalid_vendor_identifiers_are_dropped() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, Tier::Basic, dir.path());
    client.record_counter("Bad Name/with spaces", 1);
    client.record_counter_with_label("ok.name", 1, "/home/alice/project");
    client.counter("dims", MetricOptions::new().dims(["a"])).add(1, &["not valid!"]);
    client.counter("dims", MetricOptions::new().dims(["a"])).add(1, &[]); // wrong arity
    client.value("v", MetricOptions::new()).record(f64::NAN, &[]);
    client.value("v", MetricOptions::new()).record(-1.0, &[]);
    client.record_counter("zero", 0);
    client.record_duration("zero", Duration::ZERO);
    client.shutdown().unwrap();

    let metrics = collector.metrics();
    assert!(
        metrics.iter().all(|m| ![METRIC_COUNTER, METRIC_MEASURE, METRIC_VALUE].contains(&m.name.as_str())),
        "nothing invalid may be exported: {:?}",
        metrics.iter().map(|m| &m.name).collect::<Vec<_>>()
    );
}

#[test]
fn disabled_client_makes_zero_network_calls() {
    let collector = Collector::start();
    let client =
        ClientBuilder::new("k", "mycli", "1.0.0").endpoint(collector.url()).http_transport().disabled().build();
    assert!(client.is_disabled());
    exercise_noop(&client);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(collector.connection_count(), 0);
    assert!(collector.requests().is_empty());
}

fn exercise_noop(client: &Client) {
    client.record_session_start();
    client.record_command_invocation("mycli x", &[]);
    client.record_command(CommandResult::default());
    client.record_error("mycli x", ErrorCategory::Internal);
    client.record_counter("a", 1);
    client.counter("a", MetricOptions::new()).add(1, &[]);
    client.record_feature_activated("f");
    client.record_unknown_command(None);
    client.record_help_flag_usage("mycli");
    assert!(client.opt_in().is_none());
    client.flush().unwrap();
    client.shutdown().unwrap();
    client.shutdown().unwrap();
}

#[test]
fn missing_endpoint_degrades_to_a_safe_noop() {
    std::env::remove_var("OTEL_EXPORTER_OTLP_ENDPOINT");
    let client = ClientBuilder::new("k", "mycli", "1.0.0").disable_otel_env_fallback().build();
    assert!(client.is_disabled());
    assert!(matches!(client.init_error(), Some(Error::NoEndpoint)));
    exercise_noop(&client);
    assert!(ClientBuilder::new("k", "mycli", "1.0.0").disable_otel_env_fallback().try_build().is_err());
}

#[test]
fn recording_after_shutdown_is_a_noop() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = client(&collector, Tier::Anonymous, dir.path());
    client.shutdown().unwrap();
    assert!(client.is_disabled());
    client.record_command(CommandResult { path: "mycli late".into(), ..CommandResult::default() });
    client.shutdown().unwrap();
    assert!(collector.spans().is_empty());
}

#[test]
fn queue_overflow_drops_and_counts_instead_of_blocking() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let client = ClientBuilder::new("k", "mycli", "1.0.0")
        .endpoint(collector.url())
        .http_transport()
        .queue_size(1)
        .consent_provider(StaticProvider(Tier::Basic))
        .install_id_path(dir.path().join("id"))
        .build();
    let start = std::time::Instant::now();
    for _ in 0..2000 {
        client.record_command_invocation("mycli x", &[]);
    }
    assert!(start.elapsed() < Duration::from_secs(2), "record calls must never block");
    assert!(client.stats().queue_overflow_dropped > 0);
    let _ = client.shutdown();
}

#[test]
fn clone_shares_one_client() {
    let collector = Collector::start();
    let dir = tempfile::tempdir().unwrap();
    let a = client(&collector, Tier::Anonymous, dir.path());
    let b = a.clone();
    let t = std::thread::spawn(move || {
        b.record_command(CommandResult { path: "mycli t".into(), ..CommandResult::default() })
    });
    t.join().unwrap();
    a.shutdown().unwrap();
    assert_eq!(collector.spans().len(), 1);
}
