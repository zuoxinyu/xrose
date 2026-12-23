//! Publish only explicitly selected, immutable projections of saved profiles.
use super::state::{Publication, fingerprint};
use super::*;
use crate::{
    mcp::owner::DirectoryWriteLock,
    mesh::sync::data::{Bundle, Category},
};

pub(in crate::service) fn approved_selection(
    bundle: &Bundle,
    keys: &BTreeSet<String>,
) -> Result<Bundle> {
    if keys.is_empty()
        || bundle
            .catalog()
            .iter()
            .any(|r| keys.contains(&r.key) && r.dependencies.iter().any(|k| !keys.contains(k)))
    {
        return Err(Error::config("请选择配置及全部必需依赖"));
    }
    let selected = bundle.selected(keys)?;
    if serde_json::to_vec(&selected)?.len() > 8 * 1024 * 1024 {
        return Err(Error::config("共享数据超过 8 MiB，请减少选择"));
    }
    Ok(selected)
}

impl AppService {
    fn publication_source(&self, source: &str) -> Result<(String, Bundle)> {
        let _dir = DirectoryWriteLock::acquire(&self.inner.paths)?;
        let store = &self.inner.store;
        let stored = store
            .load_profile(source)?
            .ok_or_else(|| Error::other("共享来源已不存在，请重新选择"))?;
        Ok((
            safe_name(&stored.name),
            Bundle::capture(
                &stored.model,
                &store.subscriptions()?,
                &store.mesh_profiles()?,
                &Category::ALL.into(),
            ),
        ))
    }

    pub(super) fn publication_data(&self, grant: &Publication) -> Result<Bundle> {
        let (_, current) = self.publication_source(&grant.source)?;
        validate_publication(&current, grant)
    }

    pub(super) fn publications(&self, c: &Contact) -> Result<Vec<PublicationView>> {
        let mut items = Vec::new();
        let mut sources = BTreeMap::new();
        for (id, g) in &c.device.grants {
            let bundle = sources
                .entry(g.source.clone())
                .or_insert_with(|| self.publication_source(&g.source).ok());
            if let Some((_, snapshot)) = bundle
                && validate_publication(snapshot, g).is_ok()
            {
                items.push(PublicationView {
                    id: id.clone(),
                    label: g.label.clone(),
                });
            }
        }
        Ok(items)
    }

    pub fn prepare_mesh_publication(&self, device_id: &str) {
        let id = device_id.to_owned();
        self.trust_task(format!("mesh-publish:{id}"), move |service| async move {
            let c = service.inner.mesh_trust.contact(None, |i, _| i == id)?;
            if c.device.deny_config {
                return Err(Error::other("请先恢复此设备的配置请求权限"));
            }
            service.select_configuration(&c, None).await?;
            Ok(())
        });
    }

    pub(super) async fn select_configuration(
        &self,
        c: &Contact,
        s: Option<&Session>,
    ) -> Result<Bundle> {
        let source = self
            .inner
            .active_profile
            .read()
            .clone()
            .ok_or_else(|| Error::other("请选择发布来源配置档"))?;
        let id = source.clone();
        let (source_label, snapshot) = self
            .trust_blocking(move |service| service.publication_source(&id))
            .await?;
        let rows = snapshot.catalog();
        if rows.is_empty() {
            return Err(Error::other("当前配置档没有可共享的项目"));
        }
        let kind = RequestKind::Config {
            rows,
            publish_only: s.is_none(),
            source_label,
        };
        let answer = self
            .prompt(
                &c.profile,
                s.map(|n| n.generation),
                &c.id,
                &c.device.name,
                kind,
                Instant::now() + WAIT,
            )
            .await?;
        let approved = Instant::now();
        let owner = c.clone();
        let session = s.cloned();
        let remember = answer.remember || s.is_none();
        let result = self
            .trust_blocking(move |service| {
                let selected = approved_selection(&snapshot, &answer.keys)?;
                let _dir = DirectoryWriteLock::acquire(&service.inner.paths)?;
                if let Some(ctx) = &session {
                    service.check_contact(ctx, &owner)?;
                }
                let (_, current) = service.publication_source(&source)?;
                if approved.elapsed() >= Duration::from_secs(30)
                    || approved_selection(&current, &answer.keys)? != selected
                {
                    return Err(Error::other("所选内容或依赖已变化，请重新确认"));
                }
                if remember {
                    if selected.is_sensitive() {
                        return Err(Error::other("含敏感内容的配置仅可共享一次"));
                    }
                    let names = selected
                        .catalog()
                        .into_iter()
                        .filter(|r| !r.key.starts_with("child:"))
                        .take(3)
                        .map(|r| safe_name(&r.name))
                        .collect::<Vec<_>>()
                        .join("、");
                    let label = format!(
                        "{} 项 · {}{}",
                        selected.items.len(),
                        names,
                        if selected.items.len() > 3 { "…" } else { "" }
                    );
                    let grant = Publication {
                        source,
                        keys: answer.keys,
                        digest: fingerprint(&selected)?,
                        label: safe_name(&label),
                    };
                    service.add_publication(&owner, grant)?;
                }
                Ok(selected)
            })
            .await;
        if remember && result.is_ok() {
            self.toast(ToastLevel::Success, "已向指定设备发布所选配置");
        }
        if s.is_some() && result.is_err() {
            self.toast(
                ToastLevel::Warning,
                "未能共享所选配置，请检查内容或重新确认",
            );
        }
        result
    }
}

fn validate_publication(current: &Bundle, g: &Publication) -> Result<Bundle> {
    let data = approved_selection(current, &g.keys)?;
    if data.is_sensitive() || fingerprint(&data)? != g.digest {
        return Err(denied());
    }
    Ok(data)
}
