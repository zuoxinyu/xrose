//! Controlled Taildrop. Unverified builds retain only the explicit native path.
//! The restricted handoff is a bounded private IPC stream, not a readable staging
//! directory. Neither direction ever accepts a filesystem path in a worker command.
mod files;
mod protocol;
mod store;
pub(super) mod upload;
pub use files::DeliveryDir;
pub(crate) use files::Destination;
pub use protocol::{Approval, Batch, Binding, DigestEvent, Entry, Manifest, Selection};
pub(super) use store::Store;

use super::{controller::MeshController, ipc};
use crate::{Error, Result};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{io::Write, time::Duration};
use uuid::Uuid;

// Release evidence, never a preference or a value supplied over IPC. Add a tuple
// only after P0 passes with the exact signed helper and pinned component on that OS.
const P0_VERIFIED: &[(&str, &str, u32)] = &[];
pub fn controlled_available() -> bool {
    P0_VERIFIED.contains(&(
        std::env::consts::OS,
        super::TAILSCALE_CORE_VERSION,
        crate::system::privilege::HELPER_REVISION,
    ))
}
pub(super) fn require_controlled() -> Result<()> {
    if !controlled_available() {
        return Err(Error::other(
            "尚未验证受限文件交接。当前仅支持原生 Taildrop，不提供传输前审批",
        ));
    }
    Ok(())
}
fn invalid() -> Error {
    Error::other("文件传输已失效或校验不符，请重新发起")
}
const CHUNK: usize = 48 * 1024;
fn encode(b: &[u8]) -> String {
    STANDARD.encode(b)
}
fn decode(s: &str) -> Result<Vec<u8>> {
    if s.is_empty() || s.len() > CHUNK / 3 * 4 {
        return Err(invalid());
    }
    STANDARD.decode(s).map_err(|_| invalid())
}

