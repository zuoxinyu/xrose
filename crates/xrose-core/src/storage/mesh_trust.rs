//! Device trust stays outside SQLite, backups, settings and exportable profiles.
//! The independent config marker is a random generation, authenticated as AAD
//! by the data file. Losing either half alone must never look like first use.

use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::Path;

use chacha20poly1305::aead::Generate;

use super::Store;
use super::crypto::AUTH_OVERHEAD;
use crate::error::{Error, Result};
use crate::mcp::owner::DirectoryWriteLock;
use crate::paths::AppPaths;
use crate::util::atomic_write_private;

const VAULT: &str = "mesh-trust.bin";
const MARKER: &str = "mesh-trust.initialized";
const PREFIX: &[u8] = b"xrose:mesh-trust:v1:";
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_FILE: usize = PREFIX.len() + AUTH_OVERHEAD + size_of::<u64>() + MAX_BYTES;
type Generation = [u8; 16];

impl Store {
    /// None means first use or a locally requested, authenticated reset.
    pub(crate) fn load_mesh_trust(&self, paths: &AppPaths) -> Result<Option<(u64, Vec<u8>)>> {
        let _lock = self.lock_mesh_trust(paths)?;
        self.read_mesh_trust_locked(paths, read_marker(paths)?)
    }

    /// Compare and replace. Revision zero is reserved for explicit initialization.
    pub(crate) fn save_mesh_trust(
        &self,
        paths: &AppPaths,
        expected_revision: u64,
        bytes: &[u8],
    ) -> Result<u64> {
        if bytes.is_empty() || bytes.len() > MAX_BYTES {
            return Err(Error::other("组网信任数据为空或超过 8 MiB，未保存更改"));
        }
        let _lock = self.lock_mesh_trust(paths)?;
        let generation = read_marker(paths)?;
        let current = self
            .read_mesh_trust_locked(paths, generation)?
            .map_or(0, |(revision, _)| revision);
        if current != expected_revision {
            return Err(Error::other("组网设备权限已更改，请重新加载后再试"));
        }
        // A writer from before a reset must not match the new first revision.
        let next = if current == 0 {
            (u64::try_generate().map_err(|_| random_failed())? >> 1) + 1
        } else {
            current.checked_add(1).ok_or_else(invalid)?
        };
        self.write_mesh_trust_locked(paths, generation, next, bytes)?;
        Ok(next)
    }

    /// Local confirmation only. Publish a sealed tombstone rather than deleting
    /// both files: losing the data file later must still suspend authorization.
    pub(crate) fn reset_mesh_trust(&self, paths: &AppPaths) -> Result<()> {
        let _lock = self.lock_mesh_trust(paths)?;
        // Only this recovery path may replace an unreadable or missing marker.
        self.write_mesh_trust_locked(paths, read_marker(paths).ok().flatten(), 0, &[])
    }

    fn lock_mesh_trust(&self, paths: &AppPaths) -> Result<DirectoryWriteLock> {
        if self.db_path() != paths.database() {
            return Err(invalid());
        }
        let lock = DirectoryWriteLock::acquire(paths)
            .map_err(|_| Error::other("无法锁定组网信任库，请检查目录权限或稍后重试"))?;
        if !self.secrets.has_current_key(&paths.secrets_key()) {
            return Err(Error::other(
                "本机密钥已更改或不可用，请恢复密钥并重启 Xrose",
            ));
        }
        Ok(lock)
    }

    fn read_mesh_trust_locked(
        &self,
        paths: &AppPaths,
        generation: Option<Generation>,
    ) -> Result<Option<(u64, Vec<u8>)>> {
        let file = read_bounded(&paths.data_dir.join(VAULT), MAX_FILE)?;
        let (generation, file) = match (generation, file) {
            (None, None) => return Ok(None),
            (Some(generation), Some(file)) => (generation, file),
            _ => return Err(invalid()),
        };
        let ciphertext = file.strip_prefix(PREFIX).ok_or_else(invalid)?;
        let plaintext = self
            .secrets
            .decrypt_authenticated(&aad(paths, &generation), ciphertext)
            .map_err(|_| invalid())?;
        let (revision, body) = plaintext.split_first_chunk::<8>().ok_or_else(invalid)?;
        match (u64::from_be_bytes(*revision), body.is_empty()) {
            (0, true) => Ok(None),
            (0, false) | (_, true) => Err(invalid()),
            (revision, false) => Ok(Some((revision, body.to_vec()))),
        }
    }

    fn write_mesh_trust_locked(
        &self,
        paths: &AppPaths,
        old: Option<Generation>,
        revision: u64,
        bytes: &[u8],
    ) -> Result<()> {
        let generation = match old {
            Some(generation) if revision != 0 => generation,
            _ => Generation::try_generate().map_err(|_| random_failed())?,
        };
        let plaintext = [&revision.to_be_bytes()[..], bytes].concat();
        let sealed = self
            .secrets
            .encrypt_authenticated(&aad(paths, &generation), &plaintext);
        publish(paths, old, generation, sealed, atomic_write_private)
    }
}

