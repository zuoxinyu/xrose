use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result, io_context};
use crate::paths::AppPaths;
use crate::util::{atomic_write_private, now_unix};

/// Exclusive process lease in `paths.instances_dir()` proving an active Xrose
/// instance owns this home directory.
#[derive(Debug)]
pub struct InstanceLease {
    file: File,
    path: PathBuf,
}

impl InstanceLease {
    pub fn acquire(paths: &AppPaths) -> Result<Self> {
        let dir = paths.instances_dir();
        std::fs::create_dir_all(&dir).map_err(|e| io_context(&dir, e))?;
        let name = format!(
            "instance-{}-{}.lock",
            std::process::id(),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let path = dir.join(name);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| io_context(&path, e))?;
        file.try_lock_exclusive()
            .map_err(|e| Error::other(format!("无法获取实例租约锁：{e}")))?;
        Ok(Self { file, path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceLease {
    fn drop(&mut self) {
        let _ = self.file.unlock();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Counts live processes holding an [`InstanceLease`] in `paths.instances_dir()`.
/// Never reads file contents of locked files (Windows returns `ERROR_LOCK_VIOLATION`).
pub fn count_live_instances(paths: &AppPaths) -> usize {
    let dir = paths.instances_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut live = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("lock") {
            continue;
        }
        let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
            // If opening for write is denied while another process owns it, treat as live.
            live += 1;
            continue;
        };
        match file.try_lock_exclusive() {
            Ok(()) => {
                // Stale unowned lock file; unlock and remove best-effort.
                let _ = file.unlock();
                drop(file);
                let _ = std::fs::remove_file(&path);
            }
            Err(_) => {
                live += 1;
            }
        }
    }
    live
}

#[derive(Debug)]
struct HeldWriteLock {
    file: File,
}

impl Drop for HeldWriteLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

thread_local! {
    static THREAD_WRITE_LOCKS: RefCell<HashMap<PathBuf, Weak<HeldWriteLock>>> =
        RefCell::new(HashMap::new());
}

/// Short-lived exclusive directory write lock shared between `AppService` and
/// writable `xrose-cli` commands so concurrent profile/settings edits never race.
///
/// Re-entrant on the calling thread: nested acquisitions in the same thread share
/// the active lock handle instead of deadlocking against their own file lock.
#[derive(Debug)]
pub struct DirectoryWriteLock {
    _held: Arc<HeldWriteLock>,
}

impl DirectoryWriteLock {
    pub fn acquire(paths: &AppPaths) -> Result<Self> {
        Self::acquire_with_timeout(paths, Duration::from_secs(5))
    }

    pub fn acquire_with_timeout(paths: &AppPaths, timeout: Duration) -> Result<Self> {
        std::fs::create_dir_all(&paths.runtime_dir)
            .map_err(|e| io_context(&paths.runtime_dir, e))?;
        let canonical_dir =
            std::fs::canonicalize(&paths.runtime_dir).unwrap_or_else(|_| paths.runtime_dir.clone());
        let lock_key = canonical_dir.join("xrose-write.lock");
        if let Some(held) =
            THREAD_WRITE_LOCKS.with(|locks| locks.borrow().get(&lock_key).and_then(Weak::upgrade))
        {
            return Ok(Self { _held: held });
        }

        let path = paths.runtime_dir.join("xrose-write.lock");
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| io_context(&path, e))?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => {
                    let held = Arc::new(HeldWriteLock { file });
                    THREAD_WRITE_LOCKS.with(|locks| {
                        let mut locks = locks.borrow_mut();
                        locks.retain(|_, weak| weak.strong_count() > 0);
                        locks.insert(lock_key, Arc::downgrade(&held));
                    });
                    return Ok(Self { _held: held });
                }
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => {
                    return Err(Error::other(
                        "配置文件正被另一个 Xrose 进程写入，请稍后重试",
                    ));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnerMeta {
    pub instance_id: String,
    pub pid: u32,
    pub started_at: i64,
    pub endpoint: String,
}

impl OwnerMeta {
    pub fn write(&self, paths: &AppPaths) -> Result<()> {
        let json = serde_json::to_vec_pretty(self)?;
        atomic_write_private(&paths.mcp_owner_meta_file(), &json)
    }

    pub fn read(paths: &AppPaths) -> Option<Self> {
        let raw = std::fs::read_to_string(paths.mcp_owner_meta_file()).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn remove(paths: &AppPaths) {
        let _ = std::fs::remove_file(paths.mcp_owner_meta_file());
    }
}

pub fn endpoint_display(paths: &AppPaths) -> String {
    let instance_id = paths.instance_id();
    #[cfg(windows)]
    {
        format!(r"\\.\pipe\io.xrose.mcp.{instance_id}")
    }
    #[cfg(unix)]
    {
        unix_socket_path(paths)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| format!("mcp-{instance_id}.sock"))
    }
}

#[cfg(windows)]
pub(crate) fn windows_pipe_name(paths: &AppPaths) -> String {
    format!("io.xrose.mcp.{}", paths.instance_id())
}

#[cfg(unix)]
pub fn current_euid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() }
}

#[cfg(unix)]
pub(crate) fn unix_socket_path(paths: &AppPaths) -> Result<PathBuf> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let uid = current_euid();
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join("xrose"))
        .unwrap_or_else(|| std::env::temp_dir().join(format!("xrose-uid-{uid}")));

    if let Ok(meta) = std::fs::symlink_metadata(&base) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(Error::other("MCP 本地通信目录异常（符号链接或非目录）"));
        }
        if meta.uid() != uid {
            return Err(Error::other("MCP 本地通信目录不属于当前用户"));
        }
        if (meta.mode() & 0o077) != 0 {
            std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| io_context(&base, e))?;
        }
    } else {
        std::fs::create_dir_all(&base).map_err(|e| io_context(&base, e))?;
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| io_context(&base, e))?;
    }

    Ok(base.join(format!("mcp-{}.sock", paths.instance_id())))
}

