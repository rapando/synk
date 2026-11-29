//! What the engine tells the server about the hardware it runs on, so the administrator
//! can compare a username-recovery request with the registration (`docs/PROTOCOL.md`
//! §8, `synk_proto::api::DeviceInfo`).
//!
//! The platform layer supplies a [`DeviceDescriptor`]; the engine derives the
//! [`DeviceFingerprint`] and sends the rest as descriptive text. The raw `stable_id`
//! (Android `ANDROID_ID`, macOS hardware UUID, iOS Keychain-kept random id) never
//! leaves the device, and the fingerprint is logged at debug level only.
//!
//! # Unknown `stable_id`
//!
//! An empty (or blank) `stable_id` means the platform cannot supply one (a desktop
//! build without the native plugin, the CLI default, an old app). A constant
//! fingerprint would make every such device "the same device", so:
//!
//! - **registration** sends `device: None`: nothing is recorded, and a later recovery
//!   request has nothing to match (the administrator decides by other means);
//! - **recovery** sends a *random per-request* fingerprint: it can never match a
//!   registered one, so the administrator is never told "same device" falsely, while
//!   model, OS, and name still reach the dashboard.

use synk_proto::api::DeviceInfo;
use synk_proto::ids::DeviceFingerprint;

use crate::identity::{IdentityError, random_bytes};

/// Domain tag of the fingerprint hash.
const FINGERPRINT_TAG: &str = "synk-device-fingerprint-v1";

/// What the platform knows about this device. Text fields are trimmed and cut to
/// [`DeviceInfo::MAX_TEXT`] characters when sent.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct DeviceDescriptor {
    /// `android`, `ios`, `macos`, or `other`.
    pub platform: String,
    /// An id that survives clearing the app's data (see the module docs). Empty: unknown.
    pub stable_id: String,
    /// Hardware model, e.g. `Pixel 8`.
    pub model: String,
    /// OS and version, e.g. `Android 15`.
    pub os: String,
    /// The name the owner gave the device.
    pub name: String,
}

impl std::fmt::Debug for DeviceDescriptor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The stable id identifies hardware: never printed.
        f.debug_struct("DeviceDescriptor")
            .field("platform", &self.platform)
            .field("model", &self.model)
            .field("os", &self.os)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Trims and cuts to [`DeviceInfo::MAX_TEXT`] characters.
fn clean(text: &str) -> String {
    text.trim().chars().take(DeviceInfo::MAX_TEXT).collect()
}

/// `SHA-256("synk-device-fingerprint-v1" ‖ 0x00 ‖ platform ‖ 0x00 ‖ stable_id)`.
pub fn device_fingerprint(platform: &str, stable_id: &str) -> DeviceFingerprint {
    let mut input =
        Vec::with_capacity(FINGERPRINT_TAG.len() + platform.len() + stable_id.len() + 2);
    input.extend_from_slice(FINGERPRINT_TAG.as_bytes());
    input.push(0);
    input.extend_from_slice(platform.as_bytes());
    input.push(0);
    input.extend_from_slice(stable_id.as_bytes());
    let digest = ring::digest::digest(&ring::digest::SHA256, &input);
    let mut out = [0u8; 32];
    out.copy_from_slice(digest.as_ref());
    DeviceFingerprint::from_bytes(out)
}

impl DeviceDescriptor {
    /// True when the platform gave a stable id.
    pub fn has_stable_id(&self) -> bool {
        !self.stable_id.trim().is_empty()
    }

    fn info(&self, fingerprint: DeviceFingerprint) -> DeviceInfo {
        DeviceInfo {
            fingerprint,
            platform: clean(&self.platform),
            model: clean(&self.model),
            os: clean(&self.os),
            name: clean(&self.name),
        }
    }

    /// The `device` of a registration: `None` without a stable id.
    pub fn for_registration(&self) -> Option<DeviceInfo> {
        self.has_stable_id().then(|| {
            self.info(device_fingerprint(
                &clean(&self.platform),
                self.stable_id.trim(),
            ))
        })
    }

    /// The `device` of a recovery request (required by the server): with an unknown
    /// stable id the fingerprint is random, so it never matches.
    pub fn for_recovery(&self) -> Result<DeviceInfo, IdentityError> {
        let fingerprint = if self.has_stable_id() {
            device_fingerprint(&clean(&self.platform), self.stable_id.trim())
        } else {
            DeviceFingerprint::from_bytes(random_bytes::<32>()?)
        };
        Ok(self.info(fingerprint))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(id: &str) -> DeviceDescriptor {
        DeviceDescriptor {
            platform: "android".into(),
            stable_id: id.into(),
            model: "  Pixel 8 ".into(),
            os: "Android 15".into(),
            name: "x".repeat(100),
        }
    }

    #[test]
    fn fingerprint_matches_the_fixed_vector() {
        // printf 'synk-device-fingerprint-v1\0android\0abc123' | shasum -a 256
        let hex: String = device_fingerprint("android", "abc123")
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            hex,
            "130bbdc2e9e5394e3274f51c3cb75887e21088774a8a3321ba3b887cd4c7f50d"
        );
        // The separator keeps the fields apart.
        assert_ne!(device_fingerprint("a", "bc"), device_fingerprint("ab", "c"));
    }

    #[test]
    fn text_is_trimmed_and_cut() {
        let info = descriptor("abc123").for_registration().expect("device");
        assert_eq!(info.model, "Pixel 8");
        assert_eq!(info.name.chars().count(), DeviceInfo::MAX_TEXT);
        assert_eq!(info.fingerprint, device_fingerprint("android", "abc123"));
    }

    #[test]
    fn unknown_stable_id_registers_nothing_and_recovers_with_a_random_fingerprint() {
        for blank in ["", "  "] {
            let d = descriptor(blank);
            assert_eq!(d.for_registration(), None);
            let a = d.for_recovery().expect("rng");
            let b = d.for_recovery().expect("rng");
            assert_ne!(a.fingerprint, b.fingerprint);
            assert_ne!(a.fingerprint, device_fingerprint("android", ""));
            assert_eq!(a.model, "Pixel 8");
        }
    }

    #[test]
    fn debug_hides_the_stable_id() {
        let text = format!("{:?}", descriptor("super-secret-id"));
        assert!(!text.contains("super-secret-id"));
    }
}
