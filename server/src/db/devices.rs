//! `devices`: the username registry and each device's current certificate.

use sqlx::PgPool;
use synk_proto::api::{AccountStatus, DeviceInfo};
use synk_proto::identity::{DeviceCert, DeviceKey, TransportKey};
use synk_proto::ids::DeviceFingerprint;
use synk_proto::username::Username;

use super::unique_violation;
use crate::error::ApiErr;

/// An active device as login and rotation need it.
#[derive(Debug, Clone)]
pub struct Device {
    /// Row id (foreign key for sessions and, later, contacts and holds).
    pub id: i64,
    /// Normalised username.
    pub username: Username,
    /// Current certificate.
    pub cert: DeviceCert,
}

/// [`DeviceInfo`] after validation, as stored in `devices` and `recovery_requests`.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceMeta {
    /// Hardware fingerprint (identifies hardware: debug level only, never `info`).
    pub fingerprint: DeviceFingerprint,
    /// `android`, `ios`, `macos`, or `other`.
    pub platform: String,
    /// Hardware model.
    pub model: String,
    /// OS and version.
    pub os: String,
    /// The name the owner gave the device.
    pub name: String,
}

impl std::fmt::Debug for DeviceMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceMeta")
            .field("platform", &self.platform)
            .finish_non_exhaustive()
    }
}

impl DeviceMeta {
    /// Validates what a client sent: every text is trimmed, at most
    /// [`DeviceInfo::MAX_TEXT`] characters, and free of control characters; an unknown
    /// platform becomes `other`.
    pub fn from_wire(info: &DeviceInfo) -> Result<Self, ApiErr> {
        let text = |value: &str, what: &str| -> Result<String, ApiErr> {
            let v = value.trim();
            if v.chars().count() > DeviceInfo::MAX_TEXT {
                return Err(ApiErr::bad_request(format!("device {what} is too long")));
            }
            if v.chars().any(char::is_control) {
                return Err(ApiErr::bad_request(format!(
                    "device {what} has control characters"
                )));
            }
            Ok(v.to_owned())
        };
        let platform = text(&info.platform, "platform")?.to_lowercase();
        let platform = match platform.as_str() {
            "android" | "ios" | "macos" => platform,
            _ => "other".to_owned(),
        };
        Ok(Self {
            fingerprint: info.fingerprint,
            platform,
            model: text(&info.model, "model")?,
            os: text(&info.os, "os")?,
            name: text(&info.name, "name")?,
        })
    }
}

/// Which uniqueness rule a write broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// The username belongs to an active device.
    Username,
    /// The device key already owns a username.
    DeviceKey,
    /// The transport key is another active device's.
    TransportKey,
}

impl Taken {
    /// The `conflict` response for this rule.
    pub fn into_api(self) -> ApiErr {
        ApiErr::conflict(match self {
            Self::Username => "username is taken",
            Self::DeviceKey => "this device already has a username",
            Self::TransportKey => "transport key is in use",
        })
    }

    fn from_index(index: &str) -> Option<Self> {
        match index {
            "devices_username_active" => Some(Self::Username),
            "devices_device_key_active" => Some(Self::DeviceKey),
            "devices_transport_key_active" => Some(Self::TransportKey),
            _ => None,
        }
    }
}

/// CBOR encoding of a certificate for the `cert` column.
pub fn encode_cert(cert: &DeviceCert) -> Result<Vec<u8>, ApiErr> {
    let mut out = Vec::new();
    ciborium::into_writer(cert, &mut out).map_err(|_| {
        tracing::error!("certificate encoding failed");
        ApiErr::internal()
    })?;
    Ok(out)
}

pub(crate) fn decode_cert(bytes: &[u8]) -> Result<DeviceCert, ApiErr> {
    ciborium::from_reader(bytes).map_err(|_| {
        tracing::error!("stored certificate does not decode");
        ApiErr::internal()
    })
}

pub(crate) fn decode_username(name: String) -> Result<Username, ApiErr> {
    Username::parse(&name).map_err(|_| {
        tracing::error!("stored username is not valid");
        ApiErr::internal()
    })
}

/// Early check for a friendlier error before the client signs anything. The insert
/// still enforces uniqueness.
pub async fn check_available(
    db: &PgPool,
    username: &Username,
    device_key: &DeviceKey,
) -> Result<Option<Taken>, ApiErr> {
    let row: Option<(bool,)> = sqlx::query_as(
        "SELECT lower(username) = lower($1) FROM devices
         WHERE released_at IS NULL AND (lower(username) = lower($1) OR device_key = $2)
         LIMIT 1",
    )
    .bind(username.as_str())
    .bind(device_key.as_bytes().as_slice())
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(same_name,)| {
        if same_name {
            Taken::Username
        } else {
            Taken::DeviceKey
        }
    }))
}

