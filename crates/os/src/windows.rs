//! Windows calls that replace the koffi uses of the TypeScript app (see 69bec9a41:docs/rust-migration/os-services.md):
//! DPAPI (`CryptProtectData` / `CryptUnprotectData`, the wrapper of the Chromium master key in `Local State`) and
//! Credential Manager (`CredReadW`, the Claude sign-in). The window and session calls are in crates/remote
//! (`short_path`) and in the shell.
//!
//! Plain `extern "system"` declarations, like crates/remote/src/short_path.rs: no extra dependency. This module and
//! src/node_spawn/windows.rs are the only places of this crate with `unsafe`; each block has a SAFETY note. It compiles
//! on Windows only (windows_gpu.rs too: the GPU calls); the rules around it (Local State parsing, Credential Manager chunking) are plain functions in
//! `secrets.rs` that run on every platform.
#![allow(unsafe_code)]

use crate::secrets::SecretError;
use std::ffi::c_void;

#[repr(C)]
struct DataBlob {
    size: u32,
    data: *mut u8,
}

/// `CREDENTIALW` (wincred.h), field for field.
#[repr(C)]
struct Credential {
    flags: u32,
    kind: u32,
    target_name: *mut u16,
    comment: *mut u16,
    last_written: [u32; 2],
    blob_size: u32,
    blob: *mut u8,
    persist: u32,
    attribute_count: u32,
    attributes: *mut c_void,
    target_alias: *mut u16,
    user_name: *mut u16,
}

const CRED_TYPE_GENERIC: u32 = 1;
/// No prompt window: a background process must never show UI.
const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

#[link(name = "crypt32")]
unsafe extern "system" {
    fn CryptUnprotectData(
        data_in: *const DataBlob,
        description: *mut *mut u16,
        entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
    fn CryptProtectData(
        data_in: *const DataBlob,
        description: *const u16,
        entropy: *const DataBlob,
        reserved: *mut c_void,
        prompt: *mut c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn CredReadW(target: *const u16, kind: u32, flags: u32, credential: *mut *mut Credential) -> i32;
    fn CredFree(buffer: *mut c_void);
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn GlobalMemoryStatusEx(status: *mut MemoryStatus) -> i32;
    fn GetDiskFreeSpaceExW(
        directory: *const u16,
        free_bytes_available_to_caller: *mut u64,
        total_number_of_bytes: *mut u64,
        total_number_of_free_bytes: *mut u64,
    ) -> i32;
}

#[repr(C)]
#[derive(Default)]
struct MemoryStatus {
    length: u32,
    load: u32,
    total_physical: u64,
    available_physical: u64,
    total_commit: u64,
    available_commit: u64,
    total_virtual: u64,
    available_virtual: u64,
    available_extended_virtual: u64,
}

pub fn free_commit_percent() -> Option<u64> {
    let mut status = MemoryStatus { length: std::mem::size_of::<MemoryStatus>() as u32, ..MemoryStatus::default() };
    // SAFETY: `status` is a MEMORYSTATUSEX with its length set, as the call needs.
    let read = unsafe { GlobalMemoryStatusEx(&mut status) } != 0 && status.total_commit > 0;
    read.then(|| status.available_commit.saturating_mul(100) / status.total_commit)
}

/// The numbers of `GetDiskFreeSpaceExW` for the volume that holds a folder.
pub struct DiskSpace {
    pub available_to_caller: u64,
    pub total: u64,
    pub total_free: u64,
}

/// `GetDiskFreeSpaceExW` of `path` (any folder of the volume). `None` when the call fails.
pub fn disk_free_space(path: &std::path::Path) -> Option<DiskSpace> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let (mut available_to_caller, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that lives across the call; the three out pointers are valid
    // `u64` locals (ULARGE_INTEGER is a 64-bit integer).
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available_to_caller, &mut total, &mut total_free) };
    (ok != 0).then_some(DiskSpace { available_to_caller, total, total_free })
}

fn blob_of(bytes: &[u8]) -> Result<DataBlob, SecretError> {
    let size = u32::try_from(bytes.len()).map_err(|_| SecretError::Decrypt)?;
    Ok(DataBlob { size, data: bytes.as_ptr().cast_mut() })
}

/// Copies the output blob and frees it with `LocalFree`, as the DPAPI documentation says.
///
/// # Safety
/// `out` must come from a successful `CryptProtectData` / `CryptUnprotectData` call and not be freed yet.
unsafe fn take_blob(out: DataBlob) -> Vec<u8> {
    // SAFETY: on success the API gives `size` readable bytes at `data`, allocated with LocalAlloc.
    let bytes = unsafe { std::slice::from_raw_parts(out.data, out.size as usize) }.to_vec();
    // SAFETY: `data` was allocated by the API for this call and is released once.
    unsafe { LocalFree(out.data.cast()) };
    bytes
}

/// Unwraps a DPAPI blob for the current user (what Chromium does with the `Local State` master key).
pub fn dpapi_unprotect(blob: &[u8]) -> Result<Vec<u8>, SecretError> {
    let input = blob_of(blob)?;
    let mut out = DataBlob { size: 0, data: std::ptr::null_mut() };
    // SAFETY: `input` points into `blob`, which outlives the call; null pointers are allowed for the optional
    // arguments; `out` is a valid output slot.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 || out.data.is_null() {
        return Err(SecretError::Decrypt);
    }
    // SAFETY: the call succeeded, so `out` is a fresh API allocation.
    Ok(unsafe { take_blob(out) })
}

/// Wraps bytes for the current user (the reverse; used to write a `Local State` key the way Chromium does).
pub fn dpapi_protect(plain: &[u8]) -> Result<Vec<u8>, SecretError> {
    let input = blob_of(plain)?;
    let mut out = DataBlob { size: 0, data: std::ptr::null_mut() };
    // SAFETY: same as `dpapi_unprotect`.
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 || out.data.is_null() {
        return Err(SecretError::Decrypt);
    }
    // SAFETY: the call succeeded, so `out` is a fresh API allocation.
    Ok(unsafe { take_blob(out) })
}

/// Reads the blob of a generic credential (`CredReadW`, type CRED_TYPE_GENERIC). `None` when there is no such entry.
pub fn credential_read(target: &str) -> Option<Vec<u8>> {
    // No Credential Manager read in a process without the permission (`crate::system_key_store`).
    if !crate::system_key_store::system_key_store_allowed() {
        return None;
    }
    let wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    let mut credential: *mut Credential = std::ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated and outlives the call; `credential` is a valid output slot.
    let ok = unsafe { CredReadW(wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut credential) };
    if ok == 0 || credential.is_null() {
        return None;
    }
    // SAFETY: on success `credential` points to a CREDENTIALW that stays valid until `CredFree`. The blob has
    // `blob_size` readable bytes when the pointer is not null.
    unsafe {
        let entry = &*credential;
        let bytes = if entry.blob.is_null() || entry.blob_size == 0 {
            None
        } else {
            Some(std::slice::from_raw_parts(entry.blob, entry.blob_size as usize).to_vec())
        };
        CredFree(credential.cast());
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_round_trips_for_the_current_user() {
        let wrapped = dpapi_protect(b"master-key-bytes").unwrap();
        assert_ne!(wrapped, b"master-key-bytes");
        assert_eq!(dpapi_unprotect(&wrapped).unwrap(), b"master-key-bytes");
        assert!(dpapi_unprotect(b"not a dpapi blob").is_err());
    }

    #[test]
    fn a_missing_credential_is_none() {
        assert!(credential_read("codebot-os-test-target-that-does-not-exist").is_none());
    }
}
