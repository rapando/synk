//! Round-trip tests for every wire type: CBOR for the peer protocol and stored held
//! headers, JSON for the server API.

use std::fmt::Debug;

use serde::{Serialize, de::DeserializeOwned};

use crate::api::*;
use crate::bytes::{ByteBuf, Hash};
use crate::chunking::{IndexSet, LEAF_LOG2_V1};
use crate::codec::{decode_control, decode_lane_request, encode_frame, from_cbor, to_cbor};
use crate::hold::{HELD_HEADER_VERSION, HeldHeader, HeldHeaderEnvelope};
use crate::identity::tests::sample_cert;
use crate::identity::{EcdsaSignature, Ed25519Signature, TransportKey};
use crate::ids::*;
use crate::peer::*;
use crate::username::Username;
use crate::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, negotiate_version};

fn cbor_round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: &T) {
    let bytes = to_cbor(value).expect("encodes");
    let back: T = from_cbor(&bytes).expect("decodes");
    assert_eq!(&back, value);
}

fn json_round_trip<T: Serialize + DeserializeOwned + PartialEq + Debug>(value: &T) {
    let text = serde_json::to_string(value).expect("encodes");
    let back: T = serde_json::from_str(&text).expect("decodes");
    assert_eq!(&back, value, "json: {text}");
}

fn tid() -> TransferId {
    TransferId([0xa1; 16])
}

fn file(name: &str, size: u64) -> FileEntry {
    FileEntry {
        name: name.into(),
        size,
        root: Hash([0x42; 32]),
        leaf_log2: LEAF_LOG2_V1,
        modified_at: Some(1_763_000_000),
    }
}

fn progress() -> FileProgress {
    FileProgress {
        file_index: 0,
        root: Hash([0x42; 32]),
        verified: IndexSet::from_ranges(vec![0..10, 12..20]).expect("valid"),
        saved: false,
    }
}

fn all_control_messages() -> Vec<ControlMessage> {
    vec![
        ControlMessage::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            min_protocol_version: MIN_PROTOCOL_VERSION,
            cert: sample_cert(),
            app_version: "0.1.0".into(),
            features: vec!["zstd".into()],
            instance: 0x0102_0304_0506_0708,
            session: 0x1111_2222_3333_4444,
            replaces: 0x5555_6666_7777_8888,
        }),
        ControlMessage::Offer(Offer {
            transfer_id: tid(),
            sent_at: 1_763_000_000,
            files: vec![file("a.mov", 5_000_000_000), file("empty", 0)],
            note: Some(Note::new("for the trip ✈️".into()).expect("short")),
            album: Some(AlbumId([0x33; 16])),
        }),
        ControlMessage::AlbumSync(AlbumSync {
            album: AlbumId([0x33; 16]),
            version: 7,
            name: "Family".into(),
            owner: Username::parse("anna").expect("username"),
            members: vec![
                Username::parse("anna").expect("username"),
                Username::parse("ben").expect("username"),
            ],
            created_at: 1_763_000_000,
            deleted: false,
        }),
        ControlMessage::AlbumLeave(AlbumLeave {
            album: AlbumId([0x33; 16]),
        }),
        ControlMessage::Accept(Accept { transfer_id: tid() }),
        ControlMessage::Defer(Defer {
            transfer_id: tid(),
            reason: DeferReason::WaitingForWifi,
        }),
        ControlMessage::Decline(Decline {
            transfer_id: tid(),
            code: ErrorCode::TooLarge,
        }),
        ControlMessage::Resume(Resume {
            transfer_id: tid(),
            files: vec![progress()],
        }),
        ControlMessage::ResumeAck(ResumeAck {
            transfer_id: tid(),
            error: None,
            unavailable: vec![1],
        }),
        ControlMessage::Progress(Progress {
            transfer_id: tid(),
            files: vec![progress()],
        }),
        ControlMessage::Delivered(Delivered {
            transfer_id: tid(),
            files: vec![0, 1],
        }),
        ControlMessage::DeliveredAck(DeliveredAck {
            transfer_id: tid(),
            files: vec![0, 1],
        }),
        ControlMessage::Cancel(Cancel {
            transfer_id: tid(),
            reason: CancelReason::Failed,
            code: Some(ErrorCode::SourceChanged),
        }),
        ControlMessage::CancelAck(CancelAck { transfer_id: tid() }),
        ControlMessage::Error(PeerError {
            transfer_id: Some(tid()),
            code: ErrorCode::Busy,
            detail: "try later".into(),
        }),
    ]
}

