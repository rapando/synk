//! Crypto and hashing for the guest page (`docs/PROTOCOL.md` §13.4), as a plain C ABI.
//!
//! No wasm-bindgen and no generated glue: the page's worker copies bytes into this
//! module's memory with [`guest_alloc`], calls one function and reads the result back.
//! Every primitive is a reviewed crate (`blake3`, `chacha20poly1305`); only the thin
//! composition is ours. Randomness is not here: the caller supplies the 24-byte nonce from
//! `crypto.getRandomValues`, so this module has no entropy source to get wrong.
//!
//! Safety contract of every `unsafe extern "C"` function: each pointer is a live
//! allocation from [`guest_alloc`] (or a handle from [`guest_hasher_new`]) of at least the
//! stated length, and the regions an output pointer names do not overlap an input.
//! The worker is the only caller.

#![allow(unsafe_code)]

use blake3::Hasher;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};

/// Nonce bytes in front of a sealed message.
pub const NONCE_LEN: usize = 24;
/// Poly1305 tag bytes at the end of a sealed message.
pub const TAG_LEN: usize = 16;

/// Returns a buffer of `len` bytes in this module's memory (never null; `len` 0 is fine).
#[unsafe(no_mangle)]
pub extern "C" fn guest_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len.max(1));
    let p = v.as_mut_ptr();
    core::mem::forget(v);
    p
}

/// Frees a buffer from [`guest_alloc`]; `len` must be the length it was asked for.
///
/// # Safety
/// `ptr` came from `guest_alloc(len)` and is not used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() {
        // SAFETY: capacity was `len.max(1)`, set by `guest_alloc`; the length is unused.
        drop(unsafe { Vec::from_raw_parts(ptr, 0, len.max(1)) });
    }
}

/// `blake3::derive_key(context, material)` into `out` (32 bytes). `context` is UTF-8.
/// Returns 0, or -1 when the context is not UTF-8.
///
/// # Safety
/// See the module's safety contract; `out` has room for 32 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_derive_key(
    ctx: *const u8,
    ctx_len: usize,
    material: *const u8,
    material_len: usize,
    out: *mut u8,
) -> i32 {
    // SAFETY: per the contract, the pointers cover the stated lengths.
    let (ctx, material) = unsafe {
        (
            core::slice::from_raw_parts(ctx, ctx_len),
            core::slice::from_raw_parts(material, material_len),
        )
    };
    let Ok(ctx) = core::str::from_utf8(ctx) else {
        return -1;
    };
    let key = blake3::derive_key(ctx, material);
    // SAFETY: `out` has room for 32 bytes.
    unsafe { core::ptr::copy_nonoverlapping(key.as_ptr(), out, 32) };
    0
}

/// `blake3::keyed_hash(key (32 bytes), data)` into `out` (32 bytes).
///
/// # Safety
/// See the module's safety contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_keyed_hash(
    key: *const u8,
    data: *const u8,
    data_len: usize,
    out: *mut u8,
) {
    // SAFETY: `key` has 32 bytes, `data` has `data_len`, `out` has room for 32.
    unsafe {
        let key = &*(key as *const [u8; 32]);
        let hash = blake3::keyed_hash(key, core::slice::from_raw_parts(data, data_len));
        core::ptr::copy_nonoverlapping(hash.as_bytes().as_ptr(), out, 32);
    }
}

/// `blake3::hash(data)` into `out` (32 bytes).
///
/// # Safety
/// See the module's safety contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_hash(data: *const u8, data_len: usize, out: *mut u8) {
    // SAFETY: as above.
    unsafe {
        let hash = blake3::hash(core::slice::from_raw_parts(data, data_len));
        core::ptr::copy_nonoverlapping(hash.as_bytes().as_ptr(), out, 32);
    }
}

/// A new streaming BLAKE3 hasher. Free it with [`guest_hasher_free`].
#[unsafe(no_mangle)]
pub extern "C" fn guest_hasher_new() -> *mut Hasher {
    Box::into_raw(Box::new(Hasher::new()))
}

