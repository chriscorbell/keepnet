//! The OS user the agent runs as.

use std::path::PathBuf;

/// True when running as root (effective uid 0) on Unix, or with an elevated
/// Administrator token on Windows.
pub fn is_elevated() -> bool {
    imp::is_elevated()
}

/// The current user's login name: the passwd entry of the effective uid on
/// Unix (falling back to `$USER`, for example in a container whose uid has no
/// entry), the account name of the process token on Windows (never an
/// environment variable: a remote shell can set those to anything).
pub fn user_name() -> Option<String> {
    let name = imp::user_name();
    #[cfg(not(windows))]
    let name = name.or_else(|| std::env::var("USER").ok().filter(|v| !v.trim().is_empty()));
    name
}

/// A Windows account: its domain (for a local account, the computer name) and
/// its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// The domain or computer name; `None` when the system reports none.
    pub domain: Option<String>,
    /// The account name without the domain.
    pub name: String,
}

impl Account {
    /// An account from the two strings `LookupAccountSidW` returns (an empty
    /// domain counts as none).
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    fn from_parts(domain: String, name: String) -> Self {
        Account {
            domain: Some(domain).filter(|d| !d.trim().is_empty()),
            name,
        }
    }

    /// `DOMAIN\\name`, or the bare name when there is no domain.
    pub fn qualified(&self) -> String {
        qualify(self.domain.as_deref(), Some(&self.name))
    }
}

/// The account this process runs as, read from its token's SID with
/// `LookupAccountSidW` (Windows). The domain of a local account is the
/// computer name.
#[cfg(windows)]
pub fn current_account() -> std::io::Result<Account> {
    imp::current_account()
}

/// The name for a command that grants access to this user: `DOMAIN\\name` on
/// Windows (read from the process token, so a local account carries the
/// computer name), the plain name elsewhere. With no name at all (or when the
/// token can't be read) this is a placeholder to replace.
pub fn qualified_user_name() -> String {
    #[cfg(windows)]
    {
        match current_account() {
            Ok(account) => account.qualified(),
            Err(_) => qualify(None, None),
        }
    }
    #[cfg(not(windows))]
    {
        qualify(None, user_name().as_deref())
    }
}

fn qualify(domain: Option<&str>, name: Option<&str>) -> String {
    match (domain, name) {
        (Some(domain), Some(name)) => format!("{domain}\\{name}"),
        (None, Some(name)) => name.to_string(),
        (_, None) => "<your user name>".to_string(),
    }
}

/// Who a running process is, read from its token (Windows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessUser {
    /// `DOMAIN\\name`; for a local account the domain is the computer name.
    pub qualified_name: String,
    /// The token is elevated (an administrator's full token).
    pub elevated: bool,
    /// The mandatory integrity level: `low`, `medium`, `medium-plus`, `high` or
    /// `system`; `None` when it can't be read.
    pub integrity: Option<&'static str>,
}

/// The user of process `pid`, when it is a keepnet process (its image name
/// starts with `keepnet`) that this user may query. Windows only; `None`
/// elsewhere, and when the process is gone, isn't keepnet's or can't be
/// opened.
pub fn process_user(pid: u32) -> Option<ProcessUser> {
    imp::process_user(pid)
}

/// The integrity level name for the last sub-authority (RID) of a token's
/// mandatory label SID: below `0x2000` is `low`, `0x2000` is `medium`,
/// `0x2100` is `medium-plus`, `0x3000` is `high`, and `0x4000` and above is
/// `system`. RIDs between the named steps belong to the step below them.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn integrity_level(rid: u32) -> &'static str {
    match rid {
        0..0x2000 => "low",
        0x2000..0x2100 => "medium",
        0x2100..0x3000 => "medium-plus",
        0x3000..0x4000 => "high",
        _ => "system",
    }
}

