//! Rough per-call cost of the `record_*` hot path. Ignored by default; run with
//! `cargo test -p argvio --release --test bench -- --ignored --nocapture`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Instant;

use argvio::*;

fn per_call(name: &str, n: u32, mut f: impl FnMut()) {
    for _ in 0..1000 {
        f();
    }
    let start = Instant::now();
    for _ in 0..n {
        f();
    }
    println!("{name:<44} {:>8.0} ns/call", start.elapsed().as_nanos() as f64 / f64::from(n));
}

#[test]
#[ignore = "benchmark: run explicitly in release mode"]
fn record_call_cost() {
    let disabled = Client::disabled();
    per_call("disabled: record_command_invocation", 1_000_000, || {
        disabled.record_command_invocation("mycli deploy push", &[]);
    });
    per_call("disabled: record_counter", 1_000_000, || disabled.record_counter("openapi.scheme", 1));

    // Enabled, pointing nowhere: measures the synchronous part only; the
    // export happens on background threads.
    let client = ClientBuilder::new("k", "mycli", "1.0.0")
        .endpoint("http://127.0.0.1:1")
        .http_transport()
        .queue_size(1 << 20)
        .consent_provider(StaticProvider(Tier::Basic))
        .without_install_id()
        .build();
    let flags = vec!["force".to_string()];
    per_call("enabled/basic: record_command_invocation", 100_000, || {
        client.record_command_invocation("mycli deploy push", &flags);
    });
    per_call("enabled/basic: record_counter", 1_000_000, || client.record_counter("openapi.scheme", 1));
    let vulns = client.counter("vulns.found", MetricOptions::new().dims(["severity", "check"]));
    per_call("enabled/basic: counter handle .add (2 dims)", 1_000_000, || vulns.add(1, &["high", "bola"]));
    let _ = client.shutdown_with_timeout(std::time::Duration::from_millis(200));
}
