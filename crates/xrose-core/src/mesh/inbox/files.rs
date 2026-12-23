//! File objects pinned to the user's selection or to the worker's private inbox.
use super::*;
use std::{
    fs::{self, File, OpenOptions},
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

pub(super) fn safe_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !name.is_empty() && name.len() <= 255 && name.trim() == name && !name.ends_with('.')
        && !name.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        && !["COM", "LPT"].iter().any(|prefix| stem.strip_prefix(prefix).is_some_and(|n| matches!(n, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")))
}

fn changed() -> Error {
    Error::other("文件或目录不安全或已变更，请重新选择")
}
pub(super) fn check_path(path: &Path, directory: bool) -> Result<()> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(changed());
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(changed());
    }
    for p in path.ancestors() {
        let m = fs::symlink_metadata(p).map_err(|_| changed())?;
        if m.is_symlink()
            || (if directory || p != path {
                !m.is_dir()
            } else {
                !m.is_file()
            })
        {
            return Err(changed());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if m.file_attributes() & 0x400 != 0 {
                return Err(changed());
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
fn identity(f: &File) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = f.metadata()?;
    if m.is_file() && m.nlink() != 1 {
        return Err(changed());
    }
    Ok((m.dev(), m.ino()))
}

#[cfg(windows)]
fn identity(f: &File) -> Result<(u64, u64)> {
    use std::os::windows::io::{AsRawHandle, RawHandle};
    // BY_HANDLE_FILE_INFORMATION: all members are DWORD or pairs of DWORDs.
    #[repr(C)]
    #[derive(Default)]
    struct Info {
        attributes: u32,
        timestamps: [u32; 6],
        volume: u32,
        size: [u32; 2],
        links: u32,
        high: u32,
        low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: RawHandle, out: *mut Info) -> i32;
    }
    let mut info = Info::default();
    // SAFETY: the file owns the live handle, and Info has the documented C layout.
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0
        || info.attributes & 0x400 != 0
        || (info.attributes & 0x10 == 0 && info.links != 1)
    {
        return Err(changed());
    }
    Ok((
        info.volume as u64,
        (info.high as u64) << 32 | info.low as u64,
    ))
}

#[cfg(windows)]
fn private_file(path: &Path) -> std::io::Result<File> {
    use std::os::windows::{
        ffi::OsStrExt,
        io::{FromRawHandle, RawHandle},
    };
    use windows_sys::Win32::{
        Foundation::{INVALID_HANDLE_VALUE, LocalFree},
        Security::{
            Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SECURITY_ATTRIBUTES,
        },
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *const SECURITY_ATTRIBUTES,
            creation: u32,
            flags: u32,
            template: RawHandle,
        ) -> RawHandle;
    }
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // OWNER RIGHTS only, protected against inheritance from a shared delivery folder.
    // Install the DACL at creation, never after the first bytes have been written.
    let acl: Vec<u16> = "D:P(A;;FA;;;OW)".encode_utf16().chain([0]).collect();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: nul-terminated inputs; the output descriptor is owned until LocalFree.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            acl.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        // GENERIC_READ | GENERIC_WRITE, share read/delete, CREATE_NEW, NORMAL.
        let handle = CreateFileW(
            name.as_ptr(),
            0xc000_0000,
            5,
            &attributes,
            1,
            0x80,
            std::ptr::null_mut(),
        );
        let result = if handle == INVALID_HANDLE_VALUE {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(File::from_raw_handle(handle))
        };
        LocalFree(descriptor.cast());
        result
    }
}

fn open(path: &Path, directory: bool) -> Result<File> {
    check_path(path, directory)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // OPEN_REPARSE_POINT | BACKUP_SEMANTICS. Deny delete sharing while pinned.
        opts.custom_flags(0x0020_0000 | 0x0200_0000)
            .share_mode(if directory { 3 } else { 1 });
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NOFOLLOW | O_NONBLOCK: a swapped FIFO must not wedge the worker.
        #[cfg(target_os = "linux")]
        opts.custom_flags(0x20000 | 0x800);
        #[cfg(target_os = "macos")]
        opts.custom_flags(0x100 | 4);
    }
    let file = opts.open(path).map_err(|_| changed())?;
    let m = file.metadata()?;
    if if directory { !m.is_dir() } else { !m.is_file() } {
        return Err(changed());
    }
    Ok(file)
}

pub(super) struct Source {
    pub file: File,
    pub size: u64,
    pub path: PathBuf,
    modified: SystemTime,
    id: (u64, u64),
}
impl Source {
    pub fn open(path: PathBuf) -> Result<Self> {
        let file = open(&path, false)?;
        let id = identity(&file)?;
        let m = file.metadata()?;
        Ok(Self {
            file,
            path,
            id,
            size: m.len(),
            modified: m.modified()?,
        })
    }
    pub fn check(&self) -> Result<()> {
        let m = self.file.metadata()?;
        if self.size != m.len()
            || self.modified != m.modified()?
            || identity(&self.file)? != self.id
            || identity(&open(&self.path, false)?)? != self.id
        {
            return Err(changed());
        }
        Ok(())
    }
}

