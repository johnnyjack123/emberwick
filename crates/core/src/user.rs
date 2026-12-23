//! The signed-in user, as Windows identifies them.

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PWSTR;

/// SID of the user this process runs as, e.g. `S-1-5-21-…-1001`. Names that must
/// differ between users signed in at the same time (fast user switching) end in
/// it, and access lists grant it.
pub fn current_sid() -> windows::core::Result<String> {
    let mut token = HANDLE::default();
    // SAFETY: own process; the token handle is closed below.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)? };
    let result = token_user_sid(token);
    // SAFETY: opened above and not used afterwards.
    let _ = unsafe { CloseHandle(token) };
    result
}

fn token_user_sid(token: HANDLE) -> windows::core::Result<String> {
    let mut len = 0u32;
    // SAFETY: the first call only reports the size.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut len) };
    // u64 elements: TOKEN_USER holds pointers and must be aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` holds `len` bytes; the string is freed with LocalFree.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let sid = text.to_string().unwrap_or_default();
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(sid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_current_user_has_a_sid() {
        let sid = current_sid().unwrap();
        assert!(sid.starts_with("S-1-5-"), "{sid}");
        assert!(!sid.contains('\\') && !sid.contains(' '), "{sid}");
    }
}
