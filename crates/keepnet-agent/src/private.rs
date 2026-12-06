//! Owner-only files and folders.
//!
//! The agent's config holds its credential, and the status and index files sit
//! next to it. On Unix they are mode 0600 in a 0700 folder. On Windows they get
//! a protected DACL (no inherited entries) that grants only the current user.
//! [`check_private`] is the read side, used by `doctor`.

use anyhow::{Context, Result};
use std::path::Path;

/// One way a file or folder is not private, and how to fix it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivacyProblem {
    pub message: String,
    /// An exact command that fixes it.
    pub fix: String,
}

/// Creates `dir` (and parents) owner-only: 0700 on Unix, a protected
/// owner-only DACL on Windows. A folder that already exists is left alone.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    imp::create_dir(dir).with_context(|| format!("cannot create {}", dir.display()))
}

/// Creates a new owner-only file and opens it for writing (fails if the file
/// exists): mode 0600 on Unix, an owner-only DACL on Windows, applied before
/// anything is written.
pub fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    imp::open_new(path)
}

/// Tightens an existing file or folder to owner-only.
pub fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
    imp::restrict(path)
}

/// What makes `path` reachable by anyone but its owner (and, on Windows, the
/// system and Administrators). Empty: private.
pub fn check_private(path: &Path) -> std::io::Result<Vec<PrivacyProblem>> {
    imp::check(path)
}

/// Quotes `s` for a POSIX shell.
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The problems of a Unix file or folder with these attributes.
#[cfg_attr(not(any(unix, test)), allow(dead_code))]
fn unix_problems(
    path: &Path,
    is_dir: bool,
    mode: u32,
    owner_uid: u32,
    euid: u32,
    user: &str,
) -> Vec<PrivacyProblem> {
    let shown = path.display();
    let quoted = sh_quote(&path.to_string_lossy());
    let kind = if is_dir { "folder" } else { "file" };
    let mut out = Vec::new();
    if mode & 0o077 != 0 {
        out.push(PrivacyProblem {
            message: format!(
                "{kind} {shown} can be accessed by other users (mode {:03o})",
                mode & 0o777
            ),
            fix: format!("chmod {} {quoted}", if is_dir { "700" } else { "600" }),
        });
    }
    // Root reading another user's config isn't a privacy problem (root can read
    // anything); the mode bits above still count.
    if owner_uid != euid && euid != 0 {
        out.push(PrivacyProblem {
            message: format!("{kind} {shown} is owned by uid {owner_uid}, not by {user}"),
            fix: format!("sudo chown {user} {quoted}"),
        });
    }
    out
}

/// The `icacls` command that makes a Windows file or folder owner-only.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn windows_fix(path: &Path, is_dir: bool, user: &str) -> String {
    let grant = if is_dir { "(OI)(CI)F" } else { "F" };
    format!(
        "icacls \"{}\" /inheritance:r /grant:r \"{user}:{grant}\"",
        path.display()
    )
}

/// A readable name for the well-known SIDs that commonly end up in a DACL.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn describe_sid(sid: &str) -> String {
    let name = match sid {
        "S-1-1-0" => "Everyone",
        "S-1-5-11" => "Authenticated Users",
        "S-1-5-32-545" => "Users",
        "S-1-5-32-546" => "Guests",
        "S-1-5-4" => "Interactive",
        "S-1-5-2" => "Network",
        "S-1-5-32-547" => "Power Users",
        _ => return sid.to_string(),
    };
    format!("{name} ({sid})")
}

#[cfg(unix)]
mod imp {
    use super::{PrivacyProblem, unix_problems};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::path::Path;

    pub fn create_dir(dir: &Path) -> std::io::Result<()> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }

    pub fn open_new(path: &Path) -> std::io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }

    pub fn restrict(path: &Path) -> std::io::Result<()> {
        let mode = std::fs::metadata(path)?.permissions().mode();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o700))
    }

    pub fn check(path: &Path) -> std::io::Result<Vec<PrivacyProblem>> {
        let meta = std::fs::metadata(path)?;
        let euid = crate::sysuser::euid();
        let user = crate::sysuser::user_name().unwrap_or_else(|| euid.to_string());
        Ok(unix_problems(
            path,
            meta.is_dir(),
            meta.mode(),
            meta.uid(),
            euid,
            &user,
        ))
    }
}

