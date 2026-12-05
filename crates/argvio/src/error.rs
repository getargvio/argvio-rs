//! Error type for the few fallible operations in this crate.

use std::fmt;

/// An error from the SDK. None of these ever reach a host CLI through a
/// `record_*` call: they come from construction ([`ClientBuilder::try_build`]),
/// consent providers and flushing.
///
/// [`ClientBuilder::try_build`]: crate::ClientBuilder::try_build
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Error {
    /// No collector endpoint was configured.
    NoEndpoint,
    /// An internal panic was caught and contained.
    RecoveredPanic,
    /// No consent provider in a chain resolved a tier.
    NoProviderResolved,
    /// No consent file path could be resolved.
    NoConsentFile,
    /// The consent file holds a tier value this SDK doesn't know.
    UnknownTierValue,
    /// A consent provider took too long to resolve.
    ConsentTimeout,
    /// An OTLP exporter could not be built.
    Exporter(String),
    /// Flushing or shutting down an exporter failed.
    Export(String),
    /// Reading or writing a file failed.
    Io(std::sync::Arc<std::io::Error>),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoEndpoint => f.write_str(
                "argvio: no endpoint configured; call ClientBuilder::endpoint or set OTEL_EXPORTER_OTLP_ENDPOINT",
            ),
            Error::RecoveredPanic => f.write_str("argvio: recovered from internal panic"),
            Error::NoProviderResolved => f.write_str("argvio: no consent provider resolved a tier"),
            Error::NoConsentFile => f.write_str("argvio: no consent config file path resolved"),
            Error::UnknownTierValue => f.write_str("argvio: unknown tier value in consent config"),
            Error::ConsentTimeout => f.write_str("argvio: consent provider timed out"),
            Error::Exporter(e) => write!(f, "argvio: exporter: {e}"),
            Error::Export(e) => write!(f, "argvio: export: {e}"),
            Error::Io(e) => write!(f, "argvio: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e.as_ref()),
            _ => None,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(std::sync::Arc::new(e))
    }
}
