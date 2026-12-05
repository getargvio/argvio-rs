//! CI provider detection.

use opentelemetry::KeyValue;

use crate::consent_env::{env_truthy, is_ci};

/// CI provider name: GitHub Actions.
pub const CI_PROVIDER_GITHUB_ACTIONS: &str = "github_actions";
/// CI provider name: GitLab CI.
pub const CI_PROVIDER_GITLAB_CI: &str = "gitlab_ci";
/// CI provider name: CircleCI.
pub const CI_PROVIDER_CIRCLECI: &str = "circleci";
/// CI provider name: Buildkite.
pub const CI_PROVIDER_BUILDKITE: &str = "buildkite";
/// CI provider name: Jenkins.
pub const CI_PROVIDER_JENKINS: &str = "jenkins";
/// CI provider name: Travis CI.
pub const CI_PROVIDER_TRAVIS: &str = "travis";
/// CI provider name: a CI system that is recognised as CI but not by name.
pub const CI_PROVIDER_UNKNOWN: &str = "unknown";

/// Resource attribute: whether the process runs in CI.
pub const RESOURCE_ATTR_IS_CI: &str = "cli.is_ci";
/// Resource attribute: the CI provider, present only when CI was detected.
pub const RESOURCE_ATTR_CI_PROVIDER: &str = "cli.ci_provider";

/// What is known about the CI environment the process runs in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CiInfo {
    /// The provider name, one of the `CI_PROVIDER_*` constants. Empty when no
    /// CI was detected.
    pub provider: String,
    /// Whether the run is for a pull or merge request.
    pub is_pull_request: bool,
}

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

/// Inspects well-known CI environment variables and reports the provider and
/// whether the run is for a pull request. `None` when no CI environment was
/// detected.
///
/// The provider-specific cases identify what [`is_ci`] alone cannot; the
/// catch-all defers to it. The client calls this itself and attaches the
/// result as resource attributes.
pub fn detect_ci() -> Option<CiInfo> {
    let (provider, pr) = if env_truthy("GITHUB_ACTIONS") {
        let event = var("GITHUB_EVENT_NAME");
        (CI_PROVIDER_GITHUB_ACTIONS, event == "pull_request" || event == "pull_request_target")
    } else if env_truthy("GITLAB_CI") {
        (CI_PROVIDER_GITLAB_CI, !var("CI_MERGE_REQUEST_IID").is_empty())
    } else if env_truthy("CIRCLECI") {
        (CI_PROVIDER_CIRCLECI, !var("CIRCLE_PULL_REQUEST").is_empty())
    } else if env_truthy("BUILDKITE") {
        (CI_PROVIDER_BUILDKITE, is_truthy_pr(&var("BUILDKITE_PULL_REQUEST")))
    } else if env_truthy("JENKINS_URL") {
        (CI_PROVIDER_JENKINS, !var("CHANGE_ID").is_empty())
    } else if env_truthy("TRAVIS") {
        (CI_PROVIDER_TRAVIS, is_truthy_pr(&var("TRAVIS_PULL_REQUEST")))
    } else if is_ci() {
        (CI_PROVIDER_UNKNOWN, false)
    } else {
        return None;
    };
    Some(CiInfo { provider: provider.to_string(), is_pull_request: pr })
}

/// Buildkite and Travis use `"false"` (or unset) to mean "not a PR".
fn is_truthy_pr(v: &str) -> bool {
    !v.is_empty() && v != "false"
}

impl CiInfo {
    /// The resource attributes the client attaches automatically:
    /// `cli.is_ci` always, `cli.ci_provider` only when CI was detected.
    pub(crate) fn resource_attributes(&self) -> Vec<KeyValue> {
        let mut attrs = vec![KeyValue::new(RESOURCE_ATTR_IS_CI, !self.provider.is_empty())];
        if !self.provider.is_empty() {
            attrs.push(KeyValue::new(RESOURCE_ATTR_CI_PROVIDER, self.provider.clone()));
        }
        attrs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_attributes_for_no_ci() {
        let attrs = CiInfo::default().resource_attributes();
        assert_eq!(attrs.len(), 1);
        assert_eq!(attrs[0].key.as_str(), RESOURCE_ATTR_IS_CI);
        assert_eq!(attrs[0].value.as_str(), "false");
    }

    #[test]
    fn resource_attributes_for_provider() {
        let info = CiInfo { provider: CI_PROVIDER_CIRCLECI.into(), is_pull_request: true };
        let attrs = info.resource_attributes();
        assert_eq!(attrs.len(), 2);
        assert_eq!(attrs[1].key.as_str(), RESOURCE_ATTR_CI_PROVIDER);
    }

    #[test]
    fn truthy_pr() {
        assert!(!is_truthy_pr(""));
        assert!(!is_truthy_pr("false"));
        assert!(is_truthy_pr("123"));
    }
}
