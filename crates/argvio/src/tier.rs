//! The consent tier model.

use std::fmt;

/// The consent tier a CLI user (or their organization) has granted for
/// telemetry collection. It gates which `record_*` methods emit which
/// fields, and is the value sent on the `cli.analytics.tier` attribute,
/// which the ingest server re-validates and enforces as a backstop.
///
/// Tiers are strictly ordered: each tier is a superset of the fields allowed
/// at the tier below it. Compare tiers with `<`, `<=` and so on rather than
/// matching on the discriminant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    /// No persistent or cross-invocation identifiers: command name, exit
    /// code, duration, CLI version, OS/arch and CI environment only.
    #[default]
    Anonymous,
    /// Adds an opaque per-process session ID, an opaque per-install ID, flag
    /// names (never values) and classified error types.
    Basic,
    /// Reserved for fields the server allowlist permits at this level; this
    /// SDK sends nothing extra here beyond [`Tier::Basic`].
    Full,
    /// The explicit opt-in tier: raw error detail (messages, stack traces).
    /// Never the default; a vendor or user must positively select it.
    OptIn,
}

/// The resource attribute key the tier is reported under.
pub const RESOURCE_ATTR_TIER: &str = "cli.analytics.tier";

impl Tier {
    /// The wire value sent on [`RESOURCE_ATTR_TIER`]. These MUST match the
    /// `consent_tiers` names in the server's allowlist exactly.
    pub const fn as_str(self) -> &'static str {
        match self {
            Tier::Anonymous => "anonymous",
            Tier::Basic => "basic",
            Tier::Full => "full",
            Tier::OptIn => "optin_plus",
        }
    }

    /// Parses a wire tier string (as produced by [`Tier::as_str`]).
    /// `"opt-in"`, the wire value used by older SDK versions, is still
    /// accepted. Returns `None` for anything else; callers that default the
    /// result should use [`Tier::Anonymous`] so they fail closed.
    pub fn parse(s: &str) -> Option<Tier> {
        match s {
            "anonymous" => Some(Tier::Anonymous),
            "basic" => Some(Tier::Basic),
            "full" => Some(Tier::Full),
            "optin_plus" | "opt-in" => Some(Tier::OptIn),
            _ => None,
        }
    }

    /// Reports whether this tier permits a field scoped to `required`.
    pub fn allows(self, required: Tier) -> bool {
        self >= required
    }

    /// The tier stored as `t as u8`; anything unknown is [`Tier::Anonymous`].
    pub(crate) fn from_u8(v: u8) -> Tier {
        match v {
            1 => Tier::Basic,
            2 => Tier::Full,
            3 => Tier::OptIn,
            _ => Tier::Anonymous,
        }
    }
}

impl fmt::Display for Tier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering() {
        assert!(Tier::Anonymous < Tier::Basic);
        assert!(Tier::Basic < Tier::Full);
        assert!(Tier::Full < Tier::OptIn);
        assert!(Tier::Full.allows(Tier::Basic));
        assert!(Tier::Full.allows(Tier::Full));
        assert!(!Tier::Full.allows(Tier::OptIn));
    }

    #[test]
    fn string_round_trip() {
        for t in [Tier::Anonymous, Tier::Basic, Tier::Full, Tier::OptIn] {
            assert_eq!(Tier::parse(t.as_str()), Some(t));
        }
        assert_eq!(Tier::OptIn.as_str(), "optin_plus");
    }

    #[test]
    fn legacy_opt_in_still_parses() {
        assert_eq!(Tier::parse("opt-in"), Some(Tier::OptIn));
    }

    #[test]
    fn unknown_fails_closed() {
        assert_eq!(Tier::parse(""), None);
        assert_eq!(Tier::parse("BASIC"), None);
        assert_eq!(Tier::parse("everything"), None);
        assert_eq!(Tier::default(), Tier::Anonymous);
    }
}