fn aad(paths: &AppPaths, generation: &Generation) -> Vec<u8> {
    // Fixed purpose/version, hex instance ID and canonical data-relative name.
    // No length or context field is taken from the untrusted vault header.
    [
        PREFIX,
        paths.instance_id().as_bytes(),
        b"\0",
        VAULT.as_bytes(),
        b"\0",
        generation,
    ]
    .concat()
}

fn read_marker(paths: &AppPaths) -> Result<Option<Generation>> {
    read_bounded(&paths.config_dir.join(MARKER), size_of::<Generation>())?
        .map(|bytes| bytes.try_into().map_err(|_| invalid()))
        .transpose()
}

fn read_bounded(path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(invalid()),
    };
    if !meta.is_file() || meta.len() > limit as u64 {
        return Err(invalid());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid());
        }
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    File::open(path)
        .and_then(|f| f.take(limit as u64 + 1).read_to_end(&mut bytes))
        .map_err(|_| invalid())?;
    if bytes.len() as u64 != meta.len() {
        return Err(invalid());
    }
    Ok(Some(bytes))
}

fn publish(
    paths: &AppPaths,
    old: Option<Generation>,
    generation: Generation,
    sealed: Result<Vec<u8>>,
    write: impl Fn(&Path, &[u8]) -> Result<()>,
) -> Result<()> {
    let sealed = sealed?;
    let ciphertext = [PREFIX, &sealed].concat();
    let marker = paths.config_dir.join(MARKER);
    let changed = old != Some(generation);
    // Prepare the marker first. An interruption between the two atomic writes
    // fails closed; a normal update only replaces the vault.
    if changed {
        write(&marker, &generation).map_err(|_| write_failed())?;
    }
    if write(&paths.data_dir.join(VAULT), &ciphertext).is_err() {
        if changed {
            match old {
                Some(previous) => write(&marker, &previous).map_err(|_| invalid())?,
                None => match fs::remove_file(&marker) {
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(_) => return Err(invalid()),
                },
            }
        }
        return Err(write_failed());
    }
    Ok(())
}

fn invalid() -> Error {
    Error::other("组网信任库缺失或验证失败，请恢复原信任库和密钥，或重置信任后重新配对")
}

fn write_failed() -> Error {
    Error::other("无法保存组网信任库，请检查目录权限和可用空间后重试")
}

