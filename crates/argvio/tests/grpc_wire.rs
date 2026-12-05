//! End-to-end over gRPC, the default transport: a real client exporting to an
//! in-process tonic server, asserting the API key metadata and the payloads.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use argvio::*;
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_server::{LogsService, LogsServiceServer};
use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsServiceRequest, ExportLogsServiceResponse};
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_server::{
    MetricsService, MetricsServiceServer,
};
use opentelemetry_proto::tonic::collector::metrics::v1::{ExportMetricsServiceRequest, ExportMetricsServiceResponse};
use opentelemetry_proto::tonic::collector::trace::v1::trace_service_server::{TraceService, TraceServiceServer};
use opentelemetry_proto::tonic::collector::trace::v1::{ExportTraceServiceRequest, ExportTraceServiceResponse};
use tonic::{Request, Response, Status};

#[derive(Clone, Default)]
struct Received {
    keys: Arc<Mutex<Vec<String>>>,
    spans: Arc<Mutex<Vec<String>>>,
    events: Arc<Mutex<Vec<String>>>,
    metrics: Arc<Mutex<Vec<String>>>,
}

impl Received {
    fn note_key<T>(&self, req: &Request<T>) {
        if let Some(k) = req.metadata().get("x-argvio-api-key") {
            self.keys.lock().unwrap().push(k.to_str().unwrap().to_string());
        }
    }
}

#[tonic::async_trait]
impl TraceService for Received {
    async fn export(
        &self,
        req: Request<ExportTraceServiceRequest>,
    ) -> Result<Response<ExportTraceServiceResponse>, Status> {
        self.note_key(&req);
        for rs in req.into_inner().resource_spans {
            for ss in rs.scope_spans {
                self.spans.lock().unwrap().extend(ss.spans.into_iter().map(|s| s.name));
            }
        }
        Ok(Response::new(ExportTraceServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl LogsService for Received {
    async fn export(
        &self,
        req: Request<ExportLogsServiceRequest>,
    ) -> Result<Response<ExportLogsServiceResponse>, Status> {
        self.note_key(&req);
        for rl in req.into_inner().resource_logs {
            for sl in rl.scope_logs {
                self.events.lock().unwrap().extend(sl.log_records.into_iter().map(|l| l.event_name));
            }
        }
        Ok(Response::new(ExportLogsServiceResponse::default()))
    }
}

#[tonic::async_trait]
impl MetricsService for Received {
    async fn export(
        &self,
        req: Request<ExportMetricsServiceRequest>,
    ) -> Result<Response<ExportMetricsServiceResponse>, Status> {
        self.note_key(&req);
        for rm in req.into_inner().resource_metrics {
            for sm in rm.scope_metrics {
                self.metrics.lock().unwrap().extend(sm.metrics.into_iter().map(|m| m.name));
            }
        }
        Ok(Response::new(ExportMetricsServiceResponse::default()))
    }
}

fn start_server(received: Received) -> (String, tokio::runtime::Runtime) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    rt.spawn(async move {
        let incoming = tonic::transport::server::TcpIncoming::from(listener);
        tonic::transport::Server::builder()
            .add_service(TraceServiceServer::new(received.clone()))
            .add_service(LogsServiceServer::new(received.clone()))
            .add_service(MetricsServiceServer::new(received))
            .serve_with_incoming(incoming)
            .await
            .unwrap();
    });
    (addr, rt)
}

fn run(endpoint_for: impl Fn(&str) -> String, insecure: bool) -> Received {
    let received = Received::default();
    let (addr, _server) = start_server(received.clone());
    let mut b = ClientBuilder::new("grpc-secret", "mycli", "2.0.0")
        .endpoint(endpoint_for(&addr))
        .consent_provider(StaticProvider(Tier::Anonymous))
        .without_install_id();
    if insecure {
        b = b.insecure();
    }
    let client = b.try_build().expect("builds");
    client.record_session_start();
    client.record_command(CommandResult { path: "mycli deploy".into(), exit_code: 0, ..CommandResult::default() });
    client.record_counter("openapi.scheme", 1);
    client.shutdown().expect("shutdown flushes over gRPC");
    received
}

fn assert_everything_arrived(r: &Received) {
    assert!(r.spans.lock().unwrap().contains(&"cli.command.deploy".to_string()), "spans: {:?}", r.spans);
    assert!(r.events.lock().unwrap().contains(&"cli.session.started".to_string()), "events: {:?}", r.events);
    assert!(r.metrics.lock().unwrap().contains(&METRIC_COUNTER.to_string()), "metrics: {:?}", r.metrics);
    let keys = r.keys.lock().unwrap();
    assert!(!keys.is_empty() && keys.iter().all(|k| k == "grpc-secret"));
}

#[test]
fn exports_over_grpc_with_a_bare_endpoint_and_insecure() {
    assert_everything_arrived(&run(|addr| addr.to_string(), true));
}

#[test]
fn exports_over_grpc_with_an_http_url() {
    assert_everything_arrived(&run(|addr| format!("http://{addr}"), false));
}

#[test]
fn building_inside_a_tokio_runtime_works_and_dropping_there_does_not_panic() {
    let received = Received::default();
    let (addr, _server) = start_server(received.clone());
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let client = ClientBuilder::new("grpc-secret", "mycli", "2.0.0").endpoint(format!("http://{addr}")).build();
        client.record_command(CommandResult { path: "mycli deploy".into(), ..CommandResult::default() });
        let c = client.clone();
        tokio::task::spawn_blocking(move || c.shutdown()).await.unwrap().unwrap();
        drop(client); // must not panic: the client's own runtime is shut down in the background
    });
    assert!(received.spans.lock().unwrap().contains(&"cli.command.deploy".to_string()));
}