/// Internal worker record. A completed file carries no authenticated sender identity.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verified {
    item: Uuid,
    pub name: String,
    pub size: u64,
    sha256: [u8; 32],
}
impl Verified {
    pub fn id(&self) -> Uuid {
        self.item
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Command {
    List,
    Verify {
        item: Uuid,
    },
    Prepare {
        item: Uuid,
        operation: Uuid,
    },
    Read {
        item: Uuid,
        operation: Uuid,
        offset: u64,
    },
    Finish {
        item: Uuid,
        operation: Uuid,
    },
    Abort {
        item: Uuid,
        operation: Uuid,
    },
    Delete {
        item: Uuid,
    },
    Begin {
        target: String,
        manifest: Manifest,
        approval: Approval,
    },
    Push {
        batch: Uuid,
        index: u8,
        offset: u64,
        data: String,
    },
    Seal {
        batch: Uuid,
        index: u8,
    },
    Acknowledge {
        event: DigestEvent,
    },
    Cancel {
        batch: Uuid,
    },
}
impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Taildrop([PRIVATE])")
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(
    tag = "result",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum Reply {
    Ok,
    Rejected,
    Entries(Vec<Uuid>),
    Verified(Verified),
    Data(String),
    Digest(DigestEvent),
}
#[derive(Serialize, Deserialize)]
pub(super) struct Response {
    pub id: Uuid,
    pub reply: Reply,
}
impl Response {
    pub(super) fn publish(id: Uuid, reply: Result<Reply>) {
        let response = Self {
            id,
            reply: reply.unwrap_or(Reply::Rejected),
        };
        if let Ok(json) = serde_json::to_string(&response) {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "XROSE_TAILDROP:{json}");
            let _ = out.flush();
        }
    }
}
trait Exchange {
    fn exchange(&mut self, command: Command) -> Result<Reply>;
    fn ok(&mut self, command: Command) -> Result<()> {
        match self.exchange(command)? {
            Reply::Ok => Ok(()),
            _ => Err(invalid()),
        }
    }
}

/// Blocking API for an AppService background job, never a render/tick callback.
pub struct Client<'a> {
    controller: &'a MeshController,
    profile: &'a str,
    generation: u64,
}
impl<'a> Client<'a> {
    pub fn connect(
        controller: &'a MeshController,
        profile: &'a str,
        generation: u64,
    ) -> Result<Self> {
        require_controlled()?;
        let helper = crate::system::privilege::status();
        if !helper.running
            || helper.needs_update
            || generation == 0
            || controller.worker_generation(profile, generation).is_none()
        {
            return Err(Error::other("请更新提权助手并重新连接 Tailscale"));
        }
        Ok(Self {
            controller,
            profile,
            generation,
        })
    }
    pub fn list(&mut self) -> Result<Vec<Uuid>> {
        match self.exchange(Command::List)? {
            Reply::Entries(ids) => Ok(ids),
            _ => Err(invalid()),
        }
    }
    pub fn verify(&mut self, item: Uuid) -> Result<Verified> {
        match self.exchange(Command::Verify { item })? {
            Reply::Verified(file) if file.id() == item => Ok(file),
            _ => Err(invalid()),
        }
    }
    pub fn delete(&mut self, item: Uuid) -> Result<()> {
        self.ok(Command::Delete { item })
    }
    /// A manually confirmed release never infers an approval from the sender name.
    pub fn manual_release(&self, file: Verified, name: String) -> Result<Release> {
        if !files::safe_name(&name) {
            return Err(invalid());
        }
        Ok(Release {
            file,
            name,
            generation: self.generation,
        })
    }
    pub fn confirm_saved(&mut self, receipt: &Saved) -> Result<()> {
        self.ok(Command::Finish {
            item: receipt.item,
            operation: receipt.operation,
        })
    }
}
impl Exchange for Client<'_> {
    fn exchange(&mut self, command: Command) -> Result<Reply> {
        let generation = self
            .controller
            .worker_generation(self.profile, self.generation)
            .ok_or_else(invalid)?;
        let req = self.controller.request(ipc::MeshCommand::TaildropControl {
            profile_id: self.profile.to_owned(),
            session_generation: generation,
            command,
        });
        let reply = ipc::call_with_timeout(req, Duration::from_secs(15))?;
        if reply.version != super::PROTOCOL_VERSION
            || self
                .controller
                .worker_generation(self.profile, self.generation)
                != Some(generation)
        {
            return Err(invalid());
        }
        reply.taildrop.ok_or_else(invalid)
    }
}

