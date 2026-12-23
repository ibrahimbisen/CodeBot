use std::ffi::c_void;
use std::fs::File;
use std::path::Path;

use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Security::Cryptography::{CERT_NAME_RDN_TYPE, CERT_X500_NAME_STR, CertGetNameStringW};
use windows::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE,
    WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
};
use windows::core::PCWSTR;

use super::{text_of, wide};

pub(crate) fn hash_of(path: &Path) -> Option<String> {
    hash_of_file(&File::open(path).ok()?)
}

pub(crate) fn hash_of_file(mut file: &File) -> Option<String> {
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    Some(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

fn signer_name(state: HANDLE) -> Option<String> {
    unsafe {
        let data = WTHelperProvDataFromStateData(state);
        if data.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(data, 0, false, 0);
        if signer.is_null() {
            return None;
        }
        let certificate = WTHelperGetProvCertFromChain(signer, 0);
        if certificate.is_null() || (*certificate).pCert.is_null() {
            return None;
        }
        let kind = CERT_X500_NAME_STR.0;
        let kind = Some((&raw const kind).cast::<c_void>());
        let length = CertGetNameStringW((*certificate).pCert, CERT_NAME_RDN_TYPE, 0, kind, None);
        let mut name = vec![0u16; length as usize];
        CertGetNameStringW((*certificate).pCert, CERT_NAME_RDN_TYPE, 0, kind, Some(&mut name));
        Some(text_of(&name)).filter(|name| !name.is_empty())
    }
}

pub(crate) fn publisher_of(path: &Path) -> Option<String> {
    let name = wide(path.to_str()?);
    let mut file = WINTRUST_FILE_INFO { cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32, pcwszFilePath: PCWSTR(name.as_ptr()), ..Default::default() };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let window = HWND(-1isize as *mut c_void);
    let verified = unsafe { WinVerifyTrust(window, &mut action, (&raw mut data).cast()) } == 0;
    let found = if verified { signer_name(data.hWVTStateData) } else { None };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe { WinVerifyTrust(window, &mut action, (&raw mut data).cast()) };
    found
}
