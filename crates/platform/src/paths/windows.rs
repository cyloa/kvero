//! The Windows side of [`super`]: the known folders, files and folders for the user alone by
//! their access control list, and replacing a file by renaming another over it.
//!
//! "For the user alone" is a protected DACL (one that inherits nothing from the folder above)
//! with a single entry that gives the user this process runs as full access. On a folder that
//! entry is inherited by what is made inside it, so a file another library creates there (the
//! `-wal` file of a SQLite database) is the user's alone as well. The owner is left as Windows
//! sets it; the system and the administrators get no entry, as a 0600 file gives root none
//! either (they can still take the file over, as root can read it).

use std::ffi::{OsStr, OsString, c_void};
use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::APP;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED,
    ERROR_SHARING_VIOLATION, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION, AclSizeInformation, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
    GetAclInformation, GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetTokenInformation, OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_RENAME_INFO, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileRenameInfoEx, GetShortPathNameW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, OPEN_ALWAYS,
    OPEN_EXISTING, SYNCHRONIZE, SetFileInformationByHandle,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_RoamingAppData, SHGetKnownFolderPath};
use windows_sys::core::GUID;

/// The user's profile folder: `%USERPROFILE%`, which is where Windows' OpenSSH looks for
/// `.ssh`, else the profile known folder, else the root of drive C.
pub(super) fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| known_folder(&FOLDERID_Profile))
        .unwrap_or_else(|| PathBuf::from(r"C:\"))
}

/// The roaming application data folder (`%APPDATA%` as a rule), which follows the user from
/// machine to machine in a domain: the config.
pub(super) fn roaming_app_data() -> PathBuf {
    known_folder(&FOLDERID_RoamingAppData).or_else(|| env_folder("APPDATA")).unwrap_or_else(|| home().join(r"AppData\Roaming"))
}

/// The local application data folder (`%LOCALAPPDATA%` as a rule), which stays on this
/// machine: the state, the cache and the runtime folder, which hold customer data and need not
/// travel.
pub(super) fn local_app_data() -> PathBuf {
    known_folder(&FOLDERID_LocalAppData).or_else(|| env_folder("LOCALAPPDATA")).unwrap_or_else(|| home().join(r"AppData\Local"))
}

/// The token cache the Azure SDKs and Azure PowerShell share: `.IdentityService` in the local
/// application data folder ("TokenCachePersistenceOptions" on Microsoft Learn, and
/// Az.Accounts' `MsalCacheHelperProvider`).
pub(super) fn identity_service_dirs() -> Vec<PathBuf> {
    vec![local_app_data().join(".IdentityService")]
}

/// The config folder: the roaming application data folder.
pub(super) fn default_config_home() -> PathBuf {
    roaming_app_data()
}

/// `kvero\state` in the local application data folder.
pub(super) fn default_state_dir() -> PathBuf {
    local_app_data().join(APP).join("state")
}

/// `kvero\cache` in the local application data folder.
pub(super) fn default_cache_dir() -> PathBuf {
    local_app_data().join(APP).join("cache")
}

/// `kvero\run` in the local application data folder, by its short name where that has a
/// space or `%` (see [`super::runtime_dir`]).
pub(super) fn fallback_runtime_dir() -> PathBuf {
    plain_name(&local_app_data()).join(APP).join("run")
}

/// [`fallback_runtime_dir`] by its long name.
pub(super) fn fallback_runtime_dir_long() -> PathBuf {
    local_app_data().join(APP).join("run")
}

/// `\` as `/`, `C:` as `/c`, without the `\\?\` of a verbatim path (and `\\?\UNC\` as `//`).
/// A path without a rooted drive (a share's `\\server\share`, or drive-relative `C:foo`) keeps
/// all but its separators.
pub(super) fn posix_form(path: &Path) -> String {
    super::windows_posix_form(&path.display().to_string())
}

/// The named pipe of the OpenSSH agent service.
pub(super) fn system_ssh_agent() -> Option<PathBuf> {
    Some(PathBuf::from(r"\\.\pipe\openssh-ssh-agent"))
}

/// `ssh_known_hosts` and `ssh_known_hosts2` in `%ProgramData%\ssh`.
pub(super) fn system_known_hosts() -> Vec<PathBuf> {
    let data = std::env::var_os("ProgramData").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    vec![data.join("ssh").join("ssh_known_hosts"), data.join("ssh").join("ssh_known_hosts2")]
}

/// None: the roots are in a certificate store ([`crate::certs::system_roots`]).
pub(super) fn system_ca_bundles() -> Vec<PathBuf> {
    Vec::new()
}

/// No permission bits.
pub(super) fn mode(_path: &Path) -> Option<u32> {
    None
}

/// [`make_private`] for a file or folder that exists.
pub(super) fn make_existing_private(path: &Path) -> io::Result<()> {
    make_private(path, fs::metadata(path)?.is_dir())
}

/// `path` (an existing folder) without spaces or `%`: its short (8.3) name when it has either
/// and the volume keeps short names, else as it is.
pub(super) fn plain_name(path: &Path) -> PathBuf {
    let plain = |p: &Path| !p.as_os_str().to_string_lossy().contains([' ', '%']);
    if plain(path) {
        return path.to_path_buf();
    }
    let name = wide(path.as_os_str());
    let mut buf = vec![0u16; 1024];
    // SAFETY: `name` is NUL-terminated, and the call writes at most `buf.len()` units.
    let n = unsafe { GetShortPathNameW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return path.to_path_buf();
    }
    let short = PathBuf::from(OsString::from_wide(&buf[..n]));
    if plain(&short) { short } else { path.to_path_buf() }
}

fn env_folder(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// A known folder as the shell has it, which follows a folder the user or a policy moved
/// elsewhere (to a network share, say).
fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut path: *mut u16 = std::ptr::null_mut();
    // SAFETY: `id` points to a GUID that outlives the call; on return `path` holds a string the
    // shell allocated (also on failure, when it may be null), freed below with CoTaskMemFree.
    let hr = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut path) };
    let found = if hr >= 0 && !path.is_null() {
        // SAFETY: on success `path` is a NUL-terminated UTF-16 string.
        Some(PathBuf::from(unsafe { wide_to_os(path) }))
    } else {
        None
    };
    // SAFETY: `path` came from SHGetKnownFolderPath, and CoTaskMemFree takes null too.
    unsafe { CoTaskMemFree(path as *const c_void) };
    found.filter(|p| p.is_absolute())
}