pub struct Release {
    file: Verified,
    name: String,
    generation: u64,
}
/// If cleanup fails, retry only the receipt; do not repeat the local commit.
pub struct Saved {
    item: Uuid,
    operation: Uuid,
    pub cleanup_pending: bool,
}
impl Release {
    pub fn name(&self) -> &str {
        &self.name
    }
    /// `authorize` returns a revocation guard held through the final directory check
    /// and no-clobber commit. The same guard need not be held over copying or IPC.
    pub fn deliver<G>(
        self,
        client: &mut Client<'_>,
        dir: &DeliveryDir,
        authorize: impl FnOnce() -> Result<G>,
    ) -> Result<Saved> {
        if self.generation != client.generation {
            return Err(invalid());
        }
        self.copy_to(client, dir, authorize)
    }
    fn copy_to<G>(
        self,
        worker: &mut impl Exchange,
        dir: &DeliveryDir,
        authorize: impl FnOnce() -> Result<G>,
    ) -> Result<Saved> {
        let item = self.file.item;
        let operation = Uuid::new_v4();
        let mut tmp = dir.temp()?;
        let Reply::Verified(file) = worker.exchange(Command::Prepare { item, operation })? else {
            return Err(invalid());
        };
        let copied = (|| {
            if file != self.file {
                return Err(invalid());
            }
            let mut offset = 0;
            let mut hash = Sha256::new();
            while offset < file.size {
                let Reply::Data(data) = worker.exchange(Command::Read {
                    item,
                    operation,
                    offset,
                })?
                else {
                    return Err(invalid());
                };
                let bytes = decode(&data)?;
                if bytes.is_empty() || bytes.len() as u64 > file.size - offset {
                    return Err(invalid());
                }
                tmp.write_all(&bytes)
                    .map_err(|_| Error::other("写入文件失败，请检查可用空间"))?;
                hash.update(&bytes);
                offset += bytes.len() as u64;
            }
            tmp.as_file().sync_all()?;
            let digest: [u8; 32] = hash.finalize().into();
            if digest != file.sha256 || tmp.as_file().metadata()?.len() != file.size {
                return Err(invalid());
            }
            let _guard = authorize()?;
            dir.publish(tmp, &self.name)
        })();
        if let Err(error) = copied {
            let _ = worker.ok(Command::Abort { item, operation });
            return Err(error);
        }
        let cleanup_pending = worker.ok(Command::Finish { item, operation }).is_err();
        Ok(Saved {
            item,
            operation,
            cleanup_pending,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::Path};

    #[test]
    fn p0_is_fail_closed_and_restricted_ipc_rejects_paths() {
        assert!(!controlled_available());
        assert!(
            require_controlled()
                .unwrap_err()
                .to_string()
                .contains("原生")
        );
        let item = Uuid::new_v4();
        assert!(
            serde_json::from_value::<Command>(
                serde_json::json!({"kind":"delete","item":item,"path":"other"})
            )
            .is_err()
        );
        let command = Command::Push {
            batch: item,
            index: 0,
            offset: 0,
            data: encode(&vec![1; CHUNK]),
        };
        assert!(serde_json::to_vec(&command).unwrap().len() < 131072);
        assert_eq!(format!("{command:?}"), "Taildrop([PRIVATE])");
        assert!(decode(&encode(&vec![1; CHUNK + 1])).is_err());
    }

    enum Fault {
        None,
        Corrupt,
        Disconnect,
        LostReceipt,
    }
    struct Local {
        store: Store,
        fault: Fault,
    }
    impl Exchange for Local {
        fn exchange(&mut self, command: Command) -> Result<Reply> {
            match (&self.fault, &command) {
                (Fault::Corrupt, Command::Read { .. }) => return Ok(Reply::Data(encode(b"bad"))),
                (Fault::Disconnect, Command::Read { .. })
                | (Fault::LostReceipt, Command::Finish { .. }) => return Err(invalid()),
                _ => {}
            }
            self.store.process(command, 100)
        }
    }
    fn stage(root: &Path, content: &[u8]) -> (Local, Verified, DeliveryDir) {
        let mut store = Store::open(root, 100).unwrap();
        fs::write(store.incoming().join("data.bin"), content).unwrap();
        let item = store
            .register("data.bin", content.len() as u64, 100)
            .unwrap();
        let Reply::Verified(file) = store.process(Command::Verify { item }, 100).unwrap() else {
            panic!()
        };
        let path = root.join("out");
        fs::create_dir(&path).unwrap();
        (
            Local {
                store,
                fault: Fault::None,
            },
            file,
            DeliveryDir::open(&path).unwrap(),
        )
    }
    fn release(file: &Verified) -> Release {
        Release {
            file: file.clone(),
            name: "report.bin".into(),
            generation: 1,
        }
    }

    #[test]
    fn commit_is_atomic_non_overwriting_and_cleanup_is_a_separate_receipt() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let bytes = vec![7; CHUNK * 2 + 1];
        let (mut worker, file, dir) = stage(&root, &bytes);
        let path = root.join("out/report.bin");
        fs::write(&path, b"other").unwrap();
        assert!(
            release(&file)
                .copy_to(&mut worker, &dir, || Ok(()))
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), b"other");
        fs::remove_file(&path).unwrap();
        worker.fault = Fault::LostReceipt;
        let saved = release(&file)
            .copy_to(&mut worker, &dir, || Ok(()))
            .unwrap();
        assert!(saved.cleanup_pending);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(path.parent().unwrap().read_dir().unwrap().count(), 1);
        worker.fault = Fault::None;
        assert!(
            release(&file)
                .copy_to(&mut worker, &dir, || Ok(()))
                .is_err()
        );
        for _ in 0..2 {
            worker
                .ok(Command::Finish {
                    item: saved.item,
                    operation: saved.operation,
                })
                .unwrap();
        }
        assert!(
            worker
                .exchange(Command::Verify { item: file.id() })
                .is_err()
        );
    }