fn random_failed() -> Error {
    Error::other("无法生成安全随机数，请稍后重试")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    const FIXTURE: &[u8] = b"fixture-private-trust-state";

    fn setup() -> (tempfile::TempDir, AppPaths, Arc<Store>) {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        let store = Store::open(&paths).unwrap();
        (dir, paths, store)
    }

    #[test]
    fn private_vault_survives_restart_without_entering_backups() {
        let (_dir, paths, store) = setup();
        let path = paths.data_dir.join(VAULT);
        assert!(store.load_mesh_trust(&paths).unwrap().is_none());
        assert!(!path.exists() && !paths.config_dir.join(MARKER).exists());
        assert!(store.save_mesh_trust(&paths, 0, &[]).is_err());
        let rev = store.save_mesh_trust(&paths, 0, FIXTURE).unwrap();
        assert_ne!(rev, 0);
        let file = fs::read(&path).unwrap();
        assert!(file.starts_with(PREFIX));
        let backup = fs::read(store.backup_database().unwrap()).unwrap();
        let export = store.export_json_string().unwrap();
        for bytes in [file.as_slice(), backup.as_slice(), export.as_bytes()] {
            assert!(!bytes.windows(FIXTURE.len()).any(|w| w == FIXTURE));
        }
        assert!(!backup.windows(PREFIX.len()).any(|w| w == PREFIX));
        #[cfg(unix)]
        for file in [&path, &paths.config_dir.join(MARKER)] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o077, 0);
        }
        drop(store);
        let store = Store::open(&paths).unwrap();
        assert_eq!(
            store.load_mesh_trust(&paths).unwrap(),
            Some((rev, FIXTURE.to_vec()))
        );
        assert_eq!(
            store.save_mesh_trust(&paths, rev, FIXTURE).unwrap(),
            rev + 1
        );
    }

    #[test]
    fn malformed_or_misbound_vault_cannot_be_read_or_overwritten() {
        let (dir, paths, store) = setup();
        let path = paths.data_dir.join(VAULT);
        let rev = store.save_mesh_trust(&paths, 0, FIXTURE).unwrap();
        let valid = fs::read(&path).unwrap();
        let mut cases = vec![FIXTURE.to_vec(), valid[..valid.len() - 1].to_vec()];
        for index in [0, PREFIX.len() - 2, PREFIX.len(), valid.len() - 1] {
            let mut changed = valid.clone();
            changed[index] ^= 1;
            cases.push(changed);
        }
        // Seal with the same key and marker but a different local instance.
        let foreign = AppPaths::from_root(&dir.path().join("other"));
        let generation = read_marker(&paths).unwrap().unwrap();
        let record = [&rev.to_be_bytes()[..], FIXTURE].concat();
        for (context, bytes) in [
            (aad(&foreign, &generation), record),
            (aad(&paths, &generation), rev.to_be_bytes().to_vec()),
            (aad(&paths, &generation), vec![0; 9]),
        ] {
            let sealed = store
                .secrets
                .encrypt_authenticated(&context, &bytes)
                .unwrap();
            cases.push([PREFIX, &sealed].concat());
        }
        for bytes in cases {
            fs::write(&path, &bytes).unwrap();
            assert!(store.load_mesh_trust(&paths).is_err());
            assert!(store.save_mesh_trust(&paths, rev, b"change").is_err());
            assert!(store.save_mesh_trust(&paths, 0, b"change").is_err());
            assert!(fs::read(&path).unwrap() == bytes);
        }
        File::create(&path)
            .unwrap()
            .set_len(MAX_FILE as u64 + 1)
            .unwrap();
        assert!(store.load_mesh_trust(&paths).is_err());
    }

    #[test]
    fn missing_state_requires_explicit_reset_and_stale_writers_stay_invalid() {
        let (_dir, paths, store) = setup();
        let path = paths.data_dir.join(VAULT);
        let marker = paths.config_dir.join(MARKER);
        let old = store.save_mesh_trust(&paths, 0, FIXTURE).unwrap();
        let original = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(store.load_mesh_trust(&paths).is_err());
        assert!(store.save_mesh_trust(&paths, 0, FIXTURE).is_err());
        store.reset_mesh_trust(&paths).unwrap();
        assert!(store.load_mesh_trust(&paths).unwrap().is_none());
        store.save_mesh_trust(&paths, 0, b"new").unwrap();
        assert!(store.save_mesh_trust(&paths, old, FIXTURE).is_err());
        fs::write(&path, original).unwrap();
        assert!(store.load_mesh_trust(&paths).is_err());
        store.reset_mesh_trust(&paths).unwrap();
        fs::remove_file(&marker).unwrap();
        assert!(store.load_mesh_trust(&paths).is_err());
        fs::write(&marker, b"bad").unwrap();
        assert!(store.load_mesh_trust(&paths).is_err());
        store.reset_mesh_trust(&paths).unwrap();
        assert!(store.load_mesh_trust(&paths).unwrap().is_none());
    }

    #[test]
    fn only_one_writer_can_commit_the_same_revision() {
        let (_dir, paths, store) = setup();
        let rev = store.save_mesh_trust(&paths, 0, FIXTURE).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let writers = [b"A", b"B"].map(|value| {
            let store = Store::open(&paths).unwrap();
            let paths = paths.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                store
                    .save_mesh_trust(&paths, rev, value)
                    .map(|next| (next, value.to_vec()))
            })
        });
        let results = writers.map(|w| w.join().unwrap());
        let winners: Vec<_> = results.into_iter().filter_map(Result::ok).collect();
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].0, rev + 1);
        assert_eq!(
            store.load_mesh_trust(&paths).unwrap().as_ref(),
            winners.first()
        );
    }

    #[test]
    fn encryption_and_replacement_failure_preserve_the_original() {
        let (_dir, paths, store) = setup();
        let rev = store.save_mesh_trust(&paths, 0, FIXTURE).unwrap();
        let path = paths.data_dir.join(VAULT);
        let original = fs::read(&path).unwrap();
        let previous = read_marker(&paths).unwrap().unwrap();
        let mut next = previous;
        next[0] ^= 1;
        let failed = store.secrets.encrypt_authenticated(&[], FIXTURE);
        assert!(
            publish(&paths, Some(previous), next, failed, |_, _| panic!(
                "unexpected write"
            ))
            .is_err()
        );
        let sealed = store
            .secrets
            .encrypt_authenticated(&aad(&paths, &next), &0_u64.to_be_bytes());
        assert!(
            publish(&paths, Some(previous), next, sealed, |target, data| {
                if target == path {
                    return Err(write_failed());
                }
                atomic_write_private(target, data)
            })
            .is_err()
        );
        assert!(fs::read(&path).unwrap() == original);
        assert_eq!(
            store.load_mesh_trust(&paths).unwrap(),
            Some((rev, FIXTURE.to_vec()))
        );

        let (_fresh_dir, fresh_paths, fresh_store) = setup();
        let fresh_vault = fresh_paths.data_dir.join(VAULT);
        let fresh_sealed = fresh_store
            .secrets
            .encrypt_authenticated(&aad(&fresh_paths, &next), &1_u64.to_be_bytes());
        assert!(
            publish(&fresh_paths, None, next, fresh_sealed, |target, data| {
                if target == fresh_vault {
                    return Err(write_failed());
                }
                atomic_write_private(target, data)
            })
            .is_err()
        );
        assert!(!fresh_paths.config_dir.join(MARKER).exists());
        assert!(fresh_store.load_mesh_trust(&fresh_paths).unwrap().is_none());
        let init_rev = fresh_store
            .save_mesh_trust(&fresh_paths, 0, FIXTURE)
            .unwrap();
        assert_eq!(
            fresh_store.load_mesh_trust(&fresh_paths).unwrap(),
            Some((init_rev, FIXTURE.to_vec()))
        );
    }
}
