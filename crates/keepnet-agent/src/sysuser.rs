//! The OS user the agent runs as.

use std::path::PathBuf;

/// True when running as root (effective uid 0) on Unix, or with an elevated
/// Administrator token on Windows.
pub fn is_elevated() -> bool {
    imp::is_elevated()
}

/// The current user's login name: the passwd entry of the effective uid on
/// Unix (falling back to `$USER`, for example in a container whose uid has no
/// entry), `%USERNAME%` on Windows.
pub fn user_name() -> Option<String> {
    imp::user_name().or_else(|| {
        let var = if cfg!(windows) { "USERNAME" } else { "USER" };
        std::env::var(var).ok().filter(|v| !v.trim().is_empty())
    })
}

/// The name for a command that grants access to this user: `DOMAIN\\name` on
/// Windows when the domain is known (`%USERDOMAIN%` is the machine name for a
/// local account), the plain name elsewhere. Empty values count as unset; with
/// no name at all this is a placeholder to replace.
pub fn qualified_user_name() -> String {
    let domain = if cfg!(windows) {
        std::env::var("USERDOMAIN")
            .ok()
            .filter(|v| !v.trim().is_empty())
    } else {
        None
    };
    qualify(domain.as_deref(), user_name().as_deref())
}

fn qualify(domain: Option<&str>, name: Option<&str>) -> String {
    match (domain, name) {
        (Some(domain), Some(name)) => format!("{domain}\\{name}"),
        (None, Some(name)) => name.to_string(),
        (_, None) => "<your user name>".to_string(),
    }
}

/// The effective user ID.
#[cfg(unix)]
pub fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// The current user's home folder.
pub fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

#[cfg(unix)]
mod imp {
    pub fn is_elevated() -> bool {
        super::euid() == 0
    }

    pub fn user_name() -> Option<String> {
        name_of_uid(super::euid())
    }

    /// The passwd name of `uid`, if it has an entry.
    pub fn name_of_uid(uid: u32) -> Option<String> {
        let mut buf = vec![0u8; 1024];
        loop {
            // SAFETY: an all-zero `passwd` is a valid out-parameter (plain
            // integers and null pointers).
            let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
            let mut found: *mut libc::passwd = std::ptr::null_mut();
            // SAFETY: `pwd`, `buf` and `found` outlive the call, and the
            // length passed is the buffer's.
            let rc = unsafe {
                libc::getpwuid_r(
                    uid as libc::uid_t,
                    &mut pwd,
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    &mut found,
                )
            };
            if rc == libc::ERANGE && buf.len() < (1 << 20) {
                let bigger = buf.len() * 2;
                buf.resize(bigger, 0);
                continue;
            }
            if rc != 0 || found.is_null() || pwd.pw_name.is_null() {
                return None;
            }
            // SAFETY: on success `pw_name` points to a NUL-terminated string
            // inside `buf`, which is still alive.
            let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) };
            return name.to_str().ok().map(str::to_owned);
        }
    }
}

#[cfg(all(unix, test))]
use imp::name_of_uid;

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub fn user_name() -> Option<String> {
        None
    }

    pub fn is_elevated() -> bool {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: GetCurrentProcess returns a pseudo handle that needs no
        // closing; `token` is a valid out-parameter.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut returned = 0u32;
        // SAFETY: `elevation` is a TOKEN_ELEVATION and the size passed is its
        // size; `token` is the handle opened above.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                (&mut elevation as *mut TOKEN_ELEVATION).cast(),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut returned,
            )
        };
        // SAFETY: `token` was opened by OpenProcessToken and is closed once.
        unsafe { CloseHandle(token) };
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_dir_is_absolute() {
        if let Some(h) = home_dir() {
            assert!(h.is_absolute());
        }
    }

    #[test]
    fn qualified_names() {
        assert_eq!(
            qualify(Some("WORKGROUP"), Some("alice")),
            r"WORKGROUP\alice"
        );
        assert_eq!(qualify(None, Some("alice")), "alice");
        assert_eq!(qualify(Some("WORKGROUP"), None), "<your user name>");
        assert!(!qualified_user_name().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn elevation_follows_the_euid() {
        assert_eq!(is_elevated(), euid() == 0);
    }

    #[cfg(unix)]
    #[test]
    fn root_has_a_name_when_the_system_knows_it() {
        // uid 0 is "root" on every system that has a passwd entry for it.
        if let Some(name) = name_of_uid(0) {
            assert_eq!(name, "root");
        }
        // A uid with no entry gives None rather than an error.
        assert_eq!(name_of_uid(u32::MAX - 7), None);
    }
}