/// Feeds `data` to the hasher.
///
/// # Safety
/// `hasher` is a live handle from [`guest_hasher_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_hasher_update(hasher: *mut Hasher, data: *const u8, len: usize) {
    // SAFETY: live handle, `data` has `len` bytes.
    unsafe { (*hasher).update(core::slice::from_raw_parts(data, len)) };
}

/// The hash of everything fed so far into `out` (32 bytes). The hasher stays usable.
///
/// # Safety
/// `hasher` is a live handle; `out` has room for 32 bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_hasher_finalize(hasher: *mut Hasher, out: *mut u8) {
    // SAFETY: live handle, `out` has room for 32 bytes.
    unsafe {
        let hash = (*hasher).finalize();
        core::ptr::copy_nonoverlapping(hash.as_bytes().as_ptr(), out, 32);
    }
}

/// Frees a hasher.
///
/// # Safety
/// `hasher` came from [`guest_hasher_new`] and is not used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_hasher_free(hasher: *mut Hasher) {
    if !hasher.is_null() {
        // SAFETY: created by `Box::into_raw` in `guest_hasher_new`.
        drop(unsafe { Box::from_raw(hasher) });
    }
}

/// XChaCha20-Poly1305 seal with the caller's 24-byte `nonce`: writes
/// `nonce || ciphertext || tag` (`plain_len + 40` bytes) to `out` and returns that length,
/// or -1 on failure. The caller must never reuse a nonce under one key.
///
/// # Safety
/// See the module's safety contract; `key` is 32 bytes, `nonce` 24, `out` has room for
/// `plain_len + 40`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guest_seal(
    key: *const u8,
    aad: *const u8,
    aad_len: usize,
    nonce: *const u8,
    plain: *const u8,
    plain_len: usize,
    out: *mut u8,
) -> i32 {
    // SAFETY: the pointers cover the stated lengths.
    let (key, aad, nonce, plain) = unsafe {
        (
            &*(key as *const [u8; 32]),
            core::slice::from_raw_parts(aad, aad_len),
            core::slice::from_raw_parts(nonce, NONCE_LEN),
            core::slice::from_raw_parts(plain, plain_len),
        )
    };
    let Ok(xnonce) = XNonce::try_from(nonce) else {
        return -1;
    };
    let cipher = XChaCha20Poly1305::new(key.into());
    let Ok(sealed) = cipher.encrypt(&xnonce, Payload { msg: plain, aad }) else {
        return -1;
    };
    let total = NONCE_LEN + sealed.len();
    let Ok(ret) = i32::try_from(total) else {
        return -1;
    };
    // SAFETY: `out` has room for `plain_len + 40` = `total` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(nonce.as_ptr(), out, NONCE_LEN);
        core::ptr::copy_nonoverlapping(sealed.as_ptr(), out.add(NONCE_LEN), sealed.len());
    }
    ret
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_and_hash_agree_with_the_crates() {
        let key = blake3::derive_key("ctx", b"material");
        let mut out = [0u8; 32];
        // SAFETY: valid buffers of the stated sizes.
        unsafe {
            guest_derive_key(
                b"ctx".as_ptr(),
                3,
                b"material".as_ptr(),
                8,
                out.as_mut_ptr(),
            )
        };
        assert_eq!(out, key);
        let nonce = [7u8; 24];
        let mut sealed = [0u8; 5 + 40];
        // SAFETY: as above.
        let n = unsafe {
            guest_seal(
                key.as_ptr(),
                b"aad".as_ptr(),
                3,
                nonce.as_ptr(),
                b"hello".as_ptr(),
                5,
                sealed.as_mut_ptr(),
            )
        };
        assert_eq!(n, 45);
        let cipher = XChaCha20Poly1305::new((&key).into());
        let plain = cipher
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &sealed[24..],
                    aad: b"aad",
                },
            )
            .expect("opens");
        assert_eq!(plain, b"hello");
    }
}
