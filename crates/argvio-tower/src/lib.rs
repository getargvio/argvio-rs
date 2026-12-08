//! A [`tower`](https://docs.rs/tower) layer that records the requests a
//! long-running server handles as argvio operations
//! ([`Client::record_operation`]): one histogram per operation and outcome,
//! never one record per request. It works with anything built on tower,
//! axum and tonic included.
//!
//! ```ignore
//! // axum (feature "axum"): named after the matched route, "GET /users/{id}".
//! let app = Router::new()
//!     .route("/users/{id}", get(user))
//!     .layer(OperationLayer::http(client.clone()));
//!
//! // tonic: named after the method, "/pkg.Users/Get".
//! Server::builder().layer(OperationLayer::grpc(client.clone())).add_service(svc);
//! ```
//!
//! The operation name is always a template, never a concrete path: an HTTP
//! request is named after the route it matched, and one that matched none
//! (or whose route is unknown) is recorded as `unmatched`. A call is timed
//! until the inner service returns its response, not while the body
//! streams, and a call whose future is dropped first (the client went away)
//! is recorded as canceled.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;

use argvio::{Client, OperationKind, Outcome, OPERATION_UNMATCHED};
use http::{Extensions, Method, Request, Response, Uri};
use tower_layer::Layer;
use tower_service::Service;

/// Finds the route template a request matched, from its method, URI and
/// extensions; `None` when no route matched.
pub type RouteFn = Arc<dyn Fn(&Method, &Uri, &Extensions) -> Option<String> + Send + Sync>;

#[derive(Clone)]
enum Naming {
    /// "METHOD " + the route a [`RouteFn`] finds.
    Http(RouteFn),
    /// The request path, which gRPC sets to "/package.Service/Method".
    Grpc,
}

/// Records every request through the wrapped service as an operation. Build
/// it with [`http`](Self::http) or [`grpc`](Self::grpc).
#[derive(Clone)]
pub struct OperationLayer {
    client: Client,
    naming: Naming,
}

impl std::fmt::Debug for OperationLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperationLayer").finish_non_exhaustive()
    }
}

impl OperationLayer {
    /// HTTP requests, recorded as `OperationKind::Http`, named after the
    /// route they matched with the method in front. With the `axum` feature
    /// the route is axum's `MatchedPath`, which is set for middleware added
    /// with `Router::layer` (after routing); otherwise, or for another router,
    /// set [`route`](Self::route). The status gives the outcome: 5xx a server
    /// error, 4xx a client error.
    pub fn http(client: Client) -> OperationLayer {
        OperationLayer { client, naming: Naming::Http(Arc::new(default_route)) }
    }

    /// gRPC calls, recorded as `OperationKind::Grpc`, named after the full
    /// method (`"/package.Service/Method"`). The outcome comes from the
    /// `grpc-status` header of the response, which a failed call carries
    /// (a trailers-only response); a response without it is a success.
    pub fn grpc(client: Client) -> OperationLayer {
        OperationLayer { client, naming: Naming::Grpc }
    }

    /// Sets how an HTTP request's route template is found, for a router
    /// other than axum. Return `None` when no route matched.
    pub fn route(mut self, f: impl Fn(&Method, &Uri, &Extensions) -> Option<String> + Send + Sync + 'static) -> Self {
        self.naming = Naming::Http(Arc::new(f));
        self
    }
}

#[cfg(feature = "axum")]
fn default_route(_: &Method, _: &Uri, ext: &Extensions) -> Option<String> {
    ext.get::<axum::extract::MatchedPath>().map(|p| p.as_str().to_string())
}

#[cfg(not(feature = "axum"))]
fn default_route(_: &Method, _: &Uri, _: &Extensions) -> Option<String> {
    None
}

impl<S> Layer<S> for OperationLayer {
    type Service = OperationService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        OperationService { inner, client: self.client.clone(), naming: self.naming.clone() }
    }
}

/// The service [`OperationLayer`] wraps around another.
#[derive(Clone)]
pub struct OperationService<S> {
    inner: S,
    client: Client,
    naming: Naming,
}

impl<S> std::fmt::Debug for OperationService<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperationService").finish_non_exhaustive()
    }
}

/// Records the operation once: with the outcome when the call completes, or
/// as canceled when its future is dropped first (the client went away).
struct Recorder {
    client: Client,
    name: String,
    kind: OperationKind,
    start: Instant,
    done: bool,
}

impl Recorder {
    fn finish(&mut self, outcome: Outcome) {
        if !self.done {
            self.done = true;
            self.client.record_operation(&self.name, self.kind, outcome, self.start.elapsed());
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.finish(Outcome::Canceled);
    }
}

fn grpc_outcome<B>(resp: &Response<B>) -> Outcome {
    resp.headers()
        .get("grpc-status")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i32>().ok())
        .map_or(Outcome::Ok, Outcome::for_grpc_status)
}

impl<S, ReqB, ResB> Service<Request<ReqB>> for OperationService<S>
where
    S: Service<Request<ReqB>, Response = Response<ResB>>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<ReqB>) -> Self::Future {
        let (name, kind, grpc) = match &self.naming {
            Naming::Grpc => (req.uri().path().to_string(), OperationKind::Grpc, true),
            Naming::Http(route) => {
                let name = match route(req.method(), req.uri(), req.extensions()) {
                    Some(r) if !r.trim().is_empty() => format!("{} {}", req.method(), r.trim()),
                    _ => OPERATION_UNMATCHED.to_string(),
                };
                (name, OperationKind::Http, false)
            }
        };
        let mut recorder = Recorder { client: self.client.clone(), name, kind, start: Instant::now(), done: false };
        if self.client.is_disabled() {
            recorder.done = true;
        }
        let fut = self.inner.call(req);
        Box::pin(async move {
            let result = fut.await;
            let outcome = match &result {
                Ok(resp) if grpc => grpc_outcome(resp),
                Ok(resp) => Outcome::for_http_status(resp.status().as_u16()),
                Err(_) => Outcome::ServerError,
            };
            recorder.finish(outcome);
            result
        })
    }
}
