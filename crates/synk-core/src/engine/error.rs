//! Engine errors and how each maps to a transfer state (`docs/PROTOCOL.md` §4.5).

use std::io;
use std::path::PathBuf;

use synk_proto::peer::{Disposition, ErrorCode, NoteTooLong};

use crate::events::{PauseReason, TransferState};
use crate::identity::IdentityError;
use crate::net::{CloseCode, NetError};
use crate::store::StoreError;
use crate::wire::WireError;

/// Why a name chosen by the sender for a file is refused (`docs/PROTOCOL.md` §6
/// "Sender"). The file on the sender's disk is never renamed; only the offered name
/// changes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileNameError {
    /// Nothing is left of the name after trimming.
    #[error("the file name is empty")]
    Empty,
    /// The name contains `/` or `\\`.
    #[error("the file name cannot contain / or \\")]
    Separator,
    /// The name contains a control character (including NUL, tab, newline).
    #[error("the file name cannot contain control characters")]
    Control,
    /// The name is `.` or `..`.
    #[error("the file name cannot be . or ..")]
    Dots,
    /// The name is over the wire limit.
    #[error("the file name is over {max} bytes")]
    TooLong {
        /// The limit in UTF-8 bytes.
        max: usize,
    },
    /// The part after the last dot differs from the file's own.
    #[error("the file name must keep the extension of the file")]
    Extension,
}