/// Registers a device with account status `status` (`Pending`, or `Approved` when
/// approval is not required: recorded as changed by `auto`). Concurrent registrations
/// of one username: exactly one succeeds, the others get [`Taken`].
pub async fn insert(
    db: &PgPool,
    username: &Username,
    cert: &DeviceCert,
    status: AccountStatus,
    meta: Option<&DeviceMeta>,
    now: i64,
) -> Result<Result<i64, Taken>, ApiErr> {
    let auto = status == AccountStatus::Approved;
    let r: Result<(i64,), sqlx::Error> = sqlx::query_as(
        "INSERT INTO devices (username, device_key, transport_key, hold_key, cert,
                              cert_generation, created_at, last_login_at, status,
                              status_changed_at, status_changed_by,
                              fingerprint, platform, model, os, device_name)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $7, $8,
                 CASE WHEN $9 THEN $7 END, CASE WHEN $9 THEN 'auto' END,
                 $10, $11, $12, $13, $14)
         RETURNING id",
    )
    .bind(username.as_str())
    .bind(cert.device_key.as_bytes().as_slice())
    .bind(cert.transport_key.as_bytes().as_slice())
    .bind(cert.hold_key.as_bytes().as_slice())
    .bind(encode_cert(cert)?)
    .bind(i64::from(cert.generation))
    .bind(now)
    .bind(status.as_str())
    .bind(auto)
    .bind(meta.map(|m| m.fingerprint.as_bytes().to_vec()))
    .bind(meta.map(|m| m.platform.as_str()))
    .bind(meta.map(|m| m.model.as_str()))
    .bind(meta.map(|m| m.os.as_str()))
    .bind(meta.map(|m| m.name.as_str()))
    .fetch_one(db)
    .await;
    match r {
        Ok((id,)) => Ok(Ok(id)),
        Err(e) => match unique_violation(&e).as_deref().and_then(Taken::from_index) {
            Some(t) => Ok(Err(t)),
            None => Err(e.into()),
        },
    }
}

/// Records a login by `transport_key` if it is the current key of an active device.
pub async fn touch_login(
    db: &PgPool,
    transport_key: &TransportKey,
    now: i64,
) -> Result<Option<Device>, ApiErr> {
    let row: Option<(i64, String, Vec<u8>)> = sqlx::query_as(
        "UPDATE devices SET last_login_at = GREATEST(last_login_at, $2)
         WHERE transport_key = $1 AND released_at IS NULL
         RETURNING id, username, cert",
    )
    .bind(transport_key.as_bytes().as_slice())
    .bind(now)
    .fetch_optional(db)
    .await?;
    row.map(|(id, name, cert)| {
        Ok(Device {
            id,
            username: decode_username(name)?,
            cert: decode_cert(&cert)?,
        })
    })
    .transpose()
}

/// Outcome of [`rotate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotateOutcome {
    /// Stored; this many sessions of the device were deleted.
    Done {
        /// Sessions deleted (every one, the caller's included).
        sessions_revoked: u64,
    },
    /// The stored generation is not `new.generation - 1` (or the device is released).
    StaleGeneration,
    /// The new transport key belongs to another active device.
    Taken(Taken),
}

/// Replaces the certificate of device `id` if its stored generation is exactly
/// `new.generation - 1` (compare-and-set, so concurrent rotations cannot both win).
///
/// In the same transaction every session of the device is deleted (security review L5
/// and F-3): a rotation is the remedy for a stolen key store, so no session opened with
/// the old keys may outlive it, not even the one that proved the rotation (the key
/// store holds that session's token too). The client logs in again with the new key.
pub async fn rotate(db: &PgPool, id: i64, new: &DeviceCert) -> Result<RotateOutcome, ApiErr> {
    let mut tx = db.begin().await?;
    let r = sqlx::query(
        "UPDATE devices
         SET transport_key = $2, hold_key = $3, cert = $4, cert_generation = $5
         WHERE id = $1 AND cert_generation = $5 - 1 AND released_at IS NULL",
    )
    .bind(id)
    .bind(new.transport_key.as_bytes().as_slice())
    .bind(new.hold_key.as_bytes().as_slice())
    .bind(encode_cert(new)?)
    .bind(i64::from(new.generation))
    .execute(&mut *tx)
    .await;
    match r {
        Ok(done) if done.rows_affected() == 1 => {}
        Ok(_) => return Ok(RotateOutcome::StaleGeneration),
        Err(e) => {
            return match unique_violation(&e).as_deref().and_then(Taken::from_index) {
                Some(t) => Ok(RotateOutcome::Taken(t)),
                None => Err(e.into()),
            };
        }
    }
    let revoked = sqlx::query("DELETE FROM sessions WHERE device_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok(RotateOutcome::Done {
        sessions_revoked: revoked,
    })
}

/// A device released by [`release_inactive`].
#[derive(Debug, Clone)]
pub struct Released {
    /// `devices.id`.
    pub id: i64,
    /// Its device key.
    pub device_key: DeviceKey,
    /// `devices.id` of the devices it was connected with just before (and that stay
    /// active), for `ContactRemoved` events.
    pub contacts: Vec<i64>,
}

