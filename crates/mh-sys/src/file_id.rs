//! File identity (for hard-link detection) and OS-recorded account home directory
//! (ignoring `HOME` / `USERPROFILE` environment overrides).

use std::path::{Path, PathBuf};

/// Unique `(volume_or_device, file_index_or_inode)` identity of an existing file.
/// Two paths with the same `file_identity` refer to the same underlying file
/// (including Windows hard links and 8.3 short names, and Unix hard links).
pub fn file_identity(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        win_file_identity(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// Whether `a` and `b` exist and refer to the same underlying file.
pub fn same_file(a: &Path, b: &Path) -> bool {
    matches!((file_identity(a), file_identity(b)), (Some(x), Some(y)) if x == y)
}

#[cfg(windows)]
fn win_file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(file: *mut c_void, info: *mut ByHandleFileInformation)
            -> i32;
    }

    let file = std::fs::File::open(path).ok()?;
    let mut info = ByHandleFileInformation::default();
    // SAFETY: `file` holds an open handle and `info` is valid for writes.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &mut info) };
    if ok == 0 {
        return None;
    }
    let idx = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
    Some((u64::from(info.volume_serial_number), idx))
}

/// The home directory recorded by the operating system for the current account,
/// ignoring `HOME` and `USERPROFILE` environment variables (an agent can set
/// those for a single command). Refuses any relative path.
pub fn os_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        win_os_home_dir().filter(|p| p.is_absolute())
    }
    #[cfg(unix)]
    {
        unix_os_home_dir().filter(|p| p.is_absolute())
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

#[cfg(windows)]
fn win_os_home_dir() -> Option<PathBuf> {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;

    const TOKEN_QUERY: u32 = 0x0008;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn CloseHandle(h: *mut c_void) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(
            process: *mut c_void,
            desired_access: u32,
            token_handle: *mut *mut c_void,
        ) -> i32;
    }

    #[link(name = "userenv")]
    extern "system" {
        fn GetUserProfileDirectoryW(
            token: *mut c_void,
            profile_dir: *mut u16,
            size: *mut u32,
        ) -> i32;
    }

    // SAFETY: standard Win32 token query; token handle is closed before returning.
    unsafe {
        let mut token: *mut c_void = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 || token.is_null() {
            return None;
        }
        let mut len: u32 = 0;
        let _ = GetUserProfileDirectoryW(token, std::ptr::null_mut(), &mut len);
        if len == 0 || len > 32_768 {
            CloseHandle(token);
            return None;
        }
        let mut buf: Vec<u16> = vec![0; len as usize];
        let ok = GetUserProfileDirectoryW(token, buf.as_mut_ptr(), &mut len);
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = OsString::from_wide(&buf[..nul]);
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }
}

#[cfg(unix)]
fn unix_os_home_dir() -> Option<PathBuf> {
    use std::ffi::{c_char, c_int, c_void, CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    #[repr(C)]
    struct Passwd {
        pw_name: *mut c_char,
        pw_passwd: *mut c_char,
        pw_uid: u32,
        pw_gid: u32,
        #[cfg(any(
            target_os = "macos",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        pw_change: isize,
        #[cfg(any(
            target_os = "macos",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        pw_class: *mut c_char,
        pw_gecos: *mut c_char,
        pw_dir: *mut c_char,
        pw_shell: *mut c_char,
        #[cfg(any(
            target_os = "macos",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        pw_expire: isize,
    }

    extern "C" {
        fn getuid() -> u32;
        fn getpwuid_r(
            uid: u32,
            pwd: *mut Passwd,
            buf: *mut c_char,
            buflen: usize,
            result: *mut *mut Passwd,
        ) -> c_int;
    }

    // SAFETY: `getpwuid_r` writes into our owned `Passwd` and `buf`.
    unsafe {
        let uid = getuid();
        let mut pwd: Passwd = std::mem::zeroed();
        let mut res: *mut Passwd = std::ptr::null_mut();
        let mut buf: Vec<u8> = vec![0; 4096];
        let rc = getpwuid_r(
            uid,
            &mut pwd,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
            &mut res,
        );
        if rc != 0 || res.is_null() || pwd.pw_dir.is_null() {
            let _ = std::ptr::null::<c_void>();
            return None;
        }
        let bytes = CStr::from_ptr(pwd.pw_dir).to_bytes();
        if bytes.is_empty() {
            None
        } else {
            Some(PathBuf::from(OsStr::from_bytes(bytes)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_home_dir_is_absolute_when_present() {
        if let Some(h) = os_home_dir() {
            assert!(h.is_absolute(), "{}", h.display());
        }
    }

    #[test]
    fn hard_link_shares_file_identity() {
        let dir = std::env::temp_dir().join(format!("mh-sys-fid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("orig.txt");
        let b = dir.join("link.txt");
        let c = dir.join("other.txt");
        std::fs::write(&a, "hello").unwrap();
        std::fs::write(&c, "hello").unwrap();
        if std::fs::hard_link(&a, &b).is_ok() {
            assert!(same_file(&a, &b));
            assert!(!same_file(&a, &c));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