#[cfg(windows)]
mod imp {
    use super::{PrivacyProblem, describe_sid, windows_fix};
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, EXPLICIT_ACCESS_W, GetNamedSecurityInfoW, SE_FILE_OBJECT,
        SET_ACCESS, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_USER,
    };
    use windows_sys::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation, GetLengthSid,
        GetTokenInformation, IsWellKnownSid, NO_INHERITANCE, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SUB_CONTAINERS_AND_OBJECTS_INHERIT, TOKEN_QUERY, TOKEN_USER,
        TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// `ACCESS_ALLOWED_ACE_TYPE` (winnt.h).
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    /// The CREATOR OWNER placeholder: replaced by the real owner on inherit.
    const CREATOR_OWNER_SID: &str = "S-1-3-0";

    fn os_error(code: u32) -> std::io::Error {
        std::io::Error::from_raw_os_error(code as i32)
    }

    /// A NUL-terminated UTF-16 path for the wide Windows APIs.
    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Closes a handle when dropped.
    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle came from OpenProcessToken and is closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// Frees memory the system allocated with LocalAlloc when dropped.
    struct LocalMem(*mut c_void);

    impl Drop for LocalMem {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the block was allocated by the system for us (ACL,
                // security descriptor or string) and is freed once.
                unsafe { LocalFree(self.0) };
            }
        }
    }

    /// A copy of a SID, in memory aligned for the SID structure.
    struct Sid(Vec<u64>);

    impl Sid {
        fn as_psid(&self) -> PSID {
            self.0.as_ptr().cast_mut().cast()
        }
    }

    /// The SID of the user this process runs as.
    fn current_user_sid() -> std::io::Result<Sid> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: GetCurrentProcess returns a pseudo handle that needs no
        // closing; `token` is a valid out-parameter.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let token = OwnedHandle(token);
        let mut needed = 0u32;
        // SAFETY: a size query: a null buffer of length 0 is allowed and
        // reports the size needed in `needed`.
        unsafe {
            GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return Err(std::io::Error::last_os_error());
        }
        // u64 elements keep the buffer 8-byte aligned for TOKEN_USER.
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        // SAFETY: `buf` holds at least `needed` bytes.
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: on success `buf` starts with a TOKEN_USER whose SID points
        // into the same buffer, which is alive here.
        let sid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
        // SAFETY: `sid` is a valid SID.
        let len = unsafe { GetLengthSid(sid) } as usize;
        let mut copy = vec![0u64; len.div_ceil(8)];
        // SAFETY: both ranges are `len` bytes and don't overlap.
        unsafe { std::ptr::copy_nonoverlapping(sid.cast::<u8>(), copy.as_mut_ptr().cast(), len) };
        Ok(Sid(copy))
    }

    /// Replaces the DACL of `path` with one that grants only the current user
    /// full control and doesn't inherit from the parent. For a folder the entry
    /// is inheritable, so files created inside start owner-only too.
    fn apply_owner_only(path: &Path, is_dir: bool) -> std::io::Result<()> {
        let user = current_user_sid()?;
        let mut access = EXPLICIT_ACCESS_W {
            grfAccessPermissions: FILE_ALL_ACCESS,
            grfAccessMode: SET_ACCESS,
            grfInheritance: if is_dir {
                SUB_CONTAINERS_AND_OBJECTS_INHERIT
            } else {
                NO_INHERITANCE
            },
            ..Default::default()
        };
        access.Trustee.TrusteeForm = TRUSTEE_IS_SID;
        access.Trustee.TrusteeType = TRUSTEE_IS_USER;
        // With TRUSTEE_IS_SID, `ptstrName` carries the SID pointer.
        access.Trustee.ptstrName = user.as_psid().cast();

        let mut acl: *mut ACL = std::ptr::null_mut();
        // SAFETY: one valid entry; `acl` receives a LocalAlloc'd ACL.
        let rc = unsafe { SetEntriesInAclW(1, &access, std::ptr::null(), &mut acl) };
        if rc != ERROR_SUCCESS {
            return Err(os_error(rc));
        }
        let _acl = LocalMem(acl.cast());
        let name = wide(path);
        // SAFETY: `name` is NUL-terminated and `acl` is a valid ACL. The owner,
        // group and SACL arguments are null because they aren't being set.
        let rc = unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl,
                std::ptr::null(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(os_error(rc));
        }
        Ok(())
    }

    pub fn create_dir(dir: &Path) -> std::io::Result<()> {
        // The folders this call creates, so only those are tightened.
        let mut missing: Vec<PathBuf> = Vec::new();
        for ancestor in dir.ancestors() {
            if ancestor.as_os_str().is_empty() || ancestor.exists() {
                break;
            }
            missing.push(ancestor.to_path_buf());
        }
        std::fs::create_dir_all(dir)?;
        for created in missing.iter().rev() {
            apply_owner_only(created, true)?;
        }
        Ok(())
    }

    pub fn open_new(path: &Path) -> std::io::Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        // Nothing has been written yet: tighten the empty file first.
        if let Err(e) = apply_owner_only(path, false) {
            drop(file);
            let _ = std::fs::remove_file(path);
            return Err(e);
        }
        Ok(file)
    }

    pub fn restrict(path: &Path) -> std::io::Result<()> {
        apply_owner_only(path, std::fs::metadata(path)?.is_dir())
    }

    /// The SID in `S-1-...` form.
    fn sid_string(sid: PSID) -> Option<String> {
        let mut text: *mut u16 = std::ptr::null_mut();
        // SAFETY: `sid` is a valid SID; `text` receives a LocalAlloc'd string.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return None;
        }
        let _free = LocalMem(text.cast());
        // SAFETY: on success `text` is NUL-terminated.
        let units = unsafe {
            let mut len = 0;
            while *text.add(len) != 0 {
                len += 1;
            }
            std::slice::from_raw_parts(text, len)
        };
        Some(String::from_utf16_lossy(units))
    }

    pub fn check(path: &Path) -> std::io::Result<Vec<PrivacyProblem>> {
        let is_dir = std::fs::metadata(path)?.is_dir();
        let user = current_user_sid()?;
        let name = wide(path);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `name` is NUL-terminated; only the DACL is requested, and the
        // returned `dacl` points into `descriptor`, freed after the loop.
        let rc = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut descriptor,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(os_error(rc));
        }
        let _descriptor = LocalMem(descriptor);

        let shown = path.display();
        let kind = if is_dir { "folder" } else { "file" };
        let fix = windows_fix(path, is_dir, &crate::sysuser::qualified_user_name());
        if dacl.is_null() {
            // No DACL at all means everyone has full access.
            return Ok(vec![PrivacyProblem {
                message: format!("{kind} {shown} has no access list: every user can open it"),
                fix,
            }]);
        }

        let mut info = ACL_SIZE_INFORMATION::default();
        // SAFETY: `dacl` is a valid ACL; the size passed is `info`'s.
        let ok = unsafe {
            GetAclInformation(
                dacl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut others: Vec<String> = Vec::new();
        for index in 0..info.AceCount {
            let mut ace: *mut c_void = std::ptr::null_mut();
            // SAFETY: `index` is below the ACL's entry count.
            if unsafe { GetAce(dacl, index, &mut ace) } == 0 || ace.is_null() {
                continue;
            }
            // SAFETY: every ACE starts with an ACE_HEADER.
            if unsafe { (*ace.cast::<ACE_HEADER>()).AceType } != ACCESS_ALLOWED_ACE_TYPE {
                continue;
            }
            let ace = ace.cast::<ACCESS_ALLOWED_ACE>();
            // SAFETY: for an access-allowed ACE the SID starts at `SidStart`,
            // inside the ACE the ACL owns.
            let (mask, sid) = unsafe {
                (
                    (*ace).Mask,
                    std::ptr::addr_of!((*ace).SidStart)
                        .cast_mut()
                        .cast::<c_void>(),
                )
            };
            if mask == 0 {
                continue;
            }
            // SAFETY: both are valid SIDs.
            let allowed = unsafe {
                EqualSid(sid, user.as_psid()) != 0
                    || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                    || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
            };
            if allowed {
                continue;
            }
            let text = sid_string(sid).unwrap_or_else(|| "an unknown account".into());
            if text != CREATOR_OWNER_SID && !others.contains(&text) {
                others.push(text);
            }
        }
        if others.is_empty() {
            return Ok(Vec::new());
        }
        let names: Vec<String> = others.iter().map(|s| describe_sid(s)).collect();
        Ok(vec![PrivacyProblem {
            message: format!(
                "{kind} {shown} grants access to other accounts: {}",
                names.join(", ")
            ),
            fix,
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quoting() {
        assert_eq!(sh_quote("/a b/c"), "'/a b/c'");
        assert_eq!(sh_quote("/it's"), r"'/it'\''s'");
    }

    #[test]
    fn unix_problem_rules() {
        let p = Path::new("/home/alice/.config/keepnet/agent.toml");
        assert!(unix_problems(p, false, 0o100600, 1000, 1000, "alice").is_empty());
        let loose = unix_problems(p, false, 0o100644, 1000, 1000, "alice");
        assert_eq!(loose.len(), 1);
        assert_eq!(
            loose[0].fix,
            "chmod 600 '/home/alice/.config/keepnet/agent.toml'"
        );
        assert!(loose[0].message.contains("644"), "{}", loose[0].message);
        // Group-only access counts too, and folders get 700.
        let dir = unix_problems(
            Path::new("/srv/keepnet"),
            true,
            0o40750,
            1000,
            1000,
            "alice",
        );
        assert_eq!(dir.len(), 1);
        assert_eq!(dir[0].fix, "chmod 700 '/srv/keepnet'");
        // Someone else's file, even a private one.
        let owned = unix_problems(p, false, 0o100600, 0, 1000, "alice");
        assert_eq!(owned.len(), 1);
        assert_eq!(
            owned[0].fix,
            "sudo chown alice '/home/alice/.config/keepnet/agent.toml'"
        );
        // Both problems at once.
        assert_eq!(unix_problems(p, false, 0o100666, 0, 1000, "alice").len(), 2);
        // Root reading someone else's private config is fine; loose modes still count.
        assert!(unix_problems(p, false, 0o100600, 1000, 0, "root").is_empty());
        let loose = unix_problems(p, false, 0o100644, 1000, 0, "root");
        assert_eq!(loose.len(), 1);
        assert!(loose[0].fix.starts_with("chmod 600"), "{:?}", loose[0]);
    }

    #[test]
    fn windows_fix_commands() {
        assert_eq!(
            windows_fix(
                Path::new(r"C:\Users\alice\AppData\Roaming\keepnet\agent.toml"),
                false,
                r"DESKTOP-A\alice"
            ),
            r#"icacls "C:\Users\alice\AppData\Roaming\keepnet\agent.toml" /inheritance:r /grant:r "DESKTOP-A\alice:F""#
        );
        assert_eq!(
            windows_fix(Path::new(r"C:\Users\alice\keepnet"), true, "alice"),
            r#"icacls "C:\Users\alice\keepnet" /inheritance:r /grant:r "alice:(OI)(CI)F""#
        );
    }

    #[test]
    fn well_known_sids_have_names() {
        assert_eq!(describe_sid("S-1-1-0"), "Everyone (S-1-1-0)");
        assert_eq!(describe_sid("S-1-5-32-545"), "Users (S-1-5-32-545)");
        assert_eq!(describe_sid("S-1-5-21-1-2-3-1001"), "S-1-5-21-1-2-3-1001");
    }

    #[test]
    fn created_dirs_and_files_are_private() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a").join("b");
        create_private_dir(&dir).unwrap();
        // An existing folder is left alone.
        create_private_dir(&dir).unwrap();
        assert!(check_private(&dir).unwrap().is_empty());
        let file = dir.join("x.json");
        {
            use std::io::Write;
            let mut f = open_private(&file).unwrap();
            f.write_all(b"{}").unwrap();
        }
        assert!(check_private(&file).unwrap().is_empty());
        // create_new: a second open fails.
        assert!(open_private(&file).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_modes_and_tightening() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("a").join("b");
        create_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(dir.parent().unwrap()), 0o700);
        let file = dir.join("x");
        drop(open_private(&file).unwrap());
        assert_eq!(mode(&file), 0o600);

        // A loose file is reported, with a command that fixes it.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let problems = check_private(&file).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].fix.starts_with("chmod 600 '"),
            "{:?}",
            problems[0]
        );
        restrict_to_owner(&file).unwrap();
        assert_eq!(mode(&file), 0o600);
        assert!(check_private(&file).unwrap().is_empty());

        // A loose folder likewise; the owner's execute bit survives.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(check_private(&dir).unwrap().len(), 1);
        restrict_to_owner(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);

        assert!(check_private(&tmp.path().join("missing")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_acl_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("x");
        drop(open_private(&file).unwrap());
        assert!(check_private(&file).unwrap().is_empty());
        restrict_to_owner(&file).unwrap();
        assert!(check_private(&file).unwrap().is_empty());
    }
}
