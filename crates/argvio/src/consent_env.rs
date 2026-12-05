//! Environment-based consent signals: `DO_NOT_TRACK` and CI detection.

use crate::consent::ConsentProvider;
use crate::error::Error;
use crate::tier::Tier;

/// Environment variables commonly set to a truthy value by CI systems.
const CI_ENV_VARS: &[&str] = &[
    "CI",
    "CONTINUOUS_INTEGRATION",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "CIRCLECI",
    "TRAVIS",
    "JENKINS_URL",
    "BUILDKITE",
    "TEAMCITY_VERSION",
    "APPVEYOR",
    "TF_BUILD", // Azure Pipelines
    "DRONE",
    "CODEBUILD_BUILD_ID",
    "BITBUCKET_BUILD_NUMBER",
];

/// Reports whether the environment variable `name` is set to anything other
/// than empty, `"false"` or `"0"`.
pub(crate) fn env_truthy(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| !v.is_empty() && v != "false" && v != "0")
}

/// Reports whether the process appears to run inside a CI system, based on
/// common CI-provider environment variables.
pub fn is_ci() -> bool {
    CI_ENV_VARS.iter().any(|n| env_truthy(n))
}

/// Reports whether the `DO_NOT_TRACK` environment variable
/// (<https://do-not-track.dev>) requests that telemetry be disabled. Any value
/// other than empty, `"0"` or `"false"` is a request.
pub fn is_do_not_track_requested() -> bool {
    std::env::var("DO_NOT_TRACK").is_ok_and(|v| !v.is_empty() && v != "0" && v != "false")
}

/// A [`ConsentProvider`] that caps the tier at [`Tier::Anonymous`] when the
/// process appears to run in CI. It resolves `Anonymous` in that case and
/// errors otherwise, so place it ahead of other providers in
/// [`chain_providers`](crate::chain_providers): it wins only when CI is
/// detected and defers to the next provider otherwise.
///
/// CI runs are usually unattended, share no single human's stored consent
/// choice and can run at high volume. Anonymous-tier telemetry (install and
/// build counts) is still allowed, because it carries no identifying fields by
/// construction. Vendors who want CI runs fully silent can disable the client
/// themselves, using [`is_ci`].
///
/// `DO_NOT_TRACK` is handled separately and enforced by the client as a full
/// disable, not a tier cap: it is a standing, cross-tool opt-out a user sets
/// deliberately.
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvConsentProvider;

impl ConsentProvider for EnvConsentProvider {
    fn resolve(&self) -> Result<Tier, Error> {
        if is_ci() {
            Ok(Tier::Anonymous)
        } else {
            Err(Error::NoProviderResolved)
        }
    }
}
