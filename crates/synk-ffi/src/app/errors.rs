//! Engine, link, and key-store errors → [`SynkError`] (stable code + user-safe text).
//!
//! The messages are the errors' `Display` texts, which never contain keys, tokens,
//! nonces, or signatures (synk-core rule); file paths in them are the person's own.

use synk_core::link::ApiCallError;
use synk_core::{EngineError, KeyStoreError, LinkError, SignError};
use synk_proto::api::ApiErrorCode;
use synk_proto::peer::{Disposition, ErrorCode};

use crate::api::types::{SynkError, SynkErrorCode as C};

/// Where a link error happened; some server answers mean different things per call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ctx {
    General,
    /// Invite preview, accept, cancel: "not found" / "expired" mean the invite is gone.
    Invite,
}

fn api(e: &ApiCallError, ctx: Ctx) -> SynkError {
    let text = e.to_string();
    match e {
        ApiCallError::Network(_) => SynkError::new(C::ServerUnreachable, text),
        ApiCallError::Protocol(_) => SynkError::new(C::ServerError, text),
        ApiCallError::Api {
            code,
            retry_after_secs,
            ..
        } => {
            let c = match (code, ctx) {
                (ApiErrorCode::RateLimited, _) => C::RateLimited,
                (
                    ApiErrorCode::NotFound
                    | ApiErrorCode::Expired
                    | ApiErrorCode::Conflict
                    | ApiErrorCode::Forbidden,
                    Ctx::Invite,
                ) => C::InviteUnavailable,
                (ApiErrorCode::Unauthorized, _) => C::Unauthorised,
                (ApiErrorCode::Forbidden | ApiErrorCode::NotFound, _) => C::NotAContact,
                (ApiErrorCode::BadRequest, _) => C::InvalidArgument,
                _ => C::ServerError,
            };
            SynkError {
                code: c,
                message: text,
                retry_after_secs: *retry_after_secs,
            }
        }
    }
}

pub(crate) fn sign_error(e: &SignError) -> SynkError {
    let c = match e {
        SignError::Cancelled => C::UnlockCancelled,
        SignError::KeyInvalidated => C::KeyInvalidated,
        SignError::Unavailable(_) => C::KeyUnavailable,
        SignError::Failed(_) => C::SignerFailed,
    };
    SynkError::new(c, e.to_string())
}

pub(crate) fn key_store(e: &KeyStoreError) -> SynkError {
    SynkError::new(C::KeyStore, e.to_string())
}

pub(crate) fn link(e: &LinkError, ctx: Ctx) -> SynkError {
    let text = e.to_string();
    match e {
        LinkError::Api(a) => api(a, ctx),
        LinkError::InvalidUsername(_) => SynkError::new(C::InvalidUsername, text),
        LinkError::UsernameTaken(_) => SynkError::new(C::UsernameTaken, text),
        LinkError::NotRegistered => SynkError::new(C::NotRegistered, text),
        LinkError::AlreadyRegistered(_) => SynkError::new(C::AlreadyRegistered, text),
        LinkError::Unauthorised => SynkError::new(C::Unauthorised, text),
        LinkError::Signer(s) => sign_error(s),
        LinkError::KeyStore(k) => key_store(k),
        LinkError::NotAContact(_) => SynkError::new(C::NotAContact, text),
        LinkError::KeyChanged(_) => SynkError::new(C::KeyChanged, text),
        LinkError::BadCertificate => SynkError::new(C::BadCertificate, text),
        LinkError::BadInvite => SynkError::new(C::BadInvite, text),
        LinkError::ChallengeExpired => SynkError::new(C::ChallengeExpired, text),
        LinkError::ShutDown => SynkError::new(C::ShutDown, text),
    }
}

