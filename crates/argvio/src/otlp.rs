//! OTLP exporter construction, over gRPC (default) or OTLP/HTTP.

use std::collections::HashMap;
use std::time::Duration;

use opentelemetry_otlp::tonic_types::metadata::MetadataMap;
use opentelemetry_otlp::{
    LogExporter, MetricExporter, SpanExporter, WithExportConfig, WithHttpConfig, WithTonicConfig,
};
use opentelemetry_sdk::metrics::Temporality;

use crate::error::Error;

/// What the exporters need to know, taken from the builder.
pub(crate) struct ExporterConfig {
    pub(crate) endpoint: String,
    pub(crate) auth_header: String,
    pub(crate) api_key: String,
    pub(crate) use_http: bool,
    pub(crate) insecure: bool,
    pub(crate) timeout: Duration,
}

/// The three signal exporters.
pub(crate) struct Exporters {
    pub(crate) trace: SpanExporter,
    pub(crate) metric: MetricExporter,
    pub(crate) log: LogExporter,
}

/// Reports whether `endpoint` is a URL with an `http` or `https` scheme and a
/// host, as opposed to a bare `host:port`.
pub(crate) fn has_scheme(endpoint: &str) -> bool {
    ["http://", "https://"].iter().any(|p| endpoint.len() > p.len() && endpoint[..p.len()].eq_ignore_ascii_case(p))
}

/// The endpoint a gRPC exporter dials: a URL as given, or `host:port` with a
/// scheme chosen by `insecure`.
pub(crate) fn grpc_endpoint(cfg: &ExporterConfig) -> String {
    if has_scheme(&cfg.endpoint) {
        cfg.endpoint.clone()
    } else {
        let scheme = if cfg.insecure { "http" } else { "https" };
        format!("{scheme}://{}", cfg.endpoint)
    }
}

/// The URL an OTLP/HTTP exporter posts `signal_path` (such as `/v1/traces`)
/// to: a URL is a base URL with the path appended, a bare `host:port` gets a
/// scheme chosen by `insecure`.
pub(crate) fn http_endpoint(cfg: &ExporterConfig, signal_path: &str) -> String {
    let base = if has_scheme(&cfg.endpoint) {
        cfg.endpoint.trim_end_matches('/').to_string()
    } else {
        let scheme = if cfg.insecure { "http" } else { "https" };
        format!("{scheme}://{}", cfg.endpoint.trim_end_matches('/'))
    };
    format!("{base}{signal_path}")
}

fn exporter_err(signal: &str, e: impl std::fmt::Display) -> Error {
    Error::Exporter(format!("{signal} exporter: {e}"))
}

fn grpc_metadata(cfg: &ExporterConfig) -> Result<MetadataMap, Error> {
    let name = http::HeaderName::from_bytes(cfg.auth_header.to_ascii_lowercase().as_bytes())
        .map_err(|e| Error::Exporter(format!("invalid auth header name: {e}")))?;
    let value = http::HeaderValue::from_str(&cfg.api_key)
        .map_err(|_| Error::Exporter("api key is not a valid header value".to_string()))?;
    let mut headers = http::HeaderMap::new();
    headers.insert(name, value);
    Ok(MetadataMap::from_headers(headers))
}

fn http_headers(cfg: &ExporterConfig) -> HashMap<String, String> {
    HashMap::from([(cfg.auth_header.clone(), cfg.api_key.clone())])
}

/// Builds the three exporters. For gRPC this must run with a Tokio runtime
/// entered, which tonic needs to create its channel.
pub(crate) fn build_exporters(cfg: &ExporterConfig) -> Result<Exporters, Error> {
    if cfg.use_http {
        let trace = SpanExporter::builder()
            .with_http()
            .with_endpoint(http_endpoint(cfg, "/v1/traces"))
            .with_timeout(cfg.timeout)
            .with_headers(http_headers(cfg))
            .build()
            .map_err(|e| exporter_err("trace", e))?;
        // Deltas: the server sums data points and rejects cli.counter,
        // cli.measure and cli.value sent cumulative, since a process that
        // exports more than once (a long-running one exports every period)
        // would otherwise be counted again at each export.
        let metric = MetricExporter::builder()
            .with_temporality(Temporality::Delta)
            .with_http()
            .with_endpoint(http_endpoint(cfg, "/v1/metrics"))
            .with_timeout(cfg.timeout)
            .with_headers(http_headers(cfg))
            .build()
            .map_err(|e| exporter_err("metric", e))?;
        let log = LogExporter::builder()
            .with_http()
            .with_endpoint(http_endpoint(cfg, "/v1/logs"))
            .with_timeout(cfg.timeout)
            .with_headers(http_headers(cfg))
            .build()
            .map_err(|e| exporter_err("log", e))?;
        return Ok(Exporters { trace, metric, log });
    }

    let endpoint = grpc_endpoint(cfg);
    let trace = SpanExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint.clone())
        .with_timeout(cfg.timeout)
        .with_metadata(grpc_metadata(cfg)?)
        .build()
        .map_err(|e| exporter_err("trace", e))?;
    let metric = MetricExporter::builder()
        .with_temporality(Temporality::Delta)
        .with_tonic()
        .with_endpoint(endpoint.clone())
        .with_timeout(cfg.timeout)
        .with_metadata(grpc_metadata(cfg)?)
        .build()
        .map_err(|e| exporter_err("metric", e))?;
    let log = LogExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint)
        .with_timeout(cfg.timeout)
        .with_metadata(grpc_metadata(cfg)?)
        .build()
        .map_err(|e| exporter_err("log", e))?;
    Ok(Exporters { trace, metric, log })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(endpoint: &str, insecure: bool) -> ExporterConfig {
        ExporterConfig {
            endpoint: endpoint.into(),
            auth_header: "x-argvio-api-key".into(),
            api_key: "k".into(),
            use_http: false,
            insecure,
            timeout: Duration::from_secs(1),
        }
    }

    #[test]
    fn scheme_detection() {
        assert!(has_scheme("http://localhost:4317"));
        assert!(has_scheme("HTTPS://collector.example.com"));
        assert!(!has_scheme("localhost:4317"));
        assert!(!has_scheme("http://"));
        assert!(!has_scheme("ftp://x"));
    }

    #[test]
    fn grpc_endpoints() {
        assert_eq!(grpc_endpoint(&cfg("collector:4317", false)), "https://collector:4317");
        assert_eq!(grpc_endpoint(&cfg("localhost:4317", true)), "http://localhost:4317");
        assert_eq!(grpc_endpoint(&cfg("http://localhost:4317", false)), "http://localhost:4317");
        assert_eq!(grpc_endpoint(&cfg("https://c.example.com:4317", true)), "https://c.example.com:4317");
    }

    #[test]
    fn http_endpoints_append_the_signal_path() {
        assert_eq!(http_endpoint(&cfg("collector:4318", false), "/v1/traces"), "https://collector:4318/v1/traces");
        assert_eq!(http_endpoint(&cfg("localhost:4318", true), "/v1/logs"), "http://localhost:4318/v1/logs");
        assert_eq!(
            http_endpoint(&cfg("https://c.example.com/", false), "/v1/metrics"),
            "https://c.example.com/v1/metrics"
        );
    }

    #[test]
    fn invalid_api_key_is_an_error_not_a_panic() {
        let mut c = cfg("localhost:4317", true);
        c.api_key = "bad\nkey".into();
        assert!(grpc_metadata(&c).is_err());
        c.api_key = "ok".into();
        c.auth_header = "bad header".into();
        assert!(grpc_metadata(&c).is_err());
    }
}
