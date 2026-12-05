//! Failure modes a host CLI must never feel: an unreachable collector, a
//! blackhole that accepts and never answers, and TLS endpoints.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::TcpListener;
use std::time::{Duration, Instant};

use argvio::*;

fn record_a_bit(client: &Client) {
    let start = Instant::now();
    client.record_session_start();
    client.record_command_invocation("mycli x", &[]);
    client.record_command(CommandResult { path: "mycli x".into(), ..CommandResult::default() });
    client.record_counter("a.b", 1);
    assert!(start.elapsed() < Duration::from_millis(250), "record calls must not touch the network");
}

fn check_bounded(builder: ClientBuilder) {
    let client = builder.shutdown_timeout(Duration::from_secs(2)).export_timeout(Duration::from_secs(1)).build();
    assert!(client.init_error().is_none(), "{:?}", client.init_error());
    record_a_bit(&client);
    let start = Instant::now();
    let _ = client.shutdown();
    assert!(start.elapsed() < Duration::from_secs(6), "shutdown took {:?}", start.elapsed());
}

#[test]
fn unreachable_collector_over_grpc_never_hangs_the_host() {
    check_bounded(ClientBuilder::new("k", "mycli", "1.0.0").endpoint("http://127.0.0.1:1"));
}

#[test]
fn unreachable_collector_over_http_never_hangs_the_host() {
    check_bounded(ClientBuilder::new("k", "mycli", "1.0.0").endpoint("http://127.0.0.1:1").http_transport());
}

#[test]
fn a_collector_that_never_answers_is_bounded_by_the_timeouts() {
    // Accepts connections and then says nothing.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for s in listener.incoming().flatten() {
            held.push(s);
        }
    });
    check_bounded(ClientBuilder::new("k", "mycli", "1.0.0").endpoint(format!("http://{addr}")).http_transport());
    check_bounded(ClientBuilder::new("k", "mycli", "1.0.0").endpoint(format!("http://{addr}")));
}

#[test]
fn tls_endpoints_build_over_both_transports() {
    for http in [false, true] {
        let mut b = ClientBuilder::new("k", "mycli", "1.0.0").endpoint("https://collector.example.invalid:4317");
        if http {
            b = b.http_transport();
        }
        let client = b.try_build().unwrap_or_else(|e| panic!("https endpoint (http={http}) must build: {e}"));
        assert!(!client.is_disabled());
        let _ = client.shutdown_with_timeout(Duration::from_millis(200));
    }
}

#[test]
fn a_bad_api_key_degrades_to_a_noop_instead_of_panicking() {
    let client = ClientBuilder::new("bad\nkey", "mycli", "1.0.0").endpoint("http://127.0.0.1:1").build();
    assert!(client.is_disabled());
    assert!(matches!(client.init_error(), Some(Error::Exporter(_))));
    record_a_bit(&client);
    client.shutdown().unwrap();
}

#[test]
fn every_method_survives_a_panicking_vendor_callback_and_provider() {
    struct Boom;
    impl ConsentProvider for Boom {
        fn resolve(&self) -> Result<Tier, Error> {
            panic!("provider bug")
        }
    }
    let client = ClientBuilder::new("k", "mycli", "1.0.0")
        .endpoint("http://127.0.0.1:1")
        .consent_provider(Boom)
        .default_tier(Tier::Basic)
        .config_customized_count_fn(|| panic!("config bug"))
        .auth_state_fn(|| panic!("auth bug"))
        .without_install_id()
        .build();
    assert_eq!(client.tier(), Tier::Basic, "a panicking provider falls back to the default tier");
    client.record_session_start();
    let _ = client.shutdown_with_timeout(Duration::from_millis(300));
}
