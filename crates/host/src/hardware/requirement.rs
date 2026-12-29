//! Admission of an opened provider. A bridge may prove an API request
//! without readback from the encoder that actually owns the session.

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Requirement {
    Optional,
    Api,
    Session,
}

impl Requirement {
    pub(super) fn allows_fallback(self) -> bool {
        self == Self::Optional
    }

    pub(super) fn check(self, uses_api: bool, on_hardware: bool) -> Result<&'static str, &'static str> {
        match self {
            Self::Optional => Ok(""),
            _ if !uses_api => Err("provider did not confirm a hardware API"),
            Self::Api => Ok(", hardware API required by operator"),
            Self::Session if !on_hardware => Err("physical hardware session unconfirmed by the encoder"),
            Self::Session => Ok(", hardware session required by operator"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Requirement::{Api, Optional, Session};

    #[test]
    fn api_only_evidence_never_satisfies_a_forced_session() {
        assert!(Api.check(true, false).is_ok());
        assert!(Session.check(true, false).is_err());
        assert!(Session.check(true, true).is_ok());
        for strict in [Api, Session] {
            assert!(strict.check(false, false).is_err());
            assert!(strict.check(false, true).is_err());
            assert!(!strict.allows_fallback());
        }
        assert!(Optional.check(false, false).is_ok());
        assert!(Optional.allows_fallback());
    }
}
