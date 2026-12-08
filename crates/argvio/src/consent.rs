//! Consent providers: how the session's [`Tier`] is resolved.

use crate::error::Error;
use crate::safety::guard;
use crate::tier::Tier;

/// Resolves the consent tier that should be used for the current process.
///
/// Implementations are consulted once when the client is built, and again at
/// every heartbeat of a long-running command
/// ([`Client::start_service`](crate::Client::start_service)), where a lower
/// tier than the one in force applies from then on and a higher one is
/// ignored until restart. They must not block indefinitely; the client
/// applies a 2 second timeout when it calls [`resolve`](Self::resolve). A
/// provider that errors, panics or times out makes the client fail closed to
/// [`Tier::Anonymous`].
pub trait ConsentProvider: Send + Sync {
    /// Returns the consent tier to use. An error means the provider could not
    /// determine a tier (for example a missing or corrupt config file); the
    /// client treats that the same as [`Tier::Anonymous`].
    fn resolve(&self) -> Result<Tier, Error>;
}

/// A [`ConsentProvider`] that always returns a fixed tier. Useful for tests,
/// for vendors who resolve consent themselves before building the client, or
/// as the last link of [`chain_providers`].
#[derive(Clone, Copy, Debug, Default)]
pub struct StaticProvider(pub Tier);

impl ConsentProvider for StaticProvider {
    fn resolve(&self) -> Result<Tier, Error> {
        Ok(self.0)
    }
}

/// A [`ConsentProvider`] that always resolves to [`Tier::Anonymous`]: an
/// explicit, self-documenting choice rather than "a provider that happens to
/// return anonymous".
#[derive(Clone, Copy, Debug, Default)]
pub struct DisabledProvider;

impl ConsentProvider for DisabledProvider {
    fn resolve(&self) -> Result<Tier, Error> {
        Ok(Tier::Anonymous)
    }
}

/// Tries each provider in order and returns the first successful result. If
/// all of them fail it returns an error, which the client treats as
/// [`Tier::Anonymous`]. This lets a vendor compose, for example, "env var
/// override, then config file, then anonymous default" without writing that
/// logic themselves.
pub fn chain_providers(providers: Vec<Box<dyn ConsentProvider>>) -> impl ConsentProvider {
    ChainProvider { providers }
}

struct ChainProvider {
    providers: Vec<Box<dyn ConsentProvider>>,
}

impl ConsentProvider for ChainProvider {
    fn resolve(&self) -> Result<Tier, Error> {
        for p in &self.providers {
            // A provider that panics is skipped, never propagated.
            if let Some(Ok(t)) = guard(None, || p.resolve()) {
                return Ok(t);
            }
        }
        Err(Error::NoProviderResolved)
    }
}

impl<F> ConsentProvider for F
where
    F: Fn() -> Result<Tier, Error> + Send + Sync,
{
    fn resolve(&self) -> Result<Tier, Error> {
        self()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Failing;
    impl ConsentProvider for Failing {
        fn resolve(&self) -> Result<Tier, Error> {
            Err(Error::NoConsentFile)
        }
    }

    struct Panicking;
    impl ConsentProvider for Panicking {
        fn resolve(&self) -> Result<Tier, Error> {
            panic!("provider bug")
        }
    }

    #[test]
    fn chain_returns_first_success() {
        let chain = chain_providers(vec![
            Box::new(Failing),
            Box::new(StaticProvider(Tier::Basic)),
            Box::new(StaticProvider(Tier::OptIn)),
        ]);
        assert_eq!(chain.resolve().unwrap(), Tier::Basic);
    }

    #[test]
    fn chain_skips_panicking_providers() {
        let chain = chain_providers(vec![Box::new(Panicking), Box::new(StaticProvider(Tier::Full))]);
        assert_eq!(chain.resolve().unwrap(), Tier::Full);
    }

    #[test]
    fn chain_of_failures_errors() {
        let chain = chain_providers(vec![Box::new(Failing), Box::new(Failing)]);
        assert!(matches!(chain.resolve(), Err(Error::NoProviderResolved)));
        assert!(chain_providers(vec![]).resolve().is_err());
    }

    #[test]
    fn closures_are_providers() {
        let p = || Ok(Tier::Basic);
        assert_eq!(p.resolve().unwrap(), Tier::Basic);
    }
}
