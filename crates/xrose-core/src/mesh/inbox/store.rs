//! Private, per-profile worker store. Only local completion records can register
//! an item. Export uses the same open object that was hashed, never a caller path.
use super::*;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Seek},
    path::{Path, PathBuf},
};

const RETENTION: i64 = 24 * 60 * 60;
const MAX_ITEMS: usize = 128;
const MAX_BYTES: u64 = 8 * 1024 * 1024 * 1024;

struct Item {
    at: i64,
    file: files::Source,
    info: Verified,
    active: Option<(Uuid, u64)>,
}
impl Item {
    fn load(path: PathBuf, item: Uuid, at: i64) -> Result<Self> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| files::safe_name(n))
            .ok_or_else(invalid)?
            .to_owned();
        let mut file = files::Source::open(path)?;
        if file.size > MAX_BYTES {
            return Err(invalid());
        }
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; CHUNK];
        let mut size = 0;
        loop {
            let n = file.file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            if size > file.size {
                return Err(invalid());
            }
            hasher.update(&buffer[..n]);
        }
        file.check()?;
        if size != file.size {
            return Err(invalid());
        }
        Ok(Self {
            at,
            file,
            info: Verified {
                item,
                name,
                size,
                sha256: hasher.finalize().into(),
            },
            active: None,
        })
    }
}
pub(in crate::mesh) struct Store {
    incoming: PathBuf,
    vault: PathBuf,
    items: BTreeMap<Uuid, Item>,
    limit: u64,
}
fn private_child(parent: &Path, name: &str) -> Result<PathBuf> {
    files::check_path(parent, true)?;
    let dir = parent.join(name);
    let builder = fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    if let Err(e) = builder.create(&dir)
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(Error::other("无法建立隔离收件区，请检查权限和可用空间"));
    }
    files::check_path(&dir, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = dir.metadata()?;
        if m.mode() & 0o077 != 0 || m.uid() != parent.metadata()?.uid() {
            return Err(invalid());
        }
    }
    // Windows inherits the worker profile's protected DACL, never the delivery directory's.
    Ok(dir)
}
impl Store {
    pub(in crate::mesh) fn open(profile: &Path, now: i64) -> Result<Self> {
        let incoming = private_child(profile, "taildrop-incoming")?;
        let vault = private_child(profile, "taildrop-vault")?;
        let mut store = Self {
            incoming,
            vault,
            items: BTreeMap::new(),
            limit: MAX_BYTES,
        };
        for entry in fs::read_dir(&store.vault)? {
            let entry = entry?;
            let name = entry.file_name().into_string().map_err(|_| invalid())?;
            if name.ends_with(".claim") {
                continue;
            }
            let (at, id) = name.split_once('_').ok_or_else(invalid)?;
            let at = at.parse::<i64>().map_err(|_| invalid())?;
            let id = Uuid::parse_str(id).map_err(|_| invalid())?;
            files::check_path(&entry.path(), true)?;
            let mut entries = fs::read_dir(entry.path())?;
            let Some(child) = entries.next().transpose()? else {
                fs::remove_dir(entry.path())?;
                continue;
            };
            if entries.next().is_some() || store.items.contains_key(&id) {
                return Err(invalid());
            }
            files::check_path(&child.path(), false)?;
            if now.saturating_sub(at) >= RETENTION {
                fs::remove_file(child.path())?;
                fs::remove_dir(entry.path())?;
                store.clear_claim(id)?;
                continue;
            }
            if !store.fits(child.metadata()?.len()) {
                return Err(invalid());
            }
            store.items.insert(id, Item::load(child.path(), id, at)?);
        }
        // Never manufacture a completion from a stale partial download.
        for entry in fs::read_dir(&store.incoming)? {
            let path = entry?.path();
            files::check_path(&path, false)?;
            let modified = path
                .metadata()?
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| invalid())?
                .as_secs();
            if now.saturating_sub(modified as i64) >= RETENTION {
                fs::remove_file(path)?;
            }
        }
        Ok(store)
    }
    pub(in crate::mesh) fn incoming(&self) -> &Path {
        &self.incoming
    }
    pub(in crate::mesh) fn pending(&self) -> u32 {
        self.items.len() as u32
    }
    pub(in crate::mesh) fn fits(&self, bytes: u64) -> bool {
        self.items.len() < MAX_ITEMS
            && bytes
                <= self
                    .limit
                    .saturating_sub(self.items.values().map(|f| f.info.size).sum())
    }
    pub(in crate::mesh) fn register(&mut self, name: &str, size: u64, now: i64) -> Result<Uuid> {
        if !files::safe_name(name) {
            return Err(invalid());
        }
        let incoming = self.incoming.join(name);
        let file = files::Source::open(incoming.clone())?;
        if file.size != size {
            return Err(invalid());
        }
        file.check()?;
        drop(file);
        if !self.fits(size) {
            fs::remove_file(incoming)?;
            return Err(invalid());
        }
        let id = Uuid::new_v4();
        let folder = private_child(&self.vault, &format!("{now}_{id}"))?;
        let path = folder.join(name);
        if path.try_exists()? {
            return Err(invalid());
        }
        fs::rename(incoming, &path)?;
        let item = Item::load(path, id, now)?;
        if item.info.size != size {
            return Err(invalid());
        }
        self.items.insert(id, item);
        Ok(id)
    }
    fn claim(&self, id: Uuid) -> PathBuf {
        self.vault.join(format!("{id}.claim"))
    }
    fn clear_claim(&self, id: Uuid) -> Result<()> {
        if let Err(e) = fs::remove_file(self.claim(id))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
        Ok(())
    }
    fn remove(&mut self, id: Uuid) -> Result<()> {
        let Some(item) = self.items.get(&id) else {
            return Ok(());
        };
        item.file.check()?;
        let path = item.file.path.clone();
        // Windows cannot unlink an object with an active no-delete-share handle.
        self.items.remove(&id);
        fs::remove_file(&path)?;
        fs::remove_dir(path.parent().ok_or_else(invalid)?)?;
        self.clear_claim(id)
    }
    pub(in crate::mesh) fn sweep(&mut self, now: i64) -> Result<()> {
        let ids: Vec<_> = self
            .items
            .iter()
            .filter(|(_, f)| now.saturating_sub(f.at) >= RETENTION)
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.remove(id)?;
        }
        Ok(())
    }
    pub(in crate::mesh) fn process(&mut self, command: Command, now: i64) -> Result<Reply> {
        self.sweep(now)?;
        match command {
            Command::List => Ok(Reply::Entries(self.items.keys().copied().collect())),
            Command::Verify { item } => {
                let f = self.items.get(&item).ok_or_else(invalid)?;
                f.file.check()?;
                Ok(Reply::Verified(f.info.clone()))
            }
            Command::Prepare { item, operation } => {
                let claim = self.claim(item);
                let f = self.items.get_mut(&item).ok_or_else(invalid)?;
                if operation.is_nil() || f.active.is_some() {
                    return Err(invalid());
                }
                f.file.check()?;
                f.file.file.rewind()?;
                // A crash between commit and acknowledgement must not silently replay.
                let mut marker = File::create_new(claim)?;
                marker.write_all(operation.as_bytes())?;
                marker.sync_all()?;
                f.active = Some((operation, 0));
                Ok(Reply::Verified(f.info.clone()))
            }
            Command::Read {
                item,
                operation,
                offset,
            } => {
                let f = self.items.get_mut(&item).ok_or_else(invalid)?;
                if f.active != Some((operation, offset)) || offset >= f.info.size {
                    return Err(invalid());
                }
                f.file.check()?;
                let mut data = vec![0; (f.info.size - offset).min(CHUNK as u64) as usize];
                f.file.file.read_exact(&mut data)?;
                f.file.check()?;
                f.active = Some((operation, offset + data.len() as u64));
                Ok(Reply::Data(encode(&data)))
            }
            Command::Abort { item, operation } => {
                if self.items.get(&item).and_then(|f| f.active).map(|a| a.0) != Some(operation) {
                    return Err(invalid());
                }
                self.clear_claim(item)?;
                self.items.get_mut(&item).ok_or_else(invalid)?.active = None;
                Ok(Reply::Ok)
            }
            Command::Finish { item, operation } => {
                if let Some(f) = self.items.get(&item)
                    && f.active != Some((operation, f.info.size))
                {
                    return Err(invalid());
                }
                self.remove(item)?;
                Ok(Reply::Ok)
            }
            Command::Delete { item } => {
                if self.items.get(&item).is_some_and(|f| f.active.is_some()) {
                    return Err(invalid());
                }
                self.remove(item)?;
                Ok(Reply::Ok)
            }
            _ => Err(invalid()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn over_quota_and_unregistered_names_are_not_exported() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut inbox = Store::open(&root, 100).unwrap();
        inbox.limit = 3;
        fs::write(root.join("other.bin"), b"one").unwrap();
        assert!(inbox.register("../other.bin", 3, 100).is_err());
        fs::write(inbox.incoming().join("first.bin"), b"two").unwrap();
        let a = inbox.register("first.bin", 3, 100).unwrap();
        assert!(!inbox.fits(1));
        fs::write(inbox.incoming().join("next.bin"), b"three").unwrap();
        assert!(inbox.register("next.bin", 5, 100).is_err());
        assert_eq!(inbox.items.len(), 1);
        assert_eq!(fs::read(root.join("other.bin")).unwrap(), b"one");
        inbox.process(Command::Delete { item: a }, 100).unwrap();
        assert!(inbox.fits(3));
    }
}