#[test]
fn every_control_message_round_trips_through_a_frame() {
    for msg in all_control_messages() {
        let frame = encode_frame(&msg).expect("encodes");
        assert_eq!(decode_control(&frame[4..]).as_ref(), Ok(&msg));
    }
}

#[test]
fn lane_requests_round_trip() {
    let reqs = [
        LaneRequest::Leaves(LeafRequest {
            transfer_id: tid(),
            items: vec![
                LeafRange {
                    file_index: 0,
                    start: 0,
                    end: 4,
                },
                LeafRange {
                    file_index: 3,
                    start: 0,
                    end: 1,
                },
            ],
            zstd: true,
        }),
        LaneRequest::Manifest(ManifestRequest {
            transfer_id: tid(),
            file_index: 0,
            start: 0,
            end: 19_074,
        }),
    ];
    for req in reqs {
        let frame = encode_frame(&req).expect("encodes");
        assert_eq!(decode_lane_request(&frame[4..]).as_ref(), Ok(&req));
    }
}

/// Fields added after the first release are optional on the wire: a `Hello` from a
/// peer that does not send `instance` decodes with 0 ("not stated"), and the `paused`
/// error code decodes as `unknown` for a peer that does not know it (same disposition).
#[test]
fn hello_without_instance_and_new_error_codes_stay_compatible() {
    #[derive(Serialize)]
    struct OldHello {
        protocol_version: u16,
        min_protocol_version: u16,
        cert: crate::identity::DeviceCert,
    }
    let old = to_cbor(&OldHello {
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        cert: sample_cert(),
    })
    .expect("encodes");
    let hello: Hello = from_cbor(&old).expect("an old hello decodes");
    assert_eq!(hello.instance, 0);
    assert!(hello.features.is_empty());

    let code = to_cbor(&ErrorCode::Paused).expect("encodes");
    assert_eq!(from_cbor::<ErrorCode>(&code), Ok(ErrorCode::Paused));
    assert_eq!(
        serde_json::to_string(&ErrorCode::Paused).expect("json"),
        "\"paused\""
    );
    assert_eq!(
        ErrorCode::Unknown.disposition(),
        ErrorCode::Paused.disposition()
    );
}

/// A `Hello` from a peer that predates connection naming decodes with `session` and
/// `replaces` 0: nothing is replaced on its word, the old rules apply.
#[test]
fn hello_without_session_names_decodes_as_none() {
    #[derive(Serialize)]
    struct EarlierHello {
        protocol_version: u16,
        min_protocol_version: u16,
        cert: crate::identity::DeviceCert,
        instance: u64,
    }
    let earlier = to_cbor(&EarlierHello {
        protocol_version: PROTOCOL_VERSION,
        min_protocol_version: MIN_PROTOCOL_VERSION,
        cert: sample_cert(),
        instance: 7,
    })
    .expect("encodes");
    let hello: Hello = from_cbor(&earlier).expect("decodes");
    assert_eq!((hello.instance, hello.session, hello.replaces), (7, 0, 0));
}

#[test]
fn byte_fields_are_cbor_byte_strings() {
    // A 32-byte hash must cost 34 bytes in CBOR (major type 2 header + data), not an
    // array of 32 small integers.
    let bytes = to_cbor(&Hash([0xff; 32])).expect("encodes");
    assert_eq!(bytes.len(), 34);
    assert_eq!(bytes[0], 0x58); // byte string, 1-byte length follows
}

#[test]
fn held_header_and_envelope_round_trip() {
    let header = HeldHeader {
        version: HELD_HEADER_VERSION,
        transfer_id: tid(),
        file_index: 0,
        file_count: 2,
        file: file("a.mov", 5_000_000_000),
        note: None,
        album: Some(AlbumId([4; 16])),
        sent_at: 1_763_000_000,
        manifest: ByteBuf(vec![1; 64]),
    };
    cbor_round_trip(&header);
    cbor_round_trip(&HeldHeaderEnvelope {
        version: HELD_HEADER_VERSION,
        enc: ByteBuf(vec![9; 32]),
        sealed: ByteBuf(vec![8; 4096 + 16]),
        sender_transport_key: TransportKey([3; 32]),
        signature: Ed25519Signature([4; 64]),
    });
}

