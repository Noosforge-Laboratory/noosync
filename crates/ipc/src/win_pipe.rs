//! Named-pipe creation with an explicit security descriptor.
//!
//! With the default descriptor, a pipe made by an elevated agent (started
//! from an installer or an administrator shell) only lets elevated clients
//! write: the app started normally from the Start menu then cannot reach
//! its own agent. The descriptor here grants full access to the agent's own
//! user account (elevated or not), SYSTEM and Administrators, nobody else,
//! and labels the pipe medium integrity so a normal-level client of the same
//! user may write to it. The local token check still applies on top.

#![allow(unsafe_code)]

use std::io;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{HSTRING, PWSTR};

fn win_err(e: windows::core::Error) -> io::Error {
    io::Error::other(e.to_string())
}

/// String SID of the user this process runs as.
fn current_user_sid() -> io::Result<String> {
    // SAFETY: plain Win32 calls on this process's token; every handle and
    // buffer is owned here and released before returning.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(win_err)?;
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        // u64 storage keeps the TOKEN_USER header aligned.
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        let r = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        );
        let _ = CloseHandle(token);
        r.map_err(win_err)?;
        let user = &*buf.as_ptr().cast::<TOKEN_USER>();
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).map_err(win_err)?;
        let out = s.to_string().map_err(|e| io::Error::other(e.to_string()));
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        out
    }
}

/// SDDL for the pipe: owner user, SYSTEM and Administrators get full access;
/// medium-integrity writers are allowed.
fn sddl(user_sid: &str) -> String {
    format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user_sid})S:(ML;;NW;;;ME)")
}

/// Create one instance of the agent's pipe.
pub(crate) fn create(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    let sid = current_user_sid()?;
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the SDDL string outlives the call; `sd` is freed below.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(sddl(&sid)),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .map_err(win_err)?;
    }
    let mut attrs = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(std::mem::size_of::<SECURITY_ATTRIBUTES>()).unwrap_or(0),
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let mut opts = ServerOptions::new();
    opts.reject_remote_clients(true);
    if first {
        opts.first_pipe_instance(true);
    }
    // SAFETY: `attrs` points to a valid descriptor for the whole call.
    let r = unsafe { opts.create_with_security_attributes_raw(name, (&raw mut attrs).cast()) };
    // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    r
}

#[cfg(test)]
mod tests {
    #[test]
    fn descriptor_names_only_the_user_system_and_admins() {
        let s = super::sddl("S-1-5-21-1-2-3-1001");
        assert!(s.starts_with("D:P("));
        assert!(s.contains("(A;;GA;;;S-1-5-21-1-2-3-1001)"));
        assert!(!s.contains(";WD)"), "no Everyone");
        assert!(s.ends_with("S:(ML;;NW;;;ME)"));
    }
}
