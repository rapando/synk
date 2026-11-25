# iOS platform keys: manual tests on a real iPhone

The simulator has no Secure Enclave (key creation answers `failed` "this device has no Secure Enclave"), so run these on an iPhone with Face ID and a passcode. Watch Console.app filtered to subsystem `dev.synk.synk`, category `platform-keys`: it must never show a key, signature, token, or wrapped bytes.

| # | Step | Expected |
|---|---|---|
| 1 | Fresh install, Set up: pick a username, tap Continue. | Exactly ONE Face ID prompt covers both registration signatures; registration completes. Log: "device key created in the Secure Enclave". |
| 2 | Background past the lock timeout, reopen. | One Face ID prompt; success unlocks. |
| 3 | Tap Cancel at the unlock or registration prompt. | `cancelled`: the app stays on the lock / Set up screen with no error; trying again prompts again. |
| 4 | Fail Face ID (cover the camera) until iOS offers Enter Passcode; enter it. | Passcode accepted; unlock or registration succeeds with no second prompt. |
| 5 | Settings > Face ID & Passcode: reset Face ID or add an alternate appearance; reopen. | Identity unchanged: unlock works, no re-registration. |
| 6 | Turn the passcode off; reopen Synk. | The "set a screen lock" notice (`unavailable`), no crash. Turn it back on: if the old key no longer signs, the app shows re-registration (`invalidated` / `failed`), not a crash. |
| 7 | iPhone with no passcode: fresh install, Set up. | `deviceInfo` and `deviceKey` answer `unavailable`; "set a screen lock" notice; no key created. |
| 8 | You > Reset this device, then Set up again. | `deleteDeviceKey` answers `ok`; the new registration shows one prompt and a NEW public key (different fingerprint). |
| 9 | Register, delete the app, reinstall, open. | Starts at Set up as a new device; log: "new install: removed the keys an earlier install left in the Keychain"; a new username registers. |
| 10 | Register, back up (encrypted Finder backup and iCloud), restore onto ANOTHER iPhone. | Synk's Keychain items (`dev.synk.platform-keys`) are not synced to iCloud Keychain and not restored there (ThisDeviceOnly, not synchronizable); Synk on the other phone asks to set up again. Restoring the same backup onto the SAME iPhone also starts at Set up (the install marker is excluded from backup, so restored keys are cleared). No export path exists for the device key. |
| 11 | With the phone locked, trigger a background start (if any). | Key reads answer `failed` (Keychain error -25308, `WhenUnlockedThisDeviceOnly`), never a crash; normal once unlocked. |
| 12 | `deviceInfo` identity: note `stableId` (debug-print only locally, never commit it), then delete the app, reinstall, open Synk and read it again. | Same `stableId` after delete + reinstall (separate Keychain item `dev.synk.platform-keys.stable-id`, exempt from the new-install cleanup of test 9, which still clears the device and wrapping keys). `model` like `iPhone15,2`, `osVersion` like `iOS 18.1`, `platform` `ios`. Restoring onto ANOTHER iPhone gives a different id. |
