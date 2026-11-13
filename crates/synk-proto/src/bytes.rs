//! Byte-string newtypes with one serde encoding rule for the whole protocol.
//!
//! - Binary formats (CBOR on the peer link, stored state): a CBOR byte string.
//! - Human-readable formats (JSON on the server API): unpadded base64url text.
//!
//! The choice is made with `Serializer::is_human_readable`, so the same type works in
//! both places. Fixed-size types reject any other length when decoding.

use std::fmt;

use data_encoding::BASE64URL_NOPAD;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// Error from [`FromBase64`] parsing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BytesError {
    /// The text is not unpadded base64url.
    #[error("not base64url")]
    NotBase64,
    /// The decoded value has the wrong length.
    #[error("expected {expected} bytes, got {actual}")]
    Length {
        /// Required length.
        expected: usize,
        /// Length found.
        actual: usize,
    },
}

/// Parse a value from its unpadded base64url form (as used in JSON and URL paths).
pub trait FromBase64: Sized {
    /// Decodes `text`.
    fn from_base64(text: &str) -> Result<Self, BytesError>;
}

pub(crate) fn decode_base64(text: &str) -> Result<Vec<u8>, BytesError> {
    BASE64URL_NOPAD
        .decode(text.as_bytes())
        .map_err(|_| BytesError::NotBase64)
}

pub(crate) fn encode_base64(bytes: &[u8]) -> String {
    BASE64URL_NOPAD.encode(bytes)
}

/// Visitor accepting a byte string, a base64url string, or (for robustness) a sequence
/// of integers, and producing a `Vec<u8>`.
struct BytesVisitor;

impl<'de> de::Visitor<'de> for BytesVisitor {
    type Value = Vec<u8>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a byte string or unpadded base64url text")
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
        Ok(v.to_vec())
    }

    fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
        Ok(v)
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        decode_base64(v).map_err(E::custom)
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut out = Vec::new();
        while let Some(b) = seq.next_element::<u8>()? {
            out.push(b);
        }
        Ok(out)
    }
}

pub(crate) fn serialize_bytes<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
    if s.is_human_readable() {
        s.serialize_str(&encode_base64(bytes))
    } else {
        s.serialize_bytes(bytes)
    }
}

pub(crate) fn deserialize_bytes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    if d.is_human_readable() {
        d.deserialize_str(BytesVisitor)
    } else {
        d.deserialize_byte_buf(BytesVisitor)
    }
}

/// Defines a fixed-size byte newtype with the protocol's serde rule.
///
/// `debug = short` prints a short hex prefix (public values such as keys and hashes);
/// `debug = redacted` never prints the bytes (secrets such as tokens).
macro_rules! fixed_bytes {
    ($(#[$meta:meta])* $name:ident, $len:expr, debug = short) => {
        $crate::bytes::fixed_bytes!(@define $(#[$meta])* $name, $len);
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}(", stringify!($name))?;
                for b in self.0.iter().take(4) {
                    write!(f, "{b:02x}")?;
                }
                write!(f, "…)")
            }
        }
    };
    ($(#[$meta:meta])* $name:ident, $len:expr, debug = redacted) => {
        $crate::bytes::fixed_bytes!(@define $(#[$meta])* $name, $len);
        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}(<redacted>)", stringify!($name))
            }
        }
    };
    (@define $(#[$meta:meta])* $name:ident, $len:expr) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub [u8; $len]);

        impl $name {
            /// Length in bytes.
            pub const LEN: usize = $len;

            /// Wraps raw bytes.
            pub const fn from_bytes(bytes: [u8; $len]) -> Self {
                Self(bytes)
            }

            /// The raw bytes.
            pub const fn as_bytes(&self) -> &[u8; $len] {
                &self.0
            }

            /// Copies from a slice of exactly [`Self::LEN`] bytes.
            pub fn from_slice(bytes: &[u8]) -> Result<Self, $crate::bytes::BytesError> {
                let arr: [u8; $len] = bytes.try_into().map_err(|_| {
                    $crate::bytes::BytesError::Length { expected: $len, actual: bytes.len() }
                })?;
                Ok(Self(arr))
            }

            /// Unpadded base64url form, as used in JSON and URL paths.
            pub fn to_base64(&self) -> String {
                $crate::bytes::encode_base64(&self.0)
            }
        }

        impl $crate::bytes::FromBase64 for $name {
            fn from_base64(text: &str) -> Result<Self, $crate::bytes::BytesError> {
                Self::from_slice(&$crate::bytes::decode_base64(text)?)
            }
        }

        impl AsRef<[u8]> for $name {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                $crate::bytes::serialize_bytes(&self.0, s)
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let v = $crate::bytes::deserialize_bytes(d)?;
                Self::from_slice(&v).map_err(serde::de::Error::custom)
            }
        }
    };
}
pub(crate) use fixed_bytes;

/// A variable-length byte string (ciphertext, DER signatures, manifests).
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct ByteBuf(pub Vec<u8>);

impl ByteBuf {
    /// Wraps bytes.
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for ByteBuf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ByteBuf({} bytes)", self.0.len())
    }
}

impl From<Vec<u8>> for ByteBuf {
    fn from(v: Vec<u8>) -> Self {
        Self(v)
    }
}

impl AsRef<[u8]> for ByteBuf {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Serialize for ByteBuf {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serialize_bytes(&self.0, s)
    }
}

impl<'de> Deserialize<'de> for ByteBuf {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        deserialize_bytes(d).map(Self)
    }
}

fixed_bytes!(
    /// A BLAKE3 hash or chaining value (32 bytes).
    Hash, 32, debug = short
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_bytes_reject_wrong_length() {
        assert_eq!(
            Hash::from_slice(&[0u8; 31]),
            Err(BytesError::Length {
                expected: 32,
                actual: 31
            })
        );
        let json = serde_json::to_string(&encode_base64(&[1u8; 31])).unwrap_or_default();
        assert!(serde_json::from_str::<Hash>(&json).is_err());
    }

    #[test]
    fn base64_round_trip() {
        let h = Hash([7u8; 32]);
        assert_eq!(Hash::from_base64(&h.to_base64()), Ok(h));
        assert_eq!(Hash::from_base64("***"), Err(BytesError::NotBase64));
    }

    #[test]
    fn debug_does_not_dump_bytes() {
        let h = Hash([0xab; 32]);
        assert_eq!(format!("{h:?}"), "Hash(abababab…)");
        assert_eq!(format!("{:?}", ByteBuf(vec![1, 2, 3])), "ByteBuf(3 bytes)");
    }
}
