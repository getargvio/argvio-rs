//! The OTel resource: who the CLI is and where it runs.

use opentelemetry::KeyValue;
use opentelemetry_sdk::Resource;

use crate::ci::CiInfo;

/// Resource attribute: the CLI's own version.
pub const RESOURCE_ATTR_CLI_VERSION: &str = "cli.version";
/// Resource attribute: the operating system, one of `linux`, `darwin`,
/// `windows` or `other`.
pub const RESOURCE_ATTR_OS: &str = "cli.os";
/// Resource attribute: the CPU architecture, one of `amd64`, `arm64`, `386`,
/// `arm` or `other`.
pub const RESOURCE_ATTR_ARCH: &str = "cli.arch";
/// Resource attribute set by [`ClientBuilder::commit`].
///
/// [`ClientBuilder::commit`]: crate::ClientBuilder::commit
pub const RESOURCE_ATTR_VCS_REVISION: &str = "vcs.repository.ref.revision";
/// Resource attribute set by [`ClientBuilder::build_date`].
///
/// [`ClientBuilder::build_date`]: crate::ClientBuilder::build_date
pub const RESOURCE_ATTR_BUILD_DATE: &str = "service.build.date";

/// This SDK's own version, from Cargo.
pub(crate) const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Maps `std::env::consts::OS` onto the server's `cli.os` enum, which uses
/// Go's names (`darwin` for macOS).
pub(crate) fn normalize_os(os: &str) -> &'static str {
    match os {
        "linux" => "linux",
        "macos" => "darwin",
        "windows" => "windows",
        _ => "other",
    }
}

/// Maps `std::env::consts::ARCH` onto the server's `cli.arch` enum.
pub(crate) fn normalize_arch(arch: &str) -> &'static str {
    match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        "arm" => "arm",
        _ => "other",
    }
}

pub(crate) fn build_resource(cli_name: &str, cli_version: &str, ci: &CiInfo, extra: &[(String, String)]) -> Resource {
    let mut attrs = vec![
        KeyValue::new("service.name", cli_name.to_string()),
        KeyValue::new("service.version", cli_version.to_string()),
        KeyValue::new("telemetry.sdk.name", "argvio-rs"),
        KeyValue::new("telemetry.sdk.version", SDK_VERSION),
        KeyValue::new("telemetry.sdk.language", "rust"),
        KeyValue::new(RESOURCE_ATTR_CLI_VERSION, cli_version.to_string()),
        KeyValue::new(RESOURCE_ATTR_OS, normalize_os(std::env::consts::OS)),
        KeyValue::new(RESOURCE_ATTR_ARCH, normalize_arch(std::env::consts::ARCH)),
    ];
    attrs.extend(ci.resource_attributes());
    for (k, v) in extra {
        attrs.push(KeyValue::new(k.clone(), v.clone()));
    }
    // `Resource::builder_empty` keeps the SDK's own environment detectors
    // (OTEL_RESOURCE_ATTRIBUTES, OTEL_SERVICE_NAME) out: a host CLI's OTel
    // setup must not rewrite what this SDK reports about the CLI.
    Resource::builder_empty().with_attributes(attrs).build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_and_arch_use_the_server_enums() {
        assert_eq!(normalize_os("macos"), "darwin");
        assert_eq!(normalize_os("freebsd"), "other");
        assert_eq!(normalize_arch("x86_64"), "amd64");
        assert_eq!(normalize_arch("aarch64"), "arm64");
        assert_eq!(normalize_arch("riscv64"), "other");
    }

    #[test]
    fn resource_carries_the_cli_identity() {
        let r = build_resource("mycli", "1.4.0", &CiInfo::default(), &[("a.b".into(), "c".into())]);
        let get = |k: &str| r.iter().find(|(key, _)| key.as_str() == k).map(|(_, v)| v.to_string());
        assert_eq!(get("service.name").as_deref(), Some("mycli"));
        assert_eq!(get("service.version").as_deref(), Some("1.4.0"));
        assert_eq!(get("cli.version").as_deref(), Some("1.4.0"));
        assert_eq!(get("telemetry.sdk.name").as_deref(), Some("argvio-rs"));
        assert_eq!(get("telemetry.sdk.language").as_deref(), Some("rust"));
        assert_eq!(get("cli.is_ci").as_deref(), Some("false"));
        assert_eq!(get("a.b").as_deref(), Some("c"));
    }
}
