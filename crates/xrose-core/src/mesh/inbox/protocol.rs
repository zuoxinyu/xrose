//! Authenticated, two-phase Taildrop. These messages never contain local paths,
//! credentials, grants or worker handles. The caller owns the authenticated channel.
use super::*;
use std::{collections::HashSet, io::Read, path::PathBuf};

#[derive(Clone, PartialEq, Eq)]
pub struct Binding {
    pub generation: u64,
    pub connection: Uuid,
}
impl Binding {
    fn check(&self, current: &Binding) -> Result<()> {
        if self != current || self.generation == 0 || self.connection.is_nil() {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    pub size: u64,
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub request: Uuid,
    pub batch: Uuid,
    pub entries: Vec<Entry>,
}
impl Manifest {
    pub fn validate(&self, max_count: usize, max_bytes: u64) -> Result<u64> {
        if self.request.is_nil()
            || self.batch.is_nil()
            || self.entries.is_empty()
            || self.entries.len() > max_count.min(64)
        {
            return Err(invalid());
        }
        self.entries.iter().try_fold(0u64, |total, e| {
            if !files::safe_name(&e.name) {
                return Err(invalid());
            }
            total
                .checked_add(e.size)
                .filter(|n| *n <= max_bytes.min(i64::MAX as u64))
                .ok_or_else(invalid)
        })
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub request: Uuid,
    pub batch: Uuid,
    pub names: Vec<Uuid>,
}
impl Approval {
    pub fn includes(&self, name: &str) -> bool {
        self.names.iter().any(|n| wire_name(*n) == name)
    }
    pub(crate) fn check(&self, manifest: &Manifest) -> Result<()> {
        if self.request != manifest.request
            || self.batch != manifest.batch
            || self.names.len() != manifest.entries.len()
            || self.names.iter().any(|n| n.get_version_num() != 4)
            || self.names.iter().collect::<HashSet<_>>().len() != self.names.len()
        {
            return Err(invalid());
        }
        Ok(())
    }
}
pub(super) fn wire_name(n: Uuid) -> String {
    format!("xr-{}.bin", n.simple())
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DigestEvent {
    pub request: Uuid,
    pub batch: Uuid,
    pub index: u8,
    pub name: String,
    pub bytes: u64,
    pub sha256: [u8; 32],
}

/// The unprivileged process opens the sources once; it does not read ahead.
pub struct Selection {
    binding: Binding,
    target: String,
    manifest: Manifest,
    sources: Vec<files::Source>,
}
impl Selection {
    pub fn select(
        binding: Binding,
        target: &str,
        authenticated_node: &str,
        paths: Vec<PathBuf>,
    ) -> Result<Self> {
        Self::for_request(Uuid::new_v4(), binding, target, authenticated_node, paths)
    }
    pub(crate) fn for_request(
        request: Uuid,
        binding: Binding,
        target: &str,
        authenticated_node: &str,
        paths: Vec<PathBuf>,
    ) -> Result<Self> {
        binding.check(&binding)?;
        if target.is_empty()
            || target != authenticated_node
            || target.len() > 256
            || target.chars().any(char::is_control)
            || !(1..=64).contains(&paths.len())
        {
            return Err(invalid());
        }
        let mut manifest = Manifest {
            request,
            batch: Uuid::new_v4(),
            entries: Vec::new(),
        };
        let mut sources = Vec::new();
        for path in paths {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| files::safe_name(n))
                .ok_or_else(invalid)?
                .to_owned();
            let source = files::Source::open(path)?;
            manifest.entries.push(Entry {
                name,
                size: source.size,
            });
            sources.push(source);
        }
        manifest.validate(64, u64::MAX)?;
        Ok(Self {
            binding,
            target: target.to_owned(),
            manifest,
            sources,
        })
    }
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Run off the UI thread. `check` must revalidate the local permit, connection,
    /// and selected peer. `commit` must send on that same authenticated connection.
    pub fn send(
        self,
        client: &mut Client<'_>,
        approval: Approval,
        check: impl FnMut(&str) -> Result<Binding>,
        commit: impl FnMut(&DigestEvent) -> Result<()>,
    ) -> Result<()> {
        if self.binding.generation != client.generation {
            return Err(invalid());
        }
        self.stream(client, approval, check, commit)
    }
    fn stream(
        mut self,
        worker: &mut impl Exchange,
        approval: Approval,
        mut check: impl FnMut(&str) -> Result<Binding>,
        mut commit: impl FnMut(&DigestEvent) -> Result<()>,
    ) -> Result<()> {
        let batch = self.manifest.batch;
        let recheck = |check: &mut dyn FnMut(&str) -> Result<Binding>| {
            self.binding.check(&check(&self.target)?)
        };
        approval.check(&self.manifest)?;
        for source in &self.sources {
            source.check()?;
        }
        recheck(&mut check)?;
        let result = (|| {
            worker.ok(Command::Begin {
                target: self.target.clone(),
                manifest: self.manifest.clone(),
                approval: approval.clone(),
            })?;
            let mut buf = vec![0; CHUNK];
            for (index, source) in self.sources.iter_mut().enumerate() {
                let index = index as u8;
                source.check()?;
                let mut bytes = 0u64;
                let mut hash = Sha256::new();
                loop {
                    recheck(&mut check)?;
                    let n = source.file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    if bytes + n as u64 > source.size {
                        return Err(invalid());
                    }
                    worker.ok(Command::Push {
                        batch,
                        index,
                        offset: bytes,
                        data: encode(&buf[..n]),
                    })?;
                    hash.update(&buf[..n]);
                    bytes += n as u64;
                }
                source.check()?;
                if bytes != source.size {
                    return Err(invalid());
                }
                let Reply::Digest(event) = worker.exchange(Command::Seal { batch, index })? else {
                    return Err(invalid());
                };
                let expected = DigestEvent {
                    request: self.manifest.request,
                    batch,
                    index,
                    name: wire_name(approval.names[index as usize]),
                    bytes,
                    sha256: hash.finalize().into(),
                };
                if event != expected {
                    return Err(invalid());
                }
                recheck(&mut check)?;
                commit(&event)?;
                source.check()?;
                recheck(&mut check)?;
                worker.ok(Command::Acknowledge { event })?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = worker.ok(Command::Cancel { batch });
        }
        result
    }
}

/// Pair only the exact one-time name with the authenticated digest. A completed
/// file has no trustworthy sender identity; never key an approval by sender name.
pub struct Batch {
    binding: Binding,
    manifest: Manifest,
    approval: Approval,
    failed: bool,
    digests: Vec<Option<DigestEvent>>,
    staged: Vec<Option<Verified>>,
}
impl Batch {
    /// Called once, only after the receiver approves the validated scope.
    pub fn approve(
        binding: Binding,
        manifest: Manifest,
        max_count: usize,
        max_bytes: u64,
    ) -> Result<Self> {
        binding.check(&binding)?;
        manifest.validate(max_count, max_bytes)?;
        let count = manifest.entries.len();
        let approval = Approval {
            request: manifest.request,
            batch: manifest.batch,
            names: (0..count).map(|_| Uuid::new_v4()).collect(),
        };
        Ok(Self {
            binding,
            manifest,
            approval,
            failed: false,
            digests: vec![None; count],
            staged: vec![None; count],
        })
    }
    pub fn approval(&self) -> &Approval {
        &self.approval
    }
    pub fn cancel(&mut self) {
        self.failed = true;
    }
    pub fn digest(&mut self, current: &Binding, event: DigestEvent) -> Result<()> {
        let i = event.index as usize;
        if self.failed
            || self.binding.check(current).is_err()
            || event.request != self.manifest.request
            || event.batch != self.manifest.batch
            || i >= self.digests.len()
            || self.digests[i].is_some()
            || event.bytes != self.manifest.entries[i].size
            || event.name != wire_name(self.approval.names[i])
        {
            self.failed = true;
            return Err(invalid());
        }
        self.digests[i] = Some(event);
        self.compare(i)
    }
    pub fn completed(&mut self, current: &Binding, file: Verified) -> Result<()> {
        let Some(i) = self
            .approval
            .names
            .iter()
            .position(|n| wire_name(*n) == file.name)
        else {
            return Err(invalid());
        };
        if self.failed
            || self.binding.check(current).is_err()
            || file.size != self.manifest.entries[i].size
            || self.staged[i].is_some()
            || self.staged.iter().flatten().any(|f| f.item == file.item)
        {
            self.failed = true;
            return Err(invalid());
        }
        self.staged[i] = Some(file);
        self.compare(i)
    }
    fn compare(&mut self, index: usize) -> Result<()> {
        if let (Some(a), Some(b)) = (&self.digests[index], &self.staged[index])
            && a.sha256 != b.sha256
        {
            self.failed = true;
            return Err(invalid());
        }
        Ok(())
    }
    pub fn ready(&self) -> bool {
        !self.failed
            && self.digests.iter().all(Option::is_some)
            && self.staged.iter().all(Option::is_some)
    }
    /// Consumes the fully matched batch. No partial release on a digest failure.
    pub fn finish(self, current: &Binding) -> Result<Vec<Release>> {
        self.binding.check(current)?;
        if !self.ready() {
            return Err(invalid());
        }
        let mut names = HashSet::new();
        let mut releases = Vec::new();
        for (file, entry) in self.staged.into_iter().flatten().zip(self.manifest.entries) {
            // Preserve both files on case-insensitive volumes. This only resolves
            // duplicates inside this approval; existing files are never replaced.
            let mut name = entry.name.clone();
            let mut ordinal = 2;
            while !names.insert(name.to_lowercase()) {
                name = format!("{ordinal}-{}", entry.name);
                if !files::safe_name(&name) {
                    return Err(invalid());
                }
                ordinal += 1;
            }
            releases.push(Release {
                file,
                name,
                generation: self.binding.generation,
            });
        }
        Ok(releases)
    }
}

#[cfg(test)]
mod tests {
    use super::super::upload::Upload;
    use super::*;
    use std::{fs, io::Seek};
    fn binding() -> Binding {
        Binding {
            connection: Uuid::new_v4(),
            generation: 1,
        }
    }
    fn manifest() -> Manifest {
        Manifest {
            request: Uuid::new_v4(),
            batch: Uuid::new_v4(),
            entries: vec![
                Entry {
                    name: "same.bin".into(),
                    size: 3
                };
                2
            ],
        }
    }
    fn event(batch: &Batch, index: u8) -> (Verified, DigestEvent) {
        let sha256: [u8; 32] = Sha256::digest([index; 3]).into();
        let name = wire_name(batch.approval.names[index as usize]);
        (
            Verified {
                item: Uuid::new_v4(),
                name: name.clone(),
                size: 3,
                sha256,
            },
            DigestEvent {
                request: batch.manifest.request,
                batch: batch.manifest.batch,
                index,
                name,
                bytes: 3,
                sha256,
            },
        )
    }
    #[test]
    fn manifest_rejects_unsafe_names_and_limits_before_approval() {
        let mut m = manifest();
        for name in [
            "..",
            ".",
            "x/y",
            "x\\y",
            "AUX.bin",
            "COM1.txt",
            "name:stream",
            "x.",
            "x\n",
            "\u{202e}a",
            "x ",
        ] {
            m.entries[0].name = name.into();
            assert!(m.validate(64, 100).is_err());
        }
        let mut m = manifest();
        assert!(m.validate(1, 6).is_err());
        assert!(m.validate(2, 5).is_err());
        m.entries.resize(65, m.entries[0].clone());
        assert!(m.validate(65, 1000).is_err());
        assert!(
            serde_json::from_value::<Entry>(
                serde_json::json!({"name":"safe","size":3,"path":"private"})
            )
            .is_err()
        );
    }
    #[test]
    fn same_display_names_are_distinct_and_entire_batch_must_match() {
        let b = binding();
        let mut batch = Batch::approve(b.clone(), manifest(), 2, 6).unwrap();
        let (a, da) = event(&batch, 0);
        let (z, dz) = event(&batch, 1);
        assert_ne!(a.name, z.name);
        batch.digest(&b, dz).unwrap();
        batch.completed(&b, a).unwrap();
        batch.digest(&b, da).unwrap();
        assert!(!batch.ready());
        batch.completed(&b, z).unwrap();
        assert!(batch.ready());
        let releases = batch.finish(&b).unwrap();
        assert_eq!(releases.len(), 2);
        assert_eq!(releases[0].name(), "same.bin");
        assert_eq!(releases[1].name(), "2-same.bin");
    }
    #[test]
    fn replay_mismatch_wrong_connection_or_revocation_poison_batch() {
        let b = binding();
        for mode in 0..4 {
            let mut batch = Batch::approve(b.clone(), manifest(), 2, 6).unwrap();
            let (mut a, da) = event(&batch, 0);
            batch.digest(&b, da.clone()).unwrap();
            match mode {
                0 => assert!(batch.digest(&b, da).is_err()),
                1 => {
                    a.sha256[0] ^= 1;
                    assert!(batch.completed(&b, a).is_err());
                }
                2 => assert!(batch.completed(&binding(), a).is_err()),
                _ => batch.cancel(),
            }
            assert!(!batch.ready());
            assert!(batch.finish(&b).is_err());
        }
    }
    #[derive(Default)]
    struct Wire {
        station: Option<Upload>,
        began: usize,
        bytes: Vec<u8>,
        done: usize,
        cancelled: bool,
    }
    impl Exchange for Wire {
        fn exchange(&mut self, command: Command) -> Result<Reply> {
            match command {
                Command::Begin {
                    manifest, approval, ..
                } => {
                    self.began += 1;
                    self.station = Some(Upload::begin(manifest, approval)?);
                }
                Command::Push {
                    batch,
                    index,
                    offset,
                    data,
                } => self.bytes.extend(
                    self.station
                        .as_mut()
                        .unwrap()
                        .push(batch, index, offset, &data)?,
                ),
                Command::Seal { batch, index } => {
                    return Ok(Reply::Digest(
                        self.station.as_mut().unwrap().seal(batch, index)?,
                    ));
                }
                Command::Acknowledge { event } => {
                    self.station.as_mut().unwrap().acknowledge(&event)?;
                    self.done += 1;
                }
                Command::Cancel { .. } => self.cancelled = true,
                _ => return Err(invalid()),
            }
            Ok(Reply::Ok)
        }
    }
    #[test]
    fn preflight_does_not_read_large_files_or_start_on_denial() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap().join("data.bin");
        fs::File::create(&path)
            .unwrap()
            .set_len(16 * 1024 * 1024)
            .unwrap();
        let b = binding();
        assert!(Selection::select(b.clone(), "target", "other", vec![path.clone()]).is_err());
        let mut s = Selection::select(b.clone(), "target", "target", vec![path]).unwrap();
        assert_eq!(s.sources[0].file.stream_position().unwrap(), 0);
        let approval = Batch::approve(b.clone(), s.manifest.clone(), 1, u64::MAX)
            .unwrap()
            .approval;
        let mut worker = Wire::default();
        assert!(
            s.stream(&mut worker, approval, |_| Err(invalid()), |_| panic!())
                .is_err()
        );
        assert_eq!(worker.began, 0);
    }
    #[test]
    fn digest_is_over_streamed_bytes_and_failure_suppresses_file_done() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap().join("data.bin");
        let bytes = vec![3; CHUNK * 2 + 7];
        fs::write(&path, &bytes).unwrap();
        let b = binding();
        for allow in [false, true] {
            let s = Selection::select(b.clone(), "target", "target", vec![path.clone()]).unwrap();
            let approval = Batch::approve(b.clone(), s.manifest.clone(), 1, u64::MAX)
                .unwrap()
                .approval;
            let wire_name = wire_name(approval.names[0]);
            let mut worker = Wire::default();
            let result = s.stream(
                &mut worker,
                approval,
                |_| Ok(b.clone()),
                |event| {
                    assert_eq!(event.name, wire_name);
                    let expected: [u8; 32] = Sha256::digest(&bytes).into();
                    assert_eq!(event.sha256, expected);
                    if allow { Ok(()) } else { Err(invalid()) }
                },
            );
            assert_eq!(result.is_ok(), allow);
            assert_eq!(worker.done, usize::from(allow));
            assert_eq!(worker.cancelled, !allow);
            assert_eq!(worker.bytes, bytes);
        }
    }
    #[cfg(unix)]
    #[test]
    fn replaced_source_with_same_length_never_opens_the_stream() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap().join("data.bin");
        fs::write(&path, b"one").unwrap();
        let b = binding();
        let s = Selection::select(b.clone(), "target", "target", vec![path.clone()]).unwrap();
        let approval = Batch::approve(b.clone(), s.manifest.clone(), 1, 3)
            .unwrap()
            .approval;
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"two").unwrap();
        let mut worker = Wire::default();
        assert!(
            s.stream(&mut worker, approval, |_| Ok(b.clone()), |_| panic!())
                .is_err()
        );
        assert_eq!(worker.began, 0);
    }
}
