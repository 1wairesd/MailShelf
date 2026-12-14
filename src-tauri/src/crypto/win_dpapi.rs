//! Windows DPAPI (CryptProtectData / CryptUnprotectData) via direct crypt32
//! FFI — no windows crate dependency.
//!
//! DPAPI blobs are scoped to the current Windows user, which is exactly the
//! scope Electron's safeStorage uses. That means `master.key` files written by
//! the Electron version decrypt seamlessly here, and vice versa.

use crate::error::{AppError, Result};

/// Suppress any UI prompts from DPAPI.
const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x0000_0001;

#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[link(name = "crypt32")]
unsafe extern "C" {
    fn CryptProtectData(
        data_in: *const DataBlob,
        description: *const i8,
        entropy: *const DataBlob,
        reserved: *mut std::ffi::c_void,
        prompt_struct: *mut std::ffi::c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;

    fn CryptUnprotectData(
        data_in: *const DataBlob,
        description: *mut *mut i8,
        entropy: *const DataBlob,
        reserved: *mut std::ffi::c_void,
        prompt_struct: *mut std::ffi::c_void,
        flags: u32,
        data_out: *mut DataBlob,
    ) -> i32;

    fn LocalFree(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
}

/// Protect `data` with DPAPI. Returns the raw blob bytes.
pub fn protect(data: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() {
        return Err(AppError::Crypto("Cannot protect empty data".into()));
    }
    dpapi(data, true)
}

/// Unprotect a blob produced by [`protect`].
pub fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
    if data.is_empty() {
        return Err(AppError::Crypto("Cannot unprotect empty data".into()));
    }
    dpapi(data, false)
}

fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>> {
    // # Safety:
    // - `in_blob` points at caller-owned memory that outlives the call and is
    //   treated as read-only by both functions.
    // - `out_blob.pb_data` is allocated by DPAPI via LocalAlloc; we copy it
    //   into an owned Vec and immediately LocalFree it before returning.
    let in_blob = DataBlob {
        cb_data: data.len() as u32,
        pb_data: data.as_ptr() as *mut u8,
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };

    let ok = if protect {
        unsafe {
            CryptProtectData(
                &in_blob,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
        }
    } else {
        unsafe {
            CryptUnprotectData(
                &in_blob,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
                &mut out_blob,
            )
        }
    };

    if ok == 0 {
        let last_error = unsafe { GetLastError() };
        let what = if protect { "protect" } else { "unprotect" };
        return Err(AppError::Crypto(format!(
            "DPAPI {what} failed (code {last_error})"
        )));
    }

    let result = if out_blob.cb_data == 0 || out_blob.pb_data.is_null() {
        Vec::new()
    } else {
        // # Safety: pb_data was allocated by DPAPI and is valid until freed.
        unsafe { std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec() }
    };

    if !out_blob.pb_data.is_null() {
        unsafe {
            LocalFree(out_blob.pb_data as *mut std::ffi::c_void);
        }
    }

    Ok(result)
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "C" {
    fn GetLastError() -> u32;
}
