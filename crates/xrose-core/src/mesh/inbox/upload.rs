//! One in-flight request stream per worker. Sealing returns a digest event, not
//! FileDone. Only an exact acknowledgement advances the stream to the next file.
use super::*;
use std::time::Instant;

pub(in crate::mesh) struct Upload {
    pub batch: Uuid,
    names: Vec<Uuid>,
    manifest: Manifest,
    index: u8,
    bytes: u64,
    hash: Sha256,
    waiting: Option<DigestEvent>,
    last: Instant,
}
impl Upload {
    pub(in crate::mesh) fn begin(manifest: Manifest, approval: Approval) -> Result<Self> {
        manifest.validate(64, u64::MAX)?;
        approval.check(&manifest)?;
        Ok(Self {
            batch: manifest.batch,
            names: approval.names,
            manifest,
            index: 0,
            bytes: 0,
            hash: Sha256::new(),
            waiting: None,
            last: Instant::now(),
        })
    }
    pub(in crate::mesh) fn entries(&self) -> impl Iterator<Item = (String, i64)> + '_ {
        self.names
            .iter()
            .zip(&self.manifest.entries)
            .map(|(n, e)| (protocol::wire_name(*n), e.size as i64))
    }
    pub(in crate::mesh) fn expired(&self) -> bool {
        self.last.elapsed() >= Duration::from_secs(if self.waiting.is_some() { 10 } else { 30 })
    }
    fn check(&self, batch: Uuid, index: u8) -> Result<&Entry> {
        if self.expired() || self.batch != batch || self.index != index || self.waiting.is_some() {
            return Err(invalid());
        }
        self.manifest
            .entries
            .get(index as usize)
            .ok_or_else(invalid)
    }
    pub(in crate::mesh) fn push(
        &mut self,
        batch: Uuid,
        index: u8,
        offset: u64,
        data: &str,
    ) -> Result<Vec<u8>> {
        let bytes = decode(data)?;
        let entry = self.check(batch, index)?;
        if offset != self.bytes || bytes.len() as u64 > entry.size - offset {
            return Err(invalid());
        }
        self.hash.update(&bytes);
        self.bytes += bytes.len() as u64;
        self.last = Instant::now();
        Ok(bytes)
    }
    pub(in crate::mesh) fn seal(&mut self, batch: Uuid, index: u8) -> Result<DigestEvent> {
        if self.check(batch, index)?.size != self.bytes {
            return Err(invalid());
        }
        let event = DigestEvent {
            request: self.manifest.request,
            batch,
            index,
            name: protocol::wire_name(self.names[index as usize]),
            bytes: self.bytes,
            sha256: std::mem::take(&mut self.hash).finalize().into(),
        };
        self.waiting = Some(event.clone());
        self.last = Instant::now();
        Ok(event)
    }
    pub(in crate::mesh) fn acknowledge(&mut self, event: &DigestEvent) -> Result<bool> {
        if self.expired() || self.waiting.as_ref() != Some(event) {
            return Err(invalid());
        }
        self.waiting = None;
        self.index += 1;
        self.bytes = 0;
        self.last = Instant::now();
        Ok(self.index as usize == self.names.len())
    }
}