pub(crate) fn engine(e: &EngineError) -> SynkError {
    let text = e.to_string();
    let c = match e {
        EngineError::Net(_) => C::NetworkUnavailable,
        EngineError::Identity(_) => C::KeyStore,
        EngineError::SaveDir { .. } | EngineError::Store(_) => C::Storage,
        EngineError::NoFiles => C::NoFiles,
        EngineError::TooManyFiles { .. } => C::TooManyFiles,
        EngineError::Note(_) => C::NoteTooLong,
        EngineError::Source { .. } => C::FileUnreadable,
        EngineError::UnknownTransfer => C::UnknownTransfer,
        EngineError::ShutDown => C::ShutDown,
    };
    SynkError::new(c, text)
}

/// The stable snake_case name of a protocol error code (the wire name).
pub(crate) fn code_name(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::ProtocolVersion => "protocol_version",
        ErrorCode::BadCertificate => "bad_certificate",
        ErrorCode::NotContact => "not_contact",
        ErrorCode::BadMessage => "bad_message",
        ErrorCode::Unsupported => "unsupported",
        ErrorCode::UnknownTransfer => "unknown_transfer",
        ErrorCode::Cancelled => "cancelled",
        ErrorCode::SourceChanged => "source_changed",
        ErrorCode::SourceUnavailable => "source_unavailable",
        ErrorCode::StorageFull => "storage_full",
        ErrorCode::TooLarge => "too_large",
        ErrorCode::VerificationFailed => "verification_failed",
        ErrorCode::Busy => "busy",
        ErrorCode::Paused => "paused",
        ErrorCode::Internal => "internal",
        ErrorCode::QuotaExceeded => "quota_exceeded",
        ErrorCode::Unknown => "unknown",
    }
}

/// Failed with the key-change warning (PROTOCOL §4.5: `Block` disposition).
pub(crate) fn is_key_warning(code: ErrorCode) -> bool {
    code.disposition() == Disposition::Block
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_errors_keep_their_meaning() {
        assert_eq!(
            link(&LinkError::UsernameTaken("sam".into()), Ctx::General).code,
            C::UsernameTaken
        );
        assert_eq!(
            link(&LinkError::Signer(SignError::Cancelled), Ctx::General).code,
            C::UnlockCancelled
        );
        assert_eq!(
            link(&LinkError::Signer(SignError::KeyInvalidated), Ctx::General).code,
            C::KeyInvalidated
        );
        let gone = ApiCallError::Api {
            status: 404,
            code: ApiErrorCode::NotFound,
            message: String::new(),
            retry_after_secs: None,
        };
        assert_eq!(
            link(&LinkError::Api(gone.clone()), Ctx::Invite).code,
            C::InviteUnavailable
        );
        assert_eq!(
            link(&LinkError::Api(gone), Ctx::General).code,
            C::NotAContact
        );
        let limited = LinkError::Api(ApiCallError::Api {
            status: 429,
            code: ApiErrorCode::RateLimited,
            message: "slow down".into(),
            retry_after_secs: Some(12),
        });
        let e = link(&limited, Ctx::General);
        assert_eq!((e.code, e.retry_after_secs), (C::RateLimited, Some(12)));
        let down = link(
            &LinkError::Api(ApiCallError::Network("refused".into())),
            Ctx::General,
        );
        assert_eq!(down.code, C::ServerUnreachable);
        assert_eq!(down.message, "cannot reach the server: refused");
    }

    #[test]
    fn engine_errors_keep_their_meaning() {
        assert_eq!(engine(&EngineError::NoFiles).code, C::NoFiles);
        assert_eq!(
            engine(&EngineError::UnknownTransfer).code,
            C::UnknownTransfer
        );
        let e = engine(&EngineError::Source {
            path: "/tmp/x".into(),
            source: std::io::Error::from(std::io::ErrorKind::NotFound),
        });
        assert_eq!(e.code, C::FileUnreadable);
        assert!(e.message.contains("/tmp/x"));
    }

    #[test]
    fn error_codes_have_wire_names() {
        assert_eq!(code_name(ErrorCode::NotContact), "not_contact");
        assert_eq!(code_name(ErrorCode::StorageFull), "storage_full");
        assert!(is_key_warning(ErrorCode::BadCertificate));
        assert!(is_key_warning(ErrorCode::NotContact));
        assert!(!is_key_warning(ErrorCode::SourceChanged));
    }
}