/// Pin this directory at approval, not after copying the bytes.
pub struct DeliveryDir {
    path: PathBuf,
    handle: File,
}
/// Pin either the destination or its parent while the prompt is pending.
pub(crate) struct Destination {
    base: DeliveryDir,
    missing: Option<PathBuf>,
}
impl Destination {
    pub(crate) fn inspect(path: &Path) -> Result<Self> {
        if path.try_exists()? {
            Ok(Self {
                base: DeliveryDir::open(path)?,
                missing: None,
            })
        } else {
            let base = DeliveryDir::open(path.parent().ok_or_else(changed)?)?;
            if !path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(safe_name)
            {
                return Err(changed());
            }
            Ok(Self {
                base,
                missing: Some(path.to_owned()),
            })
        }
    }
    pub(crate) fn confirm(self) -> Result<DeliveryDir> {
        self.base.check()?;
        let Some(path) = self.missing else {
            return Ok(self.base);
        };
        fs::create_dir(&path).map_err(|_| Error::other("无法创建目标目录，请选择可写目录"))?;
        self.base.check()?;
        DeliveryDir::open(&path)
    }
}
impl DeliveryDir {
    pub fn open(path: &Path) -> Result<Self> {
        let handle = open(path, true)?;
        identity(&handle)?;
        Ok(Self {
            path: path.to_owned(),
            handle,
        })
    }
    pub(super) fn check(&self) -> Result<()> {
        if identity(&open(&self.path, true)?)? != identity(&self.handle)? {
            return Err(changed());
        }
        Ok(())
    }
    pub(super) fn temp(&self) -> Result<tempfile::NamedTempFile> {
        self.check()?;
        #[cfg(target_os = "linux")]
        let path = {
            use std::os::fd::AsRawFd;
            PathBuf::from(format!("/proc/self/fd/{}", self.handle.as_raw_fd()))
        };
        #[cfg(not(target_os = "linux"))]
        let path = &self.path;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".xrose-");
        #[cfg(windows)]
        let created = builder.make_in(path, private_file);
        #[cfg(unix)]
        let created = builder.tempfile_in(path);
        created.map_err(|_| Error::other("无法创建私有临时文件，请检查目录权限和剩余空间"))
    }
    pub(super) fn publish(&self, tmp: tempfile::NamedTempFile, name: &str) -> Result<()> {
        self.check()?;
        if !safe_name(name) {
            return Err(changed());
        }
        let conflict = || Error::other("文件已存在或无法保存，请检查目标目录");
        #[cfg(unix)]
        {
            use std::{
                ffi::CString,
                os::{fd::AsRawFd, unix::fs::MetadataExt},
            };
            unsafe extern "C" {
                fn linkat(
                    src_fd: i32,
                    src: *const std::ffi::c_char,
                    dst_fd: i32,
                    dst: *const std::ffi::c_char,
                    flags: i32,
                ) -> i32;
            }
            let leaf = tmp.path().file_name().ok_or_else(changed)?;
            let meta = self.path.join(leaf).symlink_metadata()?;
            if !meta.is_file() || identity(tmp.as_file())? != (meta.dev(), meta.ino()) {
                return Err(changed());
            }
            // Linux can link the verified object directly; a pathname replacement
            // between the identity check and linkat cannot substitute another file.
            #[cfg(target_os = "linux")]
            let (src, flags) = (
                CString::new(format!("/proc/self/fd/{}", tmp.as_file().as_raw_fd()))
                    .map_err(|_| changed())?,
                0x400,
            );
            #[cfg(not(target_os = "linux"))]
            let (src, flags) = {
                use std::os::unix::ffi::OsStrExt;
                (CString::new(leaf.as_bytes()).map_err(|_| changed())?, 0)
            };
            let dst = CString::new(name).map_err(|_| changed())?;
            let fd = self.handle.as_raw_fd();
            // SAFETY: live file descriptors and nul-terminated paths.
            // linkat cannot replace a destination, including a dangling symlink.
            if unsafe { linkat(fd, src.as_ptr(), fd, dst.as_ptr(), flags) } != 0 {
                return Err(conflict());
            }
        }
        #[cfg(windows)]
        {
            // The directory handle denies renames. Check for a swapped temp before moving.
            use std::os::windows::fs::OpenOptionsExt;
            let probe = OpenOptions::new()
                .access_mode(0)
                .custom_flags(0x0020_0000)
                .open(tmp.path())?;
            if identity(&probe)? != identity(tmp.as_file())? {
                return Err(changed());
            }
            drop(probe);
            tmp.persist_noclobber(self.path.join(name))
                .map_err(|_| conflict())?;
        }
        Ok(())
    }
}