    #[test]
    fn wrong_digest_cancelled_or_interrupted_never_publishes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (mut worker, file, dir) = stage(&root, b"abc");
        for fault in [Fault::Corrupt, Fault::Disconnect] {
            worker.fault = fault;
            assert!(
                release(&file)
                    .copy_to(&mut worker, &dir, || Ok(()))
                    .is_err()
            );
        }
        worker.fault = Fault::None;
        assert!(
            release(&file)
                .copy_to(&mut worker, &dir, || Err::<(), _>(invalid()))
                .is_err()
        );
        assert_eq!(root.join("out").read_dir().unwrap().count(), 0);
        let mut wrong = file.clone();
        wrong.sha256[0] ^= 1;
        assert!(
            release(&wrong)
                .copy_to(&mut worker, &dir, || Ok(()))
                .is_err()
        );
        assert_eq!(root.join("out").read_dir().unwrap().count(), 0);
        let receipt = release(&file)
            .copy_to(&mut worker, &dir, || Ok(()))
            .unwrap();
        assert!(!receipt.cleanup_pending);
        assert_eq!(fs::read(root.join("out/report.bin")).unwrap(), b"abc");
    }

    #[cfg(unix)]
    #[test]
    fn replaced_directory_and_links_do_not_receive_files() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (mut worker, file, dir) = stage(&root, b"abc");
        let out = root.join("out");
        let moved = root.join("moved");
        let result = release(&file).copy_to(&mut worker, &dir, || {
            fs::rename(&out, &moved)?;
            fs::create_dir(&out)?;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(out.read_dir().unwrap().count(), 0);
        assert!(!moved.join("report.bin").exists());
        symlink(&out, root.join("link")).unwrap();
        assert!(DeliveryDir::open(&root.join("link")).is_err());
        let outside = root.join("unrelated");
        fs::write(&outside, b"abc").unwrap();
        symlink(&outside, worker.store.incoming().join("link.bin")).unwrap();
        assert!(worker.store.register("link.bin", 3, 100).is_err());
        fs::hard_link(&outside, worker.store.incoming().join("hard.bin")).unwrap();
        assert!(worker.store.register("hard.bin", 3, 100).is_err());
        assert_eq!(fs::read(outside).unwrap(), b"abc");
    }

    #[test]
    fn restart_drops_automatic_release_and_sweeps_at_24_hours() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (mut worker, file, _dir) = stage(&root, b"a");
        let item = file.id();
        let operation = Uuid::new_v4();
        worker
            .exchange(Command::Prepare { item, operation })
            .unwrap();
        assert!(
            worker
                .exchange(Command::Read {
                    item,
                    operation: Uuid::new_v4(),
                    offset: 0
                })
                .is_err()
        );
        assert!(
            worker
                .exchange(Command::Finish { item, operation })
                .is_err()
        );
        drop(worker);
        let mut store = Store::open(&root, 101).unwrap();
        assert!(
            store
                .process(
                    Command::Read {
                        item,
                        operation,
                        offset: 0
                    },
                    101
                )
                .is_err()
        );
        assert!(
            store
                .process(
                    Command::Prepare {
                        item,
                        operation: Uuid::new_v4()
                    },
                    101
                )
                .is_err()
        );
        assert!(store.process(Command::Verify { item }, 101).is_ok());
        drop(store);
        let mut store = Store::open(&root, 100 + 86400).unwrap();
        assert!(
            matches!(store.process(Command::List,100+86400),Ok(Reply::Entries(v)) if v.is_empty())
        );
    }
}
