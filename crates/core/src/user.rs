//! The signed-in user, as Windows identifies them.

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    GetTokenInformation, LookupAccountSidW, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    PSID, SID_NAME_USE, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{PCWSTR, PWSTR};

/// SID of the user this process runs as, e.g. `S-1-5-21-…-1001`. Access lists grant
/// it, and the index task's name ends in it.
pub fn current_sid() -> windows::core::Result<String> {
    with_user_sid(sid_string)
}

/// The account this process runs as, `DOMAIN\name` as Windows names the token's SID
/// (`LookupAccountSidW`): `COMPUTER\name` for local and Microsoft accounts, `AzureAD\name`
/// for Microsoft Entra ID, `NETBIOSDOMAIN\name` for domain accounts. Taken from the
/// token, so whoever started the process cannot change it, unlike `USERDOMAIN` and
/// `USERNAME`, which every process inherits from its parent.
pub fn current_account() -> windows::core::Result<String> {
    with_user_sid(account_name)
}

/// SID of the owner of the kernel object behind `handle`, e.g. the process that
/// created a named pipe. The handle needs `READ_CONTROL`.
pub fn owner_sid(handle: HANDLE) -> windows::core::Result<String> {
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid out pointers; `owner` points into `sd`, freed after it is read.
    unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut sd),
        )
        .ok()?;
        let sid = sid_string(owner);
        LocalFree(Some(HLOCAL(sd.0)));
        sid
    }
}

/// Calls `f` with the SID of the user this process runs as.
fn with_user_sid<T>(
    f: impl FnOnce(PSID) -> windows::core::Result<T>,
) -> windows::core::Result<T> {
    let mut token = HANDLE::default();
    // SAFETY: own process; the token handle is closed below.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)? };
    let user = token_user(token);
    // SAFETY: opened above and not used afterwards.
    let _ = unsafe { CloseHandle(token) };
    let buf = user?;
    // SAFETY: `buf` holds the TOKEN_USER written by GetTokenInformation; its SID
    // points into `buf`, which outlives the call.
    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    f(user.User.Sid)
}

fn token_user(token: HANDLE) -> windows::core::Result<Vec<u64>> {
    let mut len = 0u32;
    // SAFETY: the first call only reports the size.
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut len) };
    // u64 elements: TOKEN_USER holds pointers and must be aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` holds `len` bytes.
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )?;
    }
    Ok(buf)
}

fn sid_string(sid: PSID) -> windows::core::Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: a valid SID; the string is freed with LocalFree.
    unsafe {
        ConvertSidToStringSidW(sid, &mut text)?;
        let s = text.to_string().unwrap_or_default();
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(s)
    }
}

fn account_name(sid: PSID) -> windows::core::Result<String> {
    let (mut name_len, mut domain_len) = (0u32, 0u32);
    let mut kind = SID_NAME_USE::default();
    // SAFETY: the first call only reports both sizes (in characters, with the null).
    let _ = unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            sid,
            None,
            &mut name_len,
            None,
            &mut domain_len,
            &mut kind,
        )
    };
    let mut name = vec![0u16; name_len.max(1) as usize];
    let mut domain = vec![0u16; domain_len.max(1) as usize];
    // SAFETY: both buffers hold the sizes passed; on success the sizes are the
    // lengths without the null.
    unsafe {
        LookupAccountSidW(
            PCWSTR::null(),
            sid,
            Some(PWSTR(name.as_mut_ptr())),
            &mut name_len,
            Some(PWSTR(domain.as_mut_ptr())),
            &mut domain_len,
            &mut kind,
        )?;
    }
    let text = |buf: &[u16], len: u32| String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
    Ok(format!(
        "{}\\{}",
        text(&domain, domain_len),
        text(&name, name_len)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_current_user_has_a_sid() {
        let sid = current_sid().unwrap();
        assert!(sid.starts_with("S-1-5-") || sid.starts_with("S-1-12-"), "{sid}");
        assert!(!sid.contains('\\') && !sid.contains(' '), "{sid}");
    }

    #[test]
    fn the_current_user_has_an_account_name() {
        let account = current_account().unwrap();
        let (domain, name) = account.split_once('\\').unwrap();
        assert!(!domain.is_empty() && !name.is_empty(), "{account}");
        // Windows sets both variables at sign-in from the same account; the case may
        // differ (domain sign-ins keep what the user typed).
        if let (Ok(d), Ok(n)) = (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
            assert!(d.eq_ignore_ascii_case(domain), "{d} / {account}");
            assert!(n.eq_ignore_ascii_case(name), "{n} / {account}");
        }
    }
}
