//! The layer against axum and a plain tower service, exporting OTLP/HTTP to a
//! local fake collector whose raw request bodies are searched.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::convert::Infallible;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use argvio::{Client, ClientBuilder, StaticProvider, Tier};
use argvio_tower::OperationLayer;
use axum::body::Body;
use axum::routing::get;
use axum::Router;
use http::{Request, Response, StatusCode};
use tower::{service_fn, Layer, ServiceExt};

type Bodies = Arc<Mutex<Vec<Vec<u8>>>>;

fn collector() -> (String, Bodies) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let bodies: Bodies = Arc::new(Mutex::new(Vec::new()));
    let b = bodies.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let b = b.clone();
            thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut len = 0usize;
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 {
                            return;
                        }
                        let h = h.trim_end().to_lowercase();
                        if h.is_empty() {
                            break;
                        }
                        if let Some(v) = h.strip_prefix("content-length:") {
                            len = v.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0; len];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    b.lock().unwrap().push(body);
                    let _ = writer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                }
            });
        }
    });
    (addr, bodies)
}

fn client(addr: &str) -> Client {
    ClientBuilder::new("key", "srv", "1.0.0")
        .endpoint(format!("http://{addr}"))
        .http_transport()
        .consent_provider(StaticProvider(Tier::Anonymous))
        .build()
}

fn contains(bodies: &Bodies, needle: &str) -> bool {
    bodies.lock().unwrap().iter().any(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
}

fn matched_path(_: &http::Method, _: &http::Uri, ext: &http::Extensions) -> Option<String> {
    ext.get::<axum::extract::MatchedPath>().map(|p| p.as_str().to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn axum_routes_are_named_after_their_template() {
    let (addr, bodies) = collector();
    let client = client(&addr);
    let app = Router::new()
        .route("/users/{id}", get(|| async { "ok" }))
        .route("/boom", get(|| async { StatusCode::INTERNAL_SERVER_ERROR }))
        .layer(OperationLayer::http(client.clone()).route(matched_path));

    for uri in ["/users/42", "/users/7", "/boom", "/nope/123"] {
        let _ = app.clone().oneshot(Request::get(uri).body(Body::empty()).unwrap()).await.unwrap();
    }
    let c = client.clone();
    tokio::task::spawn_blocking(move || c.shutdown().unwrap()).await.unwrap();

    assert!(contains(&bodies, "cli.operation.duration"));
    assert!(contains(&bodies, "GET /users/{id}"));
    assert!(contains(&bodies, "GET /boom") && contains(&bodies, "server_error"));
    assert!(!contains(&bodies, "/users/42") && !contains(&bodies, "/nope/123"), "never a concrete path");
}

#[cfg(feature = "axum")]
#[tokio::test(flavor = "multi_thread")]
async fn the_axum_feature_reads_matched_path_by_default() {
    let (addr, bodies) = collector();
    let client = client(&addr);
    let app = Router::new().route("/items/{id}", get(|| async { "ok" })).layer(OperationLayer::http(client.clone()));
    let _ = app.oneshot(Request::get("/items/1").body(Body::empty()).unwrap()).await.unwrap();
    let c = client.clone();
    tokio::task::spawn_blocking(move || c.shutdown().unwrap()).await.unwrap();
    assert!(contains(&bodies, "GET /items/{id}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn grpc_calls_take_their_outcome_from_grpc_status() {
    let (addr, bodies) = collector();
    let client = client(&addr);
    let svc = OperationLayer::grpc(client.clone()).layer(service_fn(|req: Request<()>| async move {
        let mut resp = Response::new(());
        if req.uri().path().ends_with("/Missing") {
            resp.headers_mut().insert("grpc-status", "5".parse().unwrap()); // NOT_FOUND
        }
        Ok::<_, Infallible>(resp)
    }));
    for path in ["/pkg.Users/Get", "/pkg.Users/Missing"] {
        let _ = svc.clone().oneshot(Request::post(path).body(()).unwrap()).await.unwrap();
    }
    let c = client.clone();
    tokio::task::spawn_blocking(move || c.shutdown().unwrap()).await.unwrap();
    assert!(contains(&bodies, "/pkg.Users/Get") && contains(&bodies, "/pkg.Users/Missing"));
    assert!(contains(&bodies, "client_error") && contains(&bodies, "grpc"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_call_is_canceled_and_unrouted_requests_are_unmatched() {
    let (addr, bodies) = collector();
    let client = client(&addr);
    let mut svc = OperationLayer::http(client.clone()).layer(service_fn(|_req: Request<()>| async {
        std::future::pending::<()>().await;
        Ok::<_, Infallible>(Response::new(()))
    }));
    let fut = tower::Service::call(&mut svc, Request::get("/slow").body(()).unwrap());
    drop(fut);
    let c = client.clone();
    tokio::task::spawn_blocking(move || c.shutdown().unwrap()).await.unwrap();
    assert!(contains(&bodies, "unmatched") && contains(&bodies, "canceled"));
}
