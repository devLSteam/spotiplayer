//! DPAPI: Windows seals with a key that belongs to the user's account.

use std::time::Duration;

use windows::core::{Error, HRESULT, PCWSTR};
use windows::Win32::Foundation::{LocalFree, ERROR_INVALID_DATA, HLOCAL, NTE_BAD_KEY_STATE};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

use super::{Guard, Trouble};

pub struct DataProtection;

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        // Only read, although the type says otherwise.
        pbData: bytes.as_ptr().cast_mut(),
    }
}

/// Copies what Windows allocated, and frees it.
fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if out.pbData.is_null() {
        return Vec::new();
    }
    // SAFETY: the call that filled it succeeded, and nobody else has it.
    unsafe {
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        bytes
    }
}

fn is_lost(error: &Error) -> bool {
    let code: HRESULT = error.code();
    code == ERROR_INVALID_DATA.to_hresult() || code == NTE_BAD_KEY_STATE
}

impl Guard for DataProtection {
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, String> {
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: all pointers are valid during the call.
        unsafe {
            CryptProtectData(
                &blob(plain),
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(|e| e.to_string())?;
        Ok(take(out))
    }

    fn open(&self, sealed: &[u8], _patience: Duration) -> Result<Vec<u8>, Trouble> {
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: all pointers are valid during the call.
        unsafe {
            CryptUnprotectData(
                &blob(sealed),
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(|e| match is_lost(&e) {
            true => Trouble::Lost,
            false => Trouble::Later(e.to_string()),
        })?;
        Ok(take(out))
    }
}