/// Releases every active device whose last login is before `cutoff`, and in the same
/// transaction deletes their sessions and push tokens, deletes every contact edge from
/// or to them (so they are no longer anyone's contact, connected or waiting), and
/// cancels their open invites. One statement per step, each idempotent, so it is safe
/// to run on several instances at once. Returns the devices this call released.
pub async fn release_inactive(
    db: &PgPool,
    cutoff: i64,
    now: i64,
) -> Result<Vec<Released>, sqlx::Error> {
    let mut tx = db.begin().await?;
    let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "UPDATE devices SET released_at = $2
         WHERE released_at IS NULL AND last_login_at < $1
         RETURNING id, device_key",
    )
    .bind(cutoff)
    .bind(now)
    .fetch_all(&mut *tx)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|(id, _)| *id).collect();
    let mut released: Vec<Released> = rows
        .into_iter()
        .filter_map(|(id, key)| {
            Some(Released {
                id,
                device_key: DeviceKey::from_slice(&key).ok()?,
                contacts: Vec::new(),
            })
        })
        .collect();
    if !ids.is_empty() {
        // Connected pairs (both edges, the other side still active) before the edges go.
        let pairs: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT e.from_device, e.to_device FROM contact_edges e
             JOIN contact_edges r ON r.from_device = e.to_device AND r.to_device = e.from_device
             JOIN devices d ON d.id = e.to_device AND d.released_at IS NULL
             WHERE e.from_device = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
        for r in &mut released {
            r.contacts = pairs
                .iter()
                .filter(|(from, _)| *from == r.id)
                .map(|(_, to)| *to)
                .collect();
        }
        sqlx::query("DELETE FROM sessions WHERE device_id = ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
        // Task 18: a released device is never woken again.
        sqlx::query("DELETE FROM push_tokens WHERE device_id = ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM contact_edges WHERE from_device = ANY($1) OR to_device = ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE invites SET cancelled_at = $2
             WHERE owner_device = ANY($1) AND used_at IS NULL AND cancelled_at IS NULL",
        )
        .bind(&ids)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    // The caller sends ContactRemoved to `contacts` (events::devices_released).
    Ok(released)
}

/// The active device whose current transport key is `key`: `(devices.id, device key,
/// account status)`. The relay's access check.
pub async fn active_by_transport_key(
    db: &PgPool,
    key: &TransportKey,
) -> Result<Option<(i64, DeviceKey, AccountStatus)>, ApiErr> {
    let row: Option<(i64, Vec<u8>, String)> = sqlx::query_as(
        "SELECT id, device_key, status FROM devices
         WHERE transport_key = $1 AND released_at IS NULL",
    )
    .bind(key.as_bytes().as_slice())
    .fetch_optional(db)
    .await?;
    row.map(|(id, k, status)| {
        Ok((
            id,
            stored_device_key(&k)?,
            AccountStatus::from_name(&status),
        ))
    })
    .transpose()
}

/// Username and account status of active device `id`.
pub async fn account_of(db: &PgPool, id: i64) -> Result<Option<(Username, AccountStatus)>, ApiErr> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT username, status FROM devices WHERE id = $1 AND released_at IS NULL",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    row.map(|(name, status)| Ok((decode_username(name)?, AccountStatus::from_name(&status))))
        .transpose()
}

/// The current transport key of active device `id`.
pub async fn transport_key_of(db: &PgPool, id: i64) -> Result<Option<TransportKey>, ApiErr> {
    let key: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT transport_key FROM devices WHERE id = $1 AND released_at IS NULL",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    key.map(|k| {
        TransportKey::from_slice(&k).map_err(|_| {
            tracing::error!("stored transport key has the wrong length");
            ApiErr::internal()
        })
    })
    .transpose()
}

/// The current transport keys of the active, approved devices among `ids` (released
/// and not approved ones are absent). The relay audit.
pub async fn current_transport_keys(
    db: &PgPool,
    ids: &[i64],
) -> Result<Vec<(i64, TransportKey)>, ApiErr> {
    let rows: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT id, transport_key FROM devices
         WHERE id = ANY($1) AND released_at IS NULL AND status = 'approved'",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, k)| Some((id, TransportKey::from_slice(&k).ok()?)))
        .collect())
}

/// The device key of device `id` (active or released).
pub async fn device_key_of(db: &PgPool, id: i64) -> Result<Option<DeviceKey>, ApiErr> {
    let key: Option<Vec<u8>> = sqlx::query_scalar("SELECT device_key FROM devices WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await?;
    key.map(|k| stored_device_key(&k)).transpose()
}

fn stored_device_key(bytes: &[u8]) -> Result<DeviceKey, ApiErr> {
    DeviceKey::from_slice(bytes).map_err(|_| {
        tracing::error!("stored device key has the wrong length");
        ApiErr::internal()
    })
}
