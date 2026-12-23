//! Secrets in the Windows Credential Manager (generic credentials), encrypted with
//! the user's logon credentials by Windows and never written to our files.
//!
//! Target names are `CircleToSearch:<name>`; they show up under
//! „Anmeldeinformationsverwaltung › Windows-Anmeldeinformationen › Generische“.

use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
    CredReadW, CredWriteW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::{Result, StoreError};
use pilotlight_core::config::AiService;

/// Name of the OpenRouter API key. It predates the other services and keeps
/// its name, so a key stored by an older version keeps working.
pub const OPENROUTER_API_KEY: &str = "openrouter-api-key";
/// Name of the key for the OpenAI-compatible service.
pub const OPENAI_COMPATIBLE_API_KEY: &str = "openai-compatible-api-key";
/// Name of the Anthropic API key.
pub const ANTHROPIC_API_KEY: &str = "anthropic-api-key";
/// Every key the app may have stored, for a full removal.
pub const ALL_API_KEYS: [&str; 3] = [
    OPENROUTER_API_KEY,
    OPENAI_COMPATIBLE_API_KEY,
    ANTHROPIC_API_KEY,
];

/// Credential name of a service's API key.
pub fn api_key_name(service: AiService) -> &'static str {
    match service {
        AiService::OpenRouter => OPENROUTER_API_KEY,
        AiService::OpenAi => OPENAI_COMPATIBLE_API_KEY,
        AiService::Anthropic => ANTHROPIC_API_KEY,
    }
}

/// A service's API key; `None` if none or a blank one is stored.
pub fn api_key(service: AiService) -> Result<Option<String>> {
    get(api_key_name(service)).map(|v| v.filter(|k| !k.trim().is_empty()))
}

/// CRED_MAX_CREDENTIAL_BLOB_SIZE.
const MAX_BLOB_BYTES: usize = 5 * 512;

fn target(name: &str) -> Vec<u16> {
    pilotlight_core::wide(format!("{}:{name}", pilotlight_core::app::APP_ID))
}

fn is_not_found(e: &windows::core::Error) -> bool {
    e.code() == ERROR_NOT_FOUND.to_hresult()
}

/// Stores `value` under `name`, replacing an existing value.
pub fn set(name: &str, value: &str) -> Result<()> {
    // UTF-16, because that is what the Credential Manager UI writes when a user
    // edits the value there; reading stays consistent either way.
    let mut blob: Vec<u16> = value.encode_utf16().collect();
    let blob_bytes = blob.len() * 2;
    if blob_bytes > MAX_BLOB_BYTES {
        wipe(&mut blob);
        return Err(StoreError::Invalid(pilotlight_core::tr!(
            "Der Wert ist zu lang ({n} Bytes, höchstens {max})",
            "The value is too long ({n} bytes, at most {max})",
            n = blob_bytes,
            max = MAX_BLOB_BYTES
        )));
    }
    let mut target = target(name);
    let mut user = pilotlight_core::wide(pilotlight_core::app::DISPLAY_NAME);
    let cred = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_mut_ptr()),
        CredentialBlobSize: blob_bytes as u32,
        CredentialBlob: blob.as_mut_ptr().cast(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: PWSTR(user.as_mut_ptr()),
        ..Default::default()
    };
    // SAFETY: every pointer in `cred` stays valid for the duration of the call.
    let result = unsafe { CredWriteW(&cred, 0) };
    wipe(&mut blob);
    result.map_err(Into::into)
}

/// Reads the value stored under `name`; `None` if there is none.
pub fn get(name: &str) -> Result<Option<String>> {
    let target = target(name);
    let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `cred` receives a buffer owned by the system, freed with CredFree below.
    match unsafe { CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut cred) } {
        Ok(()) => {}
        Err(e) if is_not_found(&e) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    // SAFETY: on success `cred` points to a valid CREDENTIALW until CredFree.
    let value = unsafe {
        let c = &*cred;
        let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let value = decode_blob(bytes);
        CredFree(cred as *const _);
        value
    };
    Ok(Some(value))
}

/// Deletes the value stored under `name`. Returns whether there was one.
pub fn delete(name: &str) -> Result<bool> {
    let target = target(name);
    // SAFETY: plain call with a valid string.
    match unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) } {
        Ok(()) => Ok(true),
        Err(e) if is_not_found(&e) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Convenience accessors for the OpenRouter API key.
pub fn openrouter_api_key() -> Result<Option<String>> {
    get(OPENROUTER_API_KEY).map(|v| v.filter(|k| !k.trim().is_empty()))
}

pub fn set_openrouter_api_key(key: &str) -> Result<()> {
    set(OPENROUTER_API_KEY, key.trim())
}

pub fn delete_openrouter_api_key() -> Result<bool> {
    delete(OPENROUTER_API_KEY)
}

/// Values written by us are UTF-16; a value someone stored as UTF-8 with another
/// tool is accepted too. Secrets are practically never pure CJK text, so UTF-16 is
/// recognised by the zero high bytes of its ASCII/Latin characters.
fn decode_blob(bytes: &[u8]) -> String {
    let utf16 = bytes.len().is_multiple_of(2) && bytes.iter().skip(1).step_by(2).any(|b| *b == 0);
    if utf16 {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Overwrites a buffer that held a secret, so it does not linger in freed heap memory.
fn wipe(buf: &mut [u16]) {
    for unit in buf.iter_mut() {
        // SAFETY: valid, aligned pointer into the slice; volatile keeps the store alive.
        unsafe { std::ptr::write_volatile(unit, 0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Removes the test credential even if an assertion fails.
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = delete(&self.0);
        }
    }

    #[test]
    fn set_get_delete_round_trip() {
        let name = format!("test-{}", std::process::id());
        let _cleanup = Cleanup(name.clone());

        assert_eq!(get(&name).unwrap(), None);
        set(&name, "sk-or-v1-placeholder-äöü").unwrap();
        assert_eq!(
            get(&name).unwrap().as_deref(),
            Some("sk-or-v1-placeholder-äöü")
        );
        set(&name, "replaced").unwrap();
        assert_eq!(get(&name).unwrap().as_deref(), Some("replaced"));
        assert!(delete(&name).unwrap());
        assert!(!delete(&name).unwrap());
        assert_eq!(get(&name).unwrap(), None);
    }

    #[test]
    fn oversized_values_are_rejected() {
        let big = "x".repeat(MAX_BLOB_BYTES);
        assert!(matches!(
            set("test-too-big", &big),
            Err(StoreError::Invalid(_))
        ));
    }

    #[test]
    fn blobs_decode_from_utf16_and_utf8() {
        let utf16: Vec<u8> = "abc-123"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(decode_blob(&utf16), "abc-123");
        assert_eq!(decode_blob(b"abcd"), "abcd");
        assert_eq!(decode_blob(b"abc"), "abc");
        assert_eq!(decode_blob("äöü".as_bytes()), "äöü");
        let umlauts: Vec<u8> = "äöü".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode_blob(&umlauts), "äöü");
        assert_eq!(decode_blob(&[]), "");
    }
}
