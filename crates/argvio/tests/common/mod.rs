//! A fake OTLP/HTTP collector for end-to-end tests: accepts connections on a
//! local port, records every request and decodes the protobuf bodies.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value, AnyValue, KeyValue};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use opentelemetry_proto::tonic::metrics::v1::Metric;
use opentelemetry_proto::tonic::trace::v1::Span;
use prost::Message;

#[derive(Clone, Debug)]
pub struct Request {
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

pub struct Collector {
    pub addr: String,
    requests: Arc<Mutex<Vec<Request>>>,
    connections: Arc<Mutex<usize>>,
}

impl Collector {
    pub fn start() -> Collector {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(Mutex::new(0));
        let (reqs, conns) = (requests.clone(), connections.clone());
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                *conns.lock().unwrap() += 1;
                let reqs = reqs.clone();
                thread::spawn(move || serve(stream, reqs));
            }
        });
        Collector { addr, requests, connections }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn connection_count(&self) -> usize {
        *self.connections.lock().unwrap()
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    pub fn spans(&self) -> Vec<Span> {
        self.decode("/v1/traces", |b| {
            ExportTraceServiceRequest::decode(b)
                .unwrap()
                .resource_spans
                .into_iter()
                .flat_map(|r| r.scope_spans)
                .flat_map(|s| s.spans)
                .collect::<Vec<_>>()
        })
    }

    pub fn logs(&self) -> Vec<LogRecord> {
        self.decode("/v1/logs", |b| {
            ExportLogsServiceRequest::decode(b)
                .unwrap()
                .resource_logs
                .into_iter()
                .flat_map(|r| r.scope_logs)
                .flat_map(|s| s.log_records)
                .collect::<Vec<_>>()
        })
    }

    pub fn metrics(&self) -> Vec<Metric> {
        self.decode("/v1/metrics", |b| {
            ExportMetricsServiceRequest::decode(b)
                .unwrap()
                .resource_metrics
                .into_iter()
                .flat_map(|r| r.scope_metrics)
                .flat_map(|s| s.metrics)
                .collect::<Vec<_>>()
        })
    }

    /// The resource attributes of the first request to `path`.
    pub fn resource_attrs(&self, path: &str) -> HashMap<String, String> {
        let req = self.requests().into_iter().find(|r| r.path == path).expect("no request");
        let attrs = match path {
            "/v1/logs" => {
                ExportLogsServiceRequest::decode(&req.body[..])
                    .unwrap()
                    .resource_logs
                    .remove(0)
                    .resource
                    .unwrap()
                    .attributes
            }
            "/v1/traces" => {
                ExportTraceServiceRequest::decode(&req.body[..])
                    .unwrap()
                    .resource_spans
                    .remove(0)
                    .resource
                    .unwrap()
                    .attributes
            }
            _ => {
                ExportMetricsServiceRequest::decode(&req.body[..])
                    .unwrap()
                    .resource_metrics
                    .remove(0)
                    .resource
                    .unwrap()
                    .attributes
            }
        };
        attr_map(&attrs)
    }

    fn decode<T>(&self, path: &str, f: impl Fn(&[u8]) -> Vec<T>) -> Vec<T> {
        self.requests().iter().filter(|r| r.path == path).flat_map(|r| f(&r.body)).collect()
    }
}

fn serve(stream: TcpStream, requests: Arc<Mutex<Vec<Request>>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut writer = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
        let mut headers = HashMap::new();
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h).unwrap_or(0) == 0 {
                return;
            }
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.insert(k.trim().to_lowercase(), v.trim().to_string());
            }
        }
        let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut body = vec![0; len];
        if reader.read_exact(&mut body).is_err() {
            return;
        }
        requests.lock().unwrap().push(Request { path, headers, body });
        let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/x-protobuf\r\nContent-Length: 0\r\n\r\n";
        if writer.write_all(resp.as_bytes()).is_err() {
            return;
        }
    }
}

pub fn attr_map(attrs: &[KeyValue]) -> HashMap<String, String> {
    attrs.iter().map(|kv| (kv.key.clone(), any_to_string(kv.value.as_ref()))).collect()
}

pub fn any_to_string(v: Option<&AnyValue>) -> String {
    match v.and_then(|v| v.value.as_ref()) {
        Some(any_value::Value::StringValue(s)) => s.clone(),
        Some(any_value::Value::IntValue(i)) => i.to_string(),
        Some(any_value::Value::BoolValue(b)) => b.to_string(),
        Some(any_value::Value::DoubleValue(d)) => d.to_string(),
        Some(any_value::Value::ArrayValue(a)) => {
            a.values.iter().map(|v| any_to_string(Some(v))).collect::<Vec<_>>().join(",")
        }
        _ => String::new(),
    }
}

pub fn log_named<'a>(logs: &'a [LogRecord], name: &str) -> Vec<&'a LogRecord> {
    logs.iter().filter(|l| l.event_name == name).collect()
}

pub fn has_attr(attrs: &[KeyValue], key: &str) -> bool {
    attrs.iter().any(|kv| kv.key == key)
}
