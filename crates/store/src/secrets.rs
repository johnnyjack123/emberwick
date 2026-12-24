//! Secrets in the Windows Credential Manager (generic credentials), encrypted with
//! the user's logon credentials by Windows and never written to our files.
//!
//! Target names are `Emberwick:<name>`; they show up under
//! „Anmeldeinformationsverwaltung › Windows-Anmeldeinformationen › Generische“.

use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW,
    CredEnumerateW, CredFree, CredReadW, CredWriteW,
};
use windows::core::{PCWSTR, PWSTR};

use crate::{Result, StoreError};

/// Name of the OpenRouter API key. It predates the provider list and keeps its
/// name, so a key stored by an older version keeps working.
pub const OPENROUTER_API_KEY: &str = "openrouter-api-key";
/// Name of the key of the OpenAI-compatible service of older versions.
pub const OPENAI_COMPATIBLE_API_KEY: &str = "openai-compatible-api-key";
/// Name of the Anthropic API key of older versions.
pub const ANTHROPIC_API_KEY: &str = "anthropic-api-key";
/// Brave Search API key (web research).
pub const BRAVE_API_KEY: &str = "web-brave-api-key";
/// Tavily API key (web research).
pub const TAVILY_API_KEY: &str = "web-tavily-api-key";
/// Password or header value for the user's SearXNG instance.
pub const SEARXNG_SECRET: &str = "web-searxng-secret";

/// Credential name of a provider's API key. The providers that the migration
/// makes from the single service of older versions keep its key names.
pub fn provider_key_name(id: &str) -> String {
    match id {
        "openrouter" => OPENROUTER_API_KEY.into(),
        "openai" => OPENAI_COMPATIBLE_API_KEY.into(),
        "anthropic" => ANTHROPIC_API_KEY.into(),
        id => {
            // Ids come from the settings file; a hand-edited one must not reach
            // another credential through odd characters.
            let safe: String = id
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                .collect();
            format!("provider-{safe}-api-key")
        }
    }
}

/// A provider's API key; `None` if none or a blank one is stored.
pub fn provider_key(id: &str) -> Result<Option<String>> {
    get(&provider_key_name(id)).map(|v| v.filter(|k| !k.trim().is_empty()))
}

/// Every value stored under the app's prefix, for a full removal: the provider
/// keys have names the uninstaller cannot know in advance.
pub fn names() -> Result<Vec<String>> {
    let prefix = format!("{}:", emberwick_core::app::APP_ID);
    let filter = emberwick_core::wide(format!("{prefix}*"));
    let mut count = 0u32;
    let mut list: *mut *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `list` receives a system-owned array of `count` pointers, freed below.
    match unsafe { CredEnumerateW(PCWSTR(filter.as_ptr()), None, &mut count, &mut list) } {
        Ok(()) => {}
        Err(e) if is_not_found(&e) => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    }
    let mut out = Vec::new();
    // SAFETY: on success `list` holds `count` valid credentials until CredFree.
    unsafe {
        for i in 0..count as usize {
            let cred = &**list.add(i);
            if cred.Type != CRED_TYPE_GENERIC {
                continue;
            }
            if let Ok(target) = cred.TargetName.to_string()
                && let Some(name) = target.strip_prefix(&prefix)
            {
                out.push(name.to_string());
            }
        }
        CredFree(list as *const _);
    }
    Ok(out)
}

/// Deletes every value stored under the app's prefix; returns how many.
pub fn delete_all() -> Result<usize> {
    let mut n = 0;
    for name in names()? {
        if delete(&name)? {
            n += 1;
        }
    }
    Ok(n)
}

/// CRED_MAX_CREDENTIAL_BLOB_SIZE.
const MAX_BLOB_BYTES: usize = 5 * 512;

fn target(name: &str) -> Vec<u16> {
    emberwick_core::wide(format!("{}:{name}", emberwick_core::app::APP_ID))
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
        return Err(StoreError::Invalid(emberwick_core::tr!(
            "Der Wert ist zu lang ({n} Bytes, höchstens {max})",
            "The value is too long ({n} bytes, at most {max})",
            n = blob_bytes,
            max = MAX_BLOB_BYTES
        )));
    }
    let mut target = target(name);
    let mut user = emberwick_core::wide(emberwick_core::app::DISPLAY_NAME);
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
        assert!(names().unwrap().contains(&name), "listed under the prefix");
        assert!(delete(&name).unwrap());
        assert!(!delete(&name).unwrap());
        assert_eq!(get(&name).unwrap(), None);
        assert!(!names().unwrap().contains(&name));
    }

    #[test]
    fn provider_keys_keep_the_names_of_older_versions() {
        assert_eq!(provider_key_name("openrouter"), OPENROUTER_API_KEY);
        assert_eq!(provider_key_name("openai"), OPENAI_COMPATIBLE_API_KEY);
        assert_eq!(provider_key_name("anthropic"), ANTHROPIC_API_KEY);
        assert_eq!(provider_key_name("openai-2"), "provider-openai-2-api-key");
        assert_eq!(provider_key_name("a:b/c"), "provider-a_b_c-api-key");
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