#[test]
fn api_types_round_trip_as_json() {
    let user = Username::parse("sam").expect("valid");
    let cert = sample_cert();
    let contact = Contact {
        username: user.clone(),
        device_key: cert.device_key,
        cert: cert.clone(),
        since: 1_763_000_000,
    };
    let hold = HoldStatus {
        hold_id: HoldId([5; 16]),
        sender_device_key: cert.device_key,
        receiver_device_key: cert.device_key,
        size: 10,
        leaf_log2: 18,
        chunk_count: 1,
        uploaded: IndexSet::full(1),
        header_uploaded: true,
        state: HoldState::Ready,
        created_at: 1,
        completed_at: Some(2),
        expires_at: Some(2 + 86_400),
        receipt: None,
    };
    let delivered_hold = HoldStatus {
        state: HoldState::Delivered,
        receipt: Some(ByteBuf(vec![0xa3, 1, 2, 3])),
        ..hold.clone()
    };
    let addr = PeerAddr {
        transport_key: cert.transport_key,
        relay_url: Some("https://relay.example/".into()),
        direct_addrs: vec!["192.168.1.2:4433".into()],
    };
    json_round_trip(&RegisterChallengeRequest {
        username: user.clone(),
        device_key: cert.device_key,
    });
    json_round_trip(&ChallengeResponse {
        challenge_id: ChallengeId([1; 16]),
        nonce: Nonce([2; 32]),
        expires_at: 3,
    });
    json_round_trip(&RegisterRequest {
        challenge_id: ChallengeId([1; 16]),
        username: user.clone(),
        cert: cert.clone(),
        proof: EcdsaSignature::from_der(vec![0x30; 71]).expect("valid"),
        device: Some(crate::api::DeviceInfo {
            fingerprint: crate::ids::DeviceFingerprint([9; 32]),
            platform: "android".into(),
            model: "Pixel 8".into(),
            os: "Android 15".into(),
            name: "phone".into(),
        }),
    });
    json_round_trip(&LoginChallengeRequest {
        transport_key: cert.transport_key,
    });
    json_round_trip(&LoginRequest {
        challenge_id: ChallengeId([1; 16]),
        transport_key: cert.transport_key,
        signature: Ed25519Signature([7; 64]),
    });
    json_round_trip(&SessionResponse {
        session: SessionToken([6; 32]),
        expires_at: 9,
        username: user.clone(),
        cert: cert.clone(),
    });
    json_round_trip(&RotateCertRequest {
        challenge_id: ChallengeId([1; 16]),
        cert: cert.clone(),
        proof: EcdsaSignature::from_der(vec![0x30; 70]).expect("valid"),
    });
    json_round_trip(&AddContactRequest {
        username: user.clone(),
    });
    json_round_trip(&AddContactResponse {
        state: ContactState::Waiting,
        contact: None,
    });
    json_round_trip(&RemoveContactRequest {
        username: user.clone(),
    });
    json_round_trip(&ContactList {
        contacts: vec![contact.clone()],
        waiting: vec![WaitingAdd {
            username: user.clone(),
            since: 1,
        }],
    });
    json_round_trip(&CreateInviteResponse {
        invite_id: InviteId([1; 16]),
        token: InviteToken([2; 32]),
        expires_at: 3,
        link: None,
        app_link: "synk://i/token".into(),
    });
    json_round_trip(&InviteList {
        invites: vec![InviteSummary {
            invite_id: InviteId([1; 16]),
            created_at: 1,
            expires_at: 2,
        }],
    });
    json_round_trip(&InviteTokenRequest {
        token: InviteToken([2; 32]),
    });
    json_round_trip(&InvitePreview {
        username: user.clone(),
        device_key: cert.device_key,
        cert: cert.clone(),
    });
    json_round_trip(&AcceptInviteResponse {
        contact: contact.clone(),
    });
    json_round_trip(&PublishPresenceRequest { addr: addr.clone() });
    json_round_trip(&PresenceResponse {
        device_key: cert.device_key,
        online: true,
        addr: Some(addr.clone()),
    });
    for event in [
        ServerEvent::ContactOnline {
            device_key: cert.device_key,
            addr,
        },
        ServerEvent::ContactOffline {
            device_key: cert.device_key,
        },
        ServerEvent::ContactConnected { contact },
        ServerEvent::ContactRemoved {
            device_key: cert.device_key,
        },
        ServerEvent::ContactCertRotated { cert: cert.clone() },
        ServerEvent::HoldReady { hold: hold.clone() },
        ServerEvent::HoldDelivered {
            hold_id: HoldId([5; 16]),
            receipt: Some(ByteBuf(vec![9; 300])),
        },
        ServerEvent::HoldDelivered {
            hold_id: HoldId([5; 16]),
            receipt: None,
        },
        ServerEvent::HoldExpired {
            hold_id: HoldId([5; 16]),
        },
    ] {
        json_round_trip(&event);
    }
    json_round_trip(&CreateHoldRequest {
        receiver_device_key: cert.device_key,
        size: 5_000_000_000,
        leaf_log2: 18,
        header_len: 700_000,
    });
    json_round_trip(&HoldList {
        holds: vec![hold, delivered_hold],
    });
    json_round_trip(&HoldDeliveredRequest {
        receipt: ByteBuf(vec![1; 400]),
    });
    // An event or status from a server without receipts still decodes.
    let old: ServerEvent =
        serde_json::from_str(r#"{"type":"hold_delivered","hold_id":"BQUFBQUFBQUFBQUFBQUFBQ"}"#)
            .expect("decodes");
    assert_eq!(
        old,
        ServerEvent::HoldDelivered {
            hold_id: HoldId([5; 16]),
            receipt: None
        }
    );
    json_round_trip(&PushTokenRequest {
        platform: PushPlatform::AndroidFcm,
        token: "fcm-token".into(),
    });
    json_round_trip(&ApiError {
        code: ApiErrorCode::RateLimited,
        message: "slow down".into(),
        retry_after_secs: Some(30),
    });
}

#[test]
fn unknown_server_events_and_codes_do_not_break_old_clients() {
    let ev: ServerEvent =
        serde_json::from_str(r#"{"type":"something_new","x":1}"#).expect("decodes");
    assert_eq!(ev, ServerEvent::Unknown);
    let err: ApiError = serde_json::from_str(r#"{"code":"new_code"}"#).expect("decodes");
    assert_eq!(err.code, ApiErrorCode::Unknown);
    let st: HoldState = serde_json::from_str(r#""archived""#).expect("decodes");
    assert_eq!(st, HoldState::Unknown);
}

#[test]
fn json_bytes_are_base64url_strings() {
    let text = serde_json::to_string(&InviteTokenRequest {
        token: InviteToken([0xff; 32]),
    })
    .expect("encodes");
    assert_eq!(
        text,
        r#"{"token":"__________________________________________8"}"#
    );
}

#[test]
fn version_negotiation() {
    assert_eq!(
        negotiate_version(PROTOCOL_VERSION, 1),
        Some(PROTOCOL_VERSION)
    );
    assert_eq!(
        negotiate_version(PROTOCOL_VERSION + 5, 1),
        Some(PROTOCOL_VERSION)
    );
    assert_eq!(
        negotiate_version(PROTOCOL_VERSION + 5, PROTOCOL_VERSION + 1),
        None
    );
    assert_eq!(negotiate_version(0, 0), None);
}

/// An offer, a send intent's offer, or a held header written before albums existed has
/// no `album` and decodes as "not filed"; a peer that predates albums ignores the field.
#[test]
fn albums_are_optional_on_the_wire() {
    #[derive(Serialize)]
    struct OldOffer {
        transfer_id: TransferId,
        sent_at: i64,
        files: Vec<FileEntry>,
        note: Option<Note>,
    }
    let old = to_cbor(&OldOffer {
        transfer_id: tid(),
        sent_at: 5,
        files: vec![file("a", 1)],
        note: None,
    })
    .expect("encodes");
    let offer: Offer = from_cbor(&old).expect("an old offer decodes");
    assert_eq!(offer.album, None);

    #[derive(serde::Deserialize)]
    struct OldReader {
        transfer_id: TransferId,
    }
    let new = to_cbor(&Offer {
        album: Some(AlbumId([1; 16])),
        ..offer
    })
    .expect("encodes");
    let seen: OldReader = from_cbor(&new).expect("an old reader ignores the album");
    assert_eq!(seen.transfer_id, tid());

    // `Hello.features` carries the capability; a message type the peer does not know
    // decodes as an unknown type, not an error that closes anything.
    let frame = encode_frame(&ControlMessage::AlbumLeave(AlbumLeave {
        album: AlbumId([2; 16]),
    }))
    .expect("encodes");
    assert!(matches!(
        decode_control(&frame[4..]),
        Ok(ControlMessage::AlbumLeave(_))
    ));
    assert_eq!(FEATURE_ALBUMS, "albums");
}
