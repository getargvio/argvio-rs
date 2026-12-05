//! Session facts only the vendor's own CLI knows.
//!
//! The types are the privacy control: the count is an integer and the auth
//! state one of a fixed set, so there is no way to pass a key name, a value, a
//! user name or a token through them.

use std::panic::{catch_unwind, AssertUnwindSafe};

use opentelemetry::KeyValue;

use crate::client::Core;
use crate::taxonomy::{ATTR_AUTH_STATE, ATTR_CONFIG_CUSTOMIZED_COUNT};

/// The upper bound a reported config count is clamped to.
pub const MAX_CONFIG_CUSTOMIZED_COUNT: i64 = 1000;

/// Whether the CLI's user is signed in to the vendor's own service, as the
/// vendor's CLI determines it. A fixed vocabulary matching the server's
/// allowlist for `cli.auth.state`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthState {
    /// The user is signed in.
    Authenticated,
    /// The user is not signed in.
    Anonymous,
    /// The CLI can't tell.
    Unknown,
}

impl AuthState {
    /// The wire value.
    pub const fn as_str(self) -> &'static str {
        match self {
            AuthState::Authenticated => "authenticated",
            AuthState::Anonymous => "anonymous",
            AuthState::Unknown => "unknown",
        }
    }
}

/// A lazily evaluated config-customized count.
pub(crate) type CountFn = Box<dyn Fn() -> i64 + Send + Sync>;
/// A lazily evaluated auth state.
pub(crate) type AuthFn = Box<dyn Fn() -> AuthState + Send + Sync>;

/// Limits a reported count to `[0, MAX_CONFIG_CUSTOMIZED_COUNT]`.
pub(crate) fn clamp_config_count(n: i64) -> i64 {
    n.clamp(0, MAX_CONFIG_CUSTOMIZED_COUNT)
}

/// Runs a vendor callback, `None` if it panicked: telemetry must never break
/// the host CLI.
fn call_safely<T>(f: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(f)).ok()
}

impl Core {
    /// Evaluates the vendor callbacks for the session start event. A callback
    /// that panics leaves its attribute out. Call only at `Tier::Basic` and
    /// above.
    pub(crate) fn vendor_session_attrs(&self) -> Vec<KeyValue> {
        let mut attrs = Vec::new();
        if let Some(f) = &self.config_count {
            if let Some(n) = call_safely(f) {
                attrs.push(KeyValue::new(ATTR_CONFIG_CUSTOMIZED_COUNT, clamp_config_count(n)));
            }
        }
        if let Some(f) = &self.auth_state {
            if let Some(s) = call_safely(f) {
                attrs.push(KeyValue::new(ATTR_AUTH_STATE, s.as_str()));
            }
        }
        attrs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps() {
        assert_eq!(clamp_config_count(-5), 0);
        assert_eq!(clamp_config_count(7), 7);
        assert_eq!(clamp_config_count(1_000_000), MAX_CONFIG_CUSTOMIZED_COUNT);
    }

    #[test]
    fn auth_state_wire_values() {
        assert_eq!(AuthState::Authenticated.as_str(), "authenticated");
        assert_eq!(AuthState::Anonymous.as_str(), "anonymous");
        assert_eq!(AuthState::Unknown.as_str(), "unknown");
    }

    #[test]
    fn panicking_callback_is_contained() {
        assert!(call_safely(|| -> i64 { panic!("vendor bug") }).is_none());
        assert_eq!(call_safely(|| 3), Some(3));
    }
}