/// A NUL-terminated UTF-16 string.
///
/// # Safety
///
/// `s` points to a NUL-terminated UTF-16 string.
unsafe fn wide_to_os(s: *const u16) -> OsString {
    let mut len = 0;
    // SAFETY: the caller guarantees the NUL this stops at.
    while unsafe { *s.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: the `len` units before the NUL are part of the string.
    OsString::from_wide(unsafe { std::slice::from_raw_parts(s, len) })
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn win32_error(code: u32) -> io::Error {
    io::Error::from_raw_os_error(code as i32)
}

/// Memory the system allocated with LocalAlloc, freed when this goes.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from a call whose documentation says to free it with
            // LocalFree, and nothing else frees it.
            unsafe { LocalFree(self.0) };
        }
    }
}

/// The user this process runs as, from its token.
struct User {
    /// The TOKEN_USER the token gave, with the SID it points into; `u64`s keep it aligned.
    buf: Vec<u64>,
}

impl User {
    fn current() -> io::Result<User> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo handle of the current process needs no closing; `token` receives a
        // handle closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0u32;
        // SAFETY: a first call with no buffer only reports the length needed.
        unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len) };
        let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
        // SAFETY: `buf` holds at least `len` bytes, the length the call asked for.
        let ok = unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len) };
        let err = io::Error::last_os_error();
        // SAFETY: `token` is the handle OpenProcessToken gave, closed once.
        unsafe { CloseHandle(token) };
        if ok == 0 {
            return Err(err);
        }
        Ok(User { buf })
    }

    fn sid(&self) -> PSID {
        // SAFETY: `buf` holds the TOKEN_USER GetTokenInformation wrote, aligned for it.
        unsafe { (*self.buf.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    /// The SID as text (`S-1-5-21-…`), as SDDL names it.
    fn sid_string(&self) -> io::Result<String> {
        let mut s: *mut u16 = std::ptr::null_mut();
        // SAFETY: the SID lives in `buf`, which outlives the call; `s` receives a string freed
        // with LocalFree.
        if unsafe { ConvertSidToStringSidW(self.sid(), &mut s) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _free = Local(s.cast());
        // SAFETY: on success `s` is a NUL-terminated UTF-16 string.
        Ok(unsafe { wide_to_os(s) }.to_string_lossy().into_owned())
    }
}

/// A security descriptor whose DACL gives the current user alone full access, protected from
/// what the folder above would pass down; for a folder, the entry is passed down to what is
/// made inside it.
fn private_descriptor(dir: bool) -> io::Result<Local> {
    let sid = User::current()?.sid_string()?;
    let inherit = if dir { "OICI" } else { "" };
    let sddl = wide(OsStr::new(&format!("D:P(A;{inherit};FA;;;{sid})")));
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `sddl` is NUL-terminated; `sd` receives a descriptor freed with LocalFree.
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Local(sd))
}

/// The DACL in a security descriptor; null where it has none (which grants everyone all).
///
/// # Safety
///
/// `sd` is a valid security descriptor, which the returned pointer points into.
unsafe fn dacl_of(sd: PSECURITY_DESCRIPTOR) -> io::Result<*mut ACL> {
    let (mut present, mut defaulted) = (0, 0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: `sd` is valid (the caller's promise), and the outputs are locals.
    if unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(if present == 0 { std::ptr::null_mut() } else { dacl })
}

/// Gives `path` (a file, or a folder when `dir`) the DACL of the user alone, unless it is the
/// user's alone already. The app opens one file from several threads at once (the history, at
/// start), and setting a DACL reads the descriptor and writes it back, which fails with
/// ERROR_INSUFFICIENT_BUFFER when another thread changed it in between: that is tried again.
pub(super) fn make_private(path: &Path, dir: bool) -> io::Result<()> {
    if is_private(path).unwrap_or(false) {
        return Ok(());
    }
    let mut pause = Duration::from_millis(1);
    loop {
        match set_private(path, dir) {
            Err(e) if e.raw_os_error() == Some(ERROR_INSUFFICIENT_BUFFER as i32) && pause < Duration::from_millis(100) => {
                std::thread::sleep(pause);
                pause *= 2;
            }
            done => return done,
        }
    }
}

/// [`make_private`], once.
fn set_private(path: &Path, dir: bool) -> io::Result<()> {
    let sd = private_descriptor(dir)?;
    // SAFETY: `sd` is the descriptor just made.
    let dacl = unsafe { dacl_of(sd.0) }?;
    let name = wide(path.as_os_str());
    // SAFETY: `name` is NUL-terminated and `dacl` points into `sd`, which outlives the call;
    // owner, group and SACL are left as they are (null, and not named in the flags).
    let r = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    if r != 0 { Err(win32_error(r)) } else { Ok(()) }
}

/// Opens `path` for writing as `OpenOptions::write` does, created with the DACL of the user
/// alone when it is new: given to CreateFileW, so there is no moment in which the new file has
/// the folder's DACL. `new_only` fails on a file that exists; `truncate` empties one.
pub(super) fn open_private(path: &Path, new_only: bool, truncate: bool) -> io::Result<File> {
    let sd = private_descriptor(false)?;
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: 0 };
    let name = wide(path.as_os_str());
    let disposition = if new_only { CREATE_NEW } else { OPEN_ALWAYS };
    // SAFETY: `name` is NUL-terminated, `sa` and the descriptor it points to outlive the call.
    // The share modes are those `std::fs::File` opens with, so the file behaves like one std
    // opened (it may be renamed over and removed while open).
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &sa,
            disposition,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `h` is a file handle just opened, owned by nothing else.
    let file = unsafe { File::from_raw_handle(h as RawHandle) };
    if truncate {
        file.set_len(0)?;
    }
    Ok(file)
}

/// The security descriptor of `path` (its DACL), owned.
struct Descriptor {
    sd: Local,
    dacl: *mut ACL,
}

fn descriptor(path: &Path) -> io::Result<Descriptor> {
    let name = wide(path.as_os_str());
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `name` is NUL-terminated; `sd` receives a descriptor freed with LocalFree, and
    // `dacl` points into it.
    let r = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    if r != 0 {
        return Err(win32_error(r));
    }
    Ok(Descriptor { sd: Local(sd), dacl })
}

impl Descriptor {
    /// Whether the DACL inherits nothing from the folder above.
    fn protected(&self) -> io::Result<bool> {
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: `sd` is the descriptor GetNamedSecurityInfoW gave.
        if unsafe { GetSecurityDescriptorControl(self.sd.0, &mut control, &mut revision) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(control & SE_DACL_PROTECTED != 0)
    }

    /// The entries of the DACL that grant something: each one's flags, and whether it is for
    /// the current user. `None` for a null DACL, which grants everyone everything.
    fn grants(&self) -> io::Result<Option<Vec<(u8, bool)>>> {
        if self.dacl.is_null() {
            return Ok(None);
        }
        let user = User::current()?;
        let mut info = ACL_SIZE_INFORMATION { AceCount: 0, AclBytesInUse: 0, AclBytesFree: 0 };
        // SAFETY: `dacl` points into the live descriptor; `info` is the struct the class asks.
        if unsafe {
            GetAclInformation(self.dacl, (&mut info as *mut ACL_SIZE_INFORMATION).cast(), size_of::<ACL_SIZE_INFORMATION>() as u32, AclSizeInformation)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        /// ACCESS_ALLOWED_ACE_TYPE, the plain allowing entry; the others that allow (callback,
        /// object) count as for someone else.
        const ALLOWED: u8 = 0;
        /// ACCESS_DENIED_ACE_TYPE: it takes away, so it never makes a file less private.
        const DENIED: u8 = 1;
        let mut out = Vec::new();
        for i in 0..info.AceCount {
            let mut ace: *mut c_void = std::ptr::null_mut();
            // SAFETY: `i` is below the entry count the ACL reported.
            if unsafe { GetAce(self.dacl, i, &mut ace) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: every ACE begins with an ACE_HEADER.
            let header = unsafe { *ace.cast::<ACE_HEADER>() };
            match header.AceType {
                DENIED => {}
                ALLOWED => {
                    // SAFETY: an ACCESS_ALLOWED_ACE holds its SID from `SidStart` on.
                    let sid = unsafe { (&raw mut (*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast::<c_void>() };
                    // SAFETY: both SIDs are valid for the call.
                    out.push((header.AceFlags, unsafe { EqualSid(sid, user.sid()) } != 0));
                }
                _ => out.push((header.AceFlags, false)),
            }
        }
        Ok(Some(out))
    }
}

/// Whether only the current user is granted anything on `path`. A folder also has to pass
/// that on to files and folders made inside it.
pub(super) fn is_private(path: &Path) -> io::Result<bool> {
    let dir = fs::metadata(path)?.is_dir();
    let Some(grants) = descriptor(path)?.grants()? else { return Ok(false) };
    let inherits = |flags: u8| u32::from(flags) & (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) == OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
    Ok(!grants.is_empty() && grants.iter().all(|&(_, mine)| mine) && (!dir || grants.iter().any(|&(flags, _)| inherits(flags))))
}

/// Whether the DACL of `path` inherits nothing from the folder above, for the tests.
#[cfg(test)]
pub(super) fn is_protected(path: &Path) -> io::Result<bool> {
    descriptor(path)?.protected()
}

/// Who may use a file, taken from one file to give to another: its DACL, whether that
/// inherits from the folder, and the read-only attribute.
pub(super) struct Access {
    descriptor: Descriptor,
    protected: bool,
    std: fs::Permissions,
}

pub(super) fn access(path: &Path) -> Option<Access> {
    let std = fs::metadata(path).ok()?.permissions();
    let descriptor = descriptor(path).ok()?;
    let protected = descriptor.protected().ok()?;
    Some(Access { descriptor, protected, std })
}

impl Access {
    /// Gives `file`, open at `path`, the DACL and attribute taken. An inheriting DACL is set
    /// as one: Windows then takes the inherited entries from `path`'s own folder again, which
    /// for a file made beside the one it replaces gives the same entries.
    pub(super) fn apply(&self, file: &File, path: &Path) -> io::Result<()> {
        let name = wide(path.as_os_str());
        let inherit = if self.protected { PROTECTED_DACL_SECURITY_INFORMATION } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
        // SAFETY: `name` is NUL-terminated and the DACL points into the descriptor this owns.
        let r = unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | inherit,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                self.descriptor.dacl,
                std::ptr::null(),
            )
        };
        if r != 0 {
            return Err(win32_error(r));
        }
        file.set_permissions(self.std.clone())
    }
}

/// FILE_RENAME_FLAG_REPLACE_IF_EXISTS, FILE_RENAME_FLAG_POSIX_SEMANTICS and
/// FILE_RENAME_FLAG_IGNORE_READONLY_ATTRIBUTE (Windows 10 1809), from the SDK's `winbase.h`.
const REPLACE_IF_EXISTS: u32 = 0x1;
const POSIX_SEMANTICS: u32 = 0x2;
const IGNORE_READONLY_ATTRIBUTE: u32 = 0x40;

/// How long [`replace_file`] keeps trying while another program holds the target open.
const REPLACE_PATIENCE: Duration = Duration::from_secs(2);

/// No link counts as planted by another user: Windows lets only an administrator make symbolic
/// links, or anyone in developer mode, and the folder for temporary files is the user's own.
pub(super) fn is_planted(_dir: &Path, _link: &fs::Metadata) -> io::Result<bool> {
    Ok(false)
}

/// Renames `from` over `to`, as `rename(2)` does on Unix.
///
/// With POSIX semantics (NTFS, Windows 10 1709 and later) the old file's name goes at once,
/// also while another program has it open, and a read-only target is replaced as on Unix
/// (1809 and later). Where the file system has no POSIX semantics (FAT, a network share,
/// older systems), a target that is open is refused until it is closed. Either way a target
/// that another program opened without letting others delete it (an indexer, a virus scanner,
/// an editor) is refused for as long as it is open, so a sharing violation or a denied access
/// is tried again for up to two seconds before it is the answer.
pub(super) fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    let start = std::time::Instant::now();
    let mut pause = Duration::from_millis(1);
    loop {
        match rename_once(from, to) {
            Err(e) if is_busy(&e) && start.elapsed() < REPLACE_PATIENCE => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(50));
            }
            done => return done,
        }
    }
}

fn is_busy(e: &io::Error) -> bool {
    e.raw_os_error().is_some_and(|c| [ERROR_SHARING_VIOLATION, ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION].contains(&(c as u32)))
}

fn rename_once(from: &Path, to: &Path) -> io::Result<()> {
    let to = std::path::absolute(to)?;
    let name = wide(from.as_os_str());
    // SAFETY: `name` is NUL-terminated. DELETE is the right a rename needs; the share modes let
    // others go on using the file meanwhile.
    let h = unsafe {
        CreateFileW(
            name.as_ptr(),
            DELETE | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut done = Err(win32_error(ERROR_NOT_SUPPORTED));
    for flags in [REPLACE_IF_EXISTS | POSIX_SEMANTICS | IGNORE_READONLY_ATTRIBUTE, REPLACE_IF_EXISTS | POSIX_SEMANTICS] {
        done = rename_by_handle(h, &to, flags);
        if !done.as_ref().is_err_and(unsupported) {
            break;
        }
    }
    // SAFETY: `h` is the handle opened above, closed once.
    unsafe { CloseHandle(h) };
    match done {
        Err(e) if unsupported(&e) => move_over(from, &to),
        done => done,
    }
}

/// The rename of systems and file systems without POSIX semantics: MoveFileExW, which refuses
/// a read-only target. Such a target loses its read-only attribute for the rename, as Unix
/// renames over a read-only file too, and gets it back when the rename fails.
fn move_over(from: &Path, to: &Path) -> io::Result<()> {
    let names = (wide(from.as_os_str()), wide(to.as_os_str()));
    // SAFETY: both names are NUL-terminated.
    let mv = || {
        if unsafe { MoveFileExW(names.0.as_ptr(), names.1.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    let e = match mv() {
        Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => e,
        done => return done,
    };
    let Ok(old) = fs::metadata(to).map(|m| m.permissions()) else { return Err(e) };
    if !old.readonly() {
        return Err(e);
    }
    let mut writable = old.clone();
    #[allow(clippy::permissions_set_readonly_false)] // Windows: only the attribute changes.
    writable.set_readonly(false);
    fs::set_permissions(to, writable)?;
    let done = mv();
    if done.is_err() {
        let _ = fs::set_permissions(to, old);
    }
    done
}

/// What a system or file system says to a rename flag it does not know.
fn unsupported(e: &io::Error) -> bool {
    e.raw_os_error().is_some_and(|c| [ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, ERROR_INVALID_FUNCTION].contains(&(c as u32)))
}

/// Renames the file open at `h` to `to` (absolute) with FileRenameInfoEx and `flags`.
fn rename_by_handle(h: HANDLE, to: &Path, flags: u32) -> io::Result<()> {
    let to: Vec<u16> = to.as_os_str().encode_wide().collect();
    let name_offset = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let size = name_offset + (to.len() + 1) * 2;
    // `u64`s keep the struct aligned; the name runs on past its declared one unit.
    let mut buf = vec![0u64; size.div_ceil(8)];
    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `buf` is large enough for the struct and the name with its NUL, and aligned.
    unsafe {
        (*info).Anonymous.Flags = flags;
        (*info).RootDirectory = std::ptr::null_mut();
        (*info).FileNameLength = (to.len() * 2) as u32;
        let name = (&raw mut (*info).FileName).cast::<u16>();
        std::ptr::copy_nonoverlapping(to.as_ptr(), name, to.len());
    }
    // SAFETY: `h` is open with DELETE access, and `buf` holds `size` bytes of the struct.
    if unsafe { SetFileInformationByHandle(h, FileRenameInfoEx, buf.as_ptr().cast(), size as u32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