/// Errors returned by [`crate::Engine`] calls. These reject a request before any
/// transfer exists, so they have no file state; transfer failures arrive as
/// [`crate::TransferEvent::State`] instead.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// The network endpoint could not start.
    #[error(transparent)]
    Net(#[from] NetError),
    /// The identity is unusable.
    #[error(transparent)]
    Identity(#[from] IdentityError),
    /// The save directory cannot be created.
    #[error("save directory {path}: {source}")]
    SaveDir {
        /// The directory.
        path: PathBuf,
        /// Why.
        source: io::Error,
    },
    /// A send needs at least one file.
    #[error("a send needs at least one file")]
    NoFiles,
    /// More files than one send may carry.
    #[error("a send has at most {max} files")]
    TooManyFiles {
        /// The limit.
        max: usize,
    },
    /// The note is over 500 characters.
    #[error(transparent)]
    Note(#[from] NoteTooLong),
    /// The name chosen for a file to send is not allowed.
    #[error(transparent)]
    FileName(#[from] FileNameError),
    /// A file to send cannot be read.
    #[error("cannot read {path}: {source}")]
    Source {
        /// The file.
        path: PathBuf,
        /// Why.
        source: io::Error,
    },
    /// The transfer store could not be read at start-up.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// No transfer with this id.
    #[error("unknown transfer")]
    UnknownTransfer,
    /// The engine is shutting down.
    #[error("the engine has shut down")]
    ShutDown,
}

/// Why a transfer stopped or paused. Every variant maps to an [`ErrorCode`] (or to
/// "network lost") and so to a [`Disposition`] and a [`TransferState`].
#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    /// The connection failed or was closed.
    #[error("connection: {0}")]
    Net(NetError),
    /// The peer reported an error for this transfer.
    #[error("peer reported {0:?}")]
    Peer(ErrorCode),
    /// This side refused the peer's session (contact check or `Hello`).
    #[error("refused the peer: {0:?}")]
    Refused(ErrorCode),
    /// A leaf or manifest failed verification more often than allowed.
    #[error("data failed verification repeatedly")]
    Verification,
    /// The sender's file changed or disappeared since the offer.
    #[error("source file changed")]
    SourceChanged,
    /// The sender cannot read its file right now.
    #[error("source file unavailable: {0}")]
    SourceUnavailable(io::Error),
    /// The peer broke the protocol.
    #[error("protocol violation: {0}")]
    Protocol(String),
    /// Local file-system failure on the receiver.
    #[error("local storage: {0}")]
    Io(io::Error),
    /// The transfer store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The hold store dropped the held copy (24 h passed).
    #[error("the held copy expired")]
    HoldExpired,
    /// The held copy is no longer there (the sender cancelled it, or it was delivered).
    #[error("the held copy is gone")]
    HoldGone,
}

impl From<WireError> for TransferError {
    fn from(e: WireError) -> Self {
        match e {
            WireError::Net(n) => TransferError::Net(n),
            other => TransferError::Protocol(other.to_string()),
        }
    }
}

impl TransferError {
    /// The protocol error code, or `None` for a lost connection (shown as Paused,
    /// PROTOCOL §4.5 "network lost").
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            TransferError::Net(n) => match n.close_code() {
                Some(CloseCode::NotContact) => Some(ErrorCode::NotContact),
                Some(CloseCode::ProtocolVersion) => Some(ErrorCode::ProtocolVersion),
                Some(CloseCode::BadHello) => Some(ErrorCode::BadCertificate),
                Some(CloseCode::Normal) | None => None,
            },
            TransferError::Peer(code) | TransferError::Refused(code) => Some(*code),
            TransferError::Verification => Some(ErrorCode::VerificationFailed),
            TransferError::SourceChanged => Some(ErrorCode::SourceChanged),
            TransferError::SourceUnavailable(_) => Some(ErrorCode::SourceUnavailable),
            TransferError::Protocol(_) => Some(ErrorCode::BadMessage),
            TransferError::Io(e) if e.kind() == io::ErrorKind::StorageFull => {
                Some(ErrorCode::StorageFull)
            }
            TransferError::Store(e) if e.storage_full => Some(ErrorCode::StorageFull),
            TransferError::Io(_) | TransferError::Store(_) => Some(ErrorCode::Internal),
            // Handled by the receiving task before they reach a state (the transfer
            // ends Expired or waits for its sender); as a state they are a pause.
            TransferError::HoldExpired | TransferError::HoldGone => None,
        }
    }

    /// True when this side found the problem (as opposed to the peer reporting it or
    /// the connection failing); the peer is then told.
    pub fn is_local(&self) -> bool {
        !matches!(
            self,
            TransferError::Peer(_)
                | TransferError::Net(_)
                | TransferError::Refused(_)
                | TransferError::HoldExpired
                | TransferError::HoldGone
        )
    }

    /// What happens to the transfer.
    pub fn disposition(&self) -> Disposition {
        self.code()
            .map(ErrorCode::disposition)
            .unwrap_or(Disposition::Pause)
    }

    /// The state the transfer moves to.
    pub fn state(&self) -> TransferState {
        match self.code() {
            None => TransferState::Paused(PauseReason::Offline),
            Some(code) => match code.disposition() {
                Disposition::Pause => TransferState::Paused(PauseReason::Error(code)),
                Disposition::Fail | Disposition::Block => TransferState::Failed(code),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_maps_to_a_state() {
        let lost = TransferError::Net(NetError::Lost("timeout".into()));
        assert_eq!(lost.state(), TransferState::Paused(PauseReason::Offline));
        let refused = TransferError::Net(NetError::Closed {
            code: 1,
            reason: String::new(),
        });
        assert_eq!(
            refused.state(),
            TransferState::Failed(ErrorCode::NotContact)
        );
        assert_eq!(refused.disposition(), Disposition::Block);
        let bad_hello = TransferError::Net(NetError::Closed {
            code: 3,
            reason: String::new(),
        });
        assert_eq!(
            bad_hello.state(),
            TransferState::Failed(ErrorCode::BadCertificate)
        );
        assert_eq!(
            TransferError::Verification.state(),
            TransferState::Failed(ErrorCode::VerificationFailed)
        );
        assert_eq!(
            TransferError::Io(io::Error::from(io::ErrorKind::StorageFull)).state(),
            TransferState::Paused(PauseReason::Error(ErrorCode::StorageFull))
        );
        assert_eq!(
            TransferError::SourceUnavailable(io::Error::other("x")).disposition(),
            Disposition::Pause
        );
        // A full disk under the state directory pauses like one under the save directory.
        let full = StoreError::io("state", &io::Error::from(io::ErrorKind::StorageFull));
        assert_eq!(
            TransferError::Store(full).state(),
            TransferState::Paused(PauseReason::Error(ErrorCode::StorageFull))
        );
        assert_eq!(
            TransferError::Store(StoreError::new("x")).code(),
            Some(ErrorCode::Internal)
        );
        assert!(TransferError::Verification.is_local());
        assert!(!TransferError::Peer(ErrorCode::Busy).is_local());
        assert_eq!(
            TransferError::Protocol("x".into()).state(),
            TransferState::Failed(ErrorCode::BadMessage)
        );
    }
}