pub(crate) fn peer_matches_current_user(pid: Option<u32>, unix_euid: Option<u32>) -> bool {
    #[cfg(windows)]
    {
        let _ = unix_euid;
        pid.is_some_and(|p| crate::mesh::platform::OwnerProcess::open(p).is_ok())
    }
    #[cfg(unix)]
    {
        let _ = pid;
        unix_euid.is_some_and(|euid| euid == current_euid())
    }
}

pub fn build_owner_meta(paths: &AppPaths) -> OwnerMeta {
    OwnerMeta {
        instance_id: paths.instance_id(),
        pid: std::process::id(),
        started_at: now_unix(),
        endpoint: endpoint_display(paths),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_write_lock_is_reentrant_on_same_thread_and_blocks_other_threads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::from_root(dir.path());

        let outer = DirectoryWriteLock::acquire(&paths).expect("outer lock should succeed");
        let inner = DirectoryWriteLock::acquire(&paths)
            .expect("re-entrant same-thread lock should succeed");

        let paths_for_thread = paths.clone();
        let blocked_while_both = std::thread::spawn(move || {
            DirectoryWriteLock::acquire_with_timeout(&paths_for_thread, Duration::from_millis(80))
                .is_err()
        })
        .join()
        .expect("thread join");
        assert!(
            blocked_while_both,
            "another thread must be blocked while outer and inner guards are held"
        );

        drop(inner);

        let paths_for_thread = paths.clone();
        let blocked_while_outer = std::thread::spawn(move || {
            DirectoryWriteLock::acquire_with_timeout(&paths_for_thread, Duration::from_millis(80))
                .is_err()
        })
        .join()
        .expect("thread join");
        assert!(
            blocked_while_outer,
            "another thread must stay blocked while outer guard is still held"
        );

        drop(outer);

        let acquired_after_release = std::thread::spawn(move || {
            DirectoryWriteLock::acquire_with_timeout(&paths, Duration::from_millis(80)).is_ok()
        })
        .join()
        .expect("thread join");
        assert!(
            acquired_after_release,
            "another thread should acquire the lock once all same-thread guards drop"
        );
    }
}
