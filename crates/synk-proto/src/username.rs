//! Usernames: the one normalisation used by the app, the engine, and the server.
//!
//! SPEC §5: unique, case-insensitive, 3–24 characters of `a-z 0-9 . _`.
//! Input is normalised once here: one leading `@` is dropped and ASCII letters are
//! lowercased. Anything else outside the alphabet (including non-ASCII) is rejected
//! rather than folded, so look-alike characters cannot produce a second spelling.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Minimum length in characters.
pub const USERNAME_MIN: usize = 3;
/// Maximum length in characters.
pub const USERNAME_MAX: usize = 24;

/// Why a username was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UsernameError {
    /// Fewer than 3 or more than 24 characters after normalisation.
    #[error("a username has 3 to 24 characters")]
    Length,
    /// A character outside `a-z 0-9 . _`.
    #[error("a username uses only a-z, 0-9, dot, and underscore")]
    Character,
}

/// A normalised username (lowercase, validated). Compare and store this form only.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Username(String);

impl Username {
    /// Normalises and validates user input such as `"@Sam.R"` → `"sam.r"`.
    pub fn parse(input: &str) -> Result<Self, UsernameError> {
        let trimmed = input.strip_prefix('@').unwrap_or(input);
        let lowered = trimmed.to_ascii_lowercase();
        let len = lowered.chars().count();
        if !(USERNAME_MIN..=USERNAME_MAX).contains(&len) {
            return Err(UsernameError::Length);
        }
        if !lowered
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'_')
        {
            return Err(UsernameError::Character);
        }
        Ok(Self(lowered))
    }

    /// The normalised form, without `@`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Username {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// Usernames are logged only at debug level (synk-server skill); Debug shows the value
// so that call sites decide the level, not this type.
impl fmt::Debug for Username {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Username({})", self.0)
    }
}

impl Serialize for Username {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Username {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        // Strict on the wire: only the already-normalised form is accepted.
        let parsed = Self::parse(&raw).map_err(serde::de::Error::custom)?;
        if parsed.0 != raw {
            return Err(serde::de::Error::custom("username is not normalised"));
        }
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalises_case_and_at_sign() {
        assert_eq!(
            Username::parse("@Sam.R_1").map(|u| u.0),
            Ok("sam.r_1".into())
        );
    }

    #[test]
    fn length_bounds() {
        assert_eq!(Username::parse("ab"), Err(UsernameError::Length));
        assert!(Username::parse("abc").is_ok());
        assert!(Username::parse(&"a".repeat(24)).is_ok());
        assert_eq!(Username::parse(&"a".repeat(25)), Err(UsernameError::Length));
        assert_eq!(Username::parse("@"), Err(UsernameError::Length));
    }

    #[test]
    fn rejects_other_characters() {
        for bad in [
            "sam r",
            "sam-r",
            "sam@r",
            "säm",
            "ѕam",
            "sam\u{200b}",
            "@@sam",
        ] {
            assert!(Username::parse(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn wire_form_must_be_normalised() {
        assert!(serde_json::from_str::<Username>("\"sam\"").is_ok());
        assert!(serde_json::from_str::<Username>("\"Sam\"").is_err());
        assert!(serde_json::from_str::<Username>("\"@sam\"").is_err());
    }
}