/// Whether an executable path (either slash style) names a keepnet binary:
/// its file name starts with `keepnet`, ignoring case. A recycled pid usually
/// belongs to some other program, and this tells them apart.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn is_keepnet_image(path: &str) -> bool {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    file.get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("keepnet"))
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

    pub fn process_user(_pid: u32) -> Option<super::ProcessUser> {
        None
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

    /// The group name of `gid`, if it has an entry.
    pub fn name_of_gid(gid: u32) -> Option<String> {
        let mut buf = vec![0u8; 1024];
        loop {
            // SAFETY: an all-zero `group` is a valid out-parameter (plain
            // integers and null pointers).
            let mut grp: libc::group = unsafe { std::mem::zeroed() };
            let mut found: *mut libc::group = std::ptr::null_mut();
            // SAFETY: `grp`, `buf` and `found` outlive the call, and the
            // length passed is the buffer's.
            let rc = unsafe {
                libc::getgrgid_r(
                    gid as libc::gid_t,
                    &mut grp,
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
            if rc != 0 || found.is_null() || grp.gr_name.is_null() {
                return None;
            }
            // SAFETY: on success `gr_name` points to a NUL-terminated string
            // inside `buf`, which is still alive.
            let name = unsafe { std::ffi::CStr::from_ptr(grp.gr_name) };
            return name.to_str().ok().map(str::to_owned);
        }
    }
}

#[cfg(unix)]
use imp::name_of_uid;

/// The passwd name of `uid`, if the system has an entry for it.
#[cfg(unix)]
pub fn uid_name(uid: u32) -> Option<String> {
    name_of_uid(uid)
}

/// The group database name of `gid`, if the system has an entry for it.
#[cfg(unix)]
pub fn gid_name(gid: u32) -> Option<String> {
    imp::name_of_gid(gid)
}

#[cfg(windows)]
mod imp {
    use super::{Account, ProcessUser, integrity_level, is_keepnet_image};
    use std::io::{Error, Result};
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, HANDLE};
    use windows_sys::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, LookupAccountSidW, PSID,
        SID_NAME_USE, TOKEN_ELEVATION, TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
        TOKEN_USER, TokenElevation, TokenIntegrityLevel, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    /// A kernel handle, closed when dropped.
    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle is valid (a `Handle` is only built from a
            // successful open), owned by this value and closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// The query-only token of `process`.
    fn open_token(process: HANDLE) -> Result<Handle> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: `process` is a valid process handle (a pseudo handle from
        // GetCurrentProcess or one opened by the caller) and `token` is a valid
        // out-parameter.
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return Err(Error::last_os_error());
        }
        Ok(Handle(token))
    }

    /// The token of this process.
    fn current_token() -> Result<Handle> {
        // SAFETY: GetCurrentProcess returns a pseudo handle that needs no
        // closing.
        open_token(unsafe { GetCurrentProcess() })
    }

    /// The variable-size structure `class` of `token`. The `u64` elements keep
    /// the buffer 8-byte aligned, as every token structure needs; the
    /// structure starts at the first byte and may point further into the
    /// buffer (a SID), so keep the buffer alive while reading it.
    fn token_info(token: &Handle, class: TOKEN_INFORMATION_CLASS) -> Result<Vec<u64>> {
        let mut needed = 0u32;
        // SAFETY: a size query: a null buffer of length 0 is allowed and
        // reports the size needed in `needed`.
        unsafe {
            GetTokenInformation(token.0, class, std::ptr::null_mut(), 0, &mut needed);
        }
        // The size can change between the two calls (the token's groups or
        // privileges may be edited), so ask again a few times.
        for _ in 0..4 {
            if needed == 0 {
                return Err(Error::last_os_error());
            }
            let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
            let capacity = (buf.len() * 8) as u32;
            // SAFETY: `buf` holds `capacity` writable bytes, which is the
            // length passed; `token` is a valid token handle.
            let ok = unsafe {
                GetTokenInformation(
                    token.0,
                    class,
                    buf.as_mut_ptr().cast(),
                    capacity,
                    &mut needed,
                )
            };
            if ok != 0 {
                return Ok(buf);
            }
            let err = Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
                return Err(err);
            }
        }
        Err(Error::from(std::io::ErrorKind::OutOfMemory))
    }

    /// The account of a SID, by `LookupAccountSidW`.
    fn lookup_account(sid: PSID) -> Result<Account> {
        let mut name = vec![0u16; 64];
        let mut domain = vec![0u16; 64];
        for _ in 0..4 {
            let mut name_len = name.len() as u32;
            let mut domain_len = domain.len() as u32;
            let mut kind: SID_NAME_USE = 0;
            // SAFETY: `sid` is a valid SID; the two buffers are writable for
            // the lengths passed (in UTF-16 units); a null system name means
            // the local computer.
            let ok = unsafe {
                LookupAccountSidW(
                    std::ptr::null(),
                    sid,
                    name.as_mut_ptr(),
                    &mut name_len,
                    domain.as_mut_ptr(),
                    &mut domain_len,
                    &mut kind,
                )
            };
            if ok != 0 {
                // On success the lengths exclude the terminating NUL.
                name.truncate(name_len as usize);
                domain.truncate(domain_len as usize);
                return Ok(Account::from_parts(
                    String::from_utf16_lossy(&domain),
                    String::from_utf16_lossy(&name),
                ));
            }
            let err = Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
                return Err(err);
            }
            // On this failure the lengths are the sizes needed, NUL included.
            name.resize(name.len().max(name_len as usize), 0);
            domain.resize(domain.len().max(domain_len as usize), 0);
        }
        Err(Error::from(std::io::ErrorKind::OutOfMemory))
    }

    /// The account the token belongs to.
    fn token_account(token: &Handle) -> Result<Account> {
        let buf = token_info(token, TokenUser)?;
        // SAFETY: on success `buf` starts with a TOKEN_USER (8-byte aligned)
        // whose SID points into the same buffer, which is alive here.
        let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid };
        lookup_account(sid)
    }

    /// Whether the token is elevated.
    fn token_elevated(token: &Handle) -> bool {
        let Ok(buf) = token_info(token, TokenElevation) else {
            return false;
        };
        // SAFETY: on success `buf` starts with a TOKEN_ELEVATION (a u32) and
        // is at least that large.
        unsafe { (*buf.as_ptr().cast::<TOKEN_ELEVATION>()).TokenIsElevated != 0 }
    }

    /// The token's mandatory integrity level, from the last sub-authority of
    /// its label SID.
    fn token_integrity(token: &Handle) -> Option<&'static str> {
        let buf = token_info(token, TokenIntegrityLevel).ok()?;
        // SAFETY: on success `buf` starts with a TOKEN_MANDATORY_LABEL whose
        // SID points into the same buffer, which is alive here.
        let sid = unsafe { (*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid };
        // SAFETY: `sid` is a valid SID, so it has a sub-authority count.
        let count = unsafe { *GetSidSubAuthorityCount(sid) } as u32;
        if count == 0 {
            return None;
        }
        // SAFETY: the index is below the sub-authority count read above.
        let rid = unsafe { *GetSidSubAuthority(sid, count - 1) };
        Some(integrity_level(rid))
    }

    pub fn current_account() -> Result<Account> {
        token_account(&current_token()?)
    }

    pub fn user_name() -> Option<String> {
        current_account().ok().map(|account| account.name)
    }

    pub fn is_elevated() -> bool {
        current_token().is_ok_and(|token| token_elevated(&token))
    }

    /// The full path of the program `process` runs.
    fn image_path(process: &Handle) -> Option<String> {
        // The longest path Windows allows is 32,767 UTF-16 units.
        let mut buf = vec![0u16; 32_768];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` is writable for `len` units, the length passed;
        // `process` is a valid process handle with query rights.
        let ok = unsafe {
            QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
        };
        // On success `len` excludes the terminating NUL.
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }

    pub fn process_user(pid: u32) -> Option<ProcessUser> {
        // SAFETY: OpenProcess has no memory preconditions; it returns null on
        // failure.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if raw.is_null() {
            return None;
        }
        let process = Handle(raw);
        if !is_keepnet_image(&image_path(&process)?) {
            return None;
        }
        let token = open_token(process.0).ok()?;
        let account = token_account(&token).ok()?;
        Some(ProcessUser {
            qualified_name: account.qualified(),
            elevated: token_elevated(&token),
            integrity: token_integrity(&token),
        })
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

    #[test]
    fn accounts_drop_an_empty_domain() {
        let local = Account::from_parts("EXAMPLE-PC".into(), "alice".into());
        assert_eq!(local.qualified(), r"EXAMPLE-PC\alice");
        let bare = Account::from_parts(String::new(), "alice".into());
        assert_eq!(bare.domain, None);
        assert_eq!(bare.qualified(), "alice");
        let blank = Account::from_parts("  ".into(), "alice".into());
        assert_eq!(blank.domain, None);
    }

    #[test]
    fn integrity_levels_follow_the_label_rid() {
        assert_eq!(integrity_level(0), "low");
        assert_eq!(integrity_level(0x1000), "low");
        assert_eq!(integrity_level(0x1fff), "low");
        assert_eq!(integrity_level(0x2000), "medium");
        assert_eq!(integrity_level(0x20ff), "medium");
        assert_eq!(integrity_level(0x2100), "medium-plus");
        assert_eq!(integrity_level(0x2fff), "medium-plus");
        assert_eq!(integrity_level(0x3000), "high");
        assert_eq!(integrity_level(0x3fff), "high");
        assert_eq!(integrity_level(0x4000), "system");
        assert_eq!(integrity_level(0x5000), "system");
        assert_eq!(integrity_level(u32::MAX), "system");
    }

    #[test]
    fn only_keepnet_images_count() {
        assert!(is_keepnet_image(r"C:\Users\alice\keepnet-agent.exe"));
        assert!(is_keepnet_image(
            r"C:\Program Files\Keepnet\KEEPNET-agent.exe"
        ));
        assert!(is_keepnet_image("/usr/local/bin/keepnet-agent"));
        assert!(is_keepnet_image("keepnet.exe"));
        assert!(!is_keepnet_image(r"C:\Windows\System32\svchost.exe"));
        assert!(!is_keepnet_image(r"C:\keepnet\notepad.exe"));
        assert!(!is_keepnet_image(r"C:\Users\alice\keep.exe"));
        assert!(!is_keepnet_image(""));
        // A multi-byte character at the cut point must not panic.
        assert!(!is_keepnet_image("keepné.exe"));
    }

    #[cfg(unix)]
    #[test]
    fn process_users_are_windows_only() {
        assert_eq!(process_user(std::process::id()), None);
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
