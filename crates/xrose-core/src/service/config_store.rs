//! Immutable configuration snapshot and serialized write store for [`AppService`].
//!
//! All six configuration states (`profile_id`, `model`, `settings`,
//! `subscriptions`, `profiles`, `rev`) are published together in a single
//! [`ConfigState`] behind [`arc_swap::ArcSwap`]. Readers load a pointer without
//! taking any lock; writers serialize under `DirectoryWriteLock` → `writer`
//! and publish only after durable storage succeeds.

use std::sync::Arc;

use arc_swap::ArcSwap;
use parking_lot::Mutex;

use crate::error::{Error, Result};
use crate::model::{AppModel, WorkMode};
use crate::paths::AppPaths;
use crate::settings::Settings;
use crate::storage::{ProfileMeta, Store};
use crate::subscription::Subscription;
use crate::util::now_unix;

use super::{AppService, ConfigSubdomain, ProfileRevisions, ToastLevel};

/// Immutable snapshot of all persisted user configuration and its revision counters.
#[derive(Clone)]
pub struct ConfigState {
    pub profile_id: Option<String>,
    pub model: Arc<AppModel>,
    pub settings: Arc<Settings>,
    pub subscriptions: Arc<Vec<Subscription>>,
    pub profiles: Arc<Vec<ProfileMeta>>,
    pub rev: ProfileRevisions,
}

/// Atomic changes returned by a joint transaction closure (e.g. config import,
/// mesh sync, mesh exit selection) after durable persistence has succeeded.
#[derive(Default)]
pub(crate) struct JointUpdate {
    pub model: Option<(AppModel, Vec<ConfigSubdomain>)>,
    pub subscriptions: Option<Vec<Subscription>>,
    pub bump_subscriptions: bool,
    pub bump_mesh: bool,
    pub refresh_profiles: bool,
}

pub(super) struct SettingsEditOutcome {
    pub changed: bool,
    pub old: Arc<Settings>,
    pub proposed: Settings,
    pub saved: Arc<Settings>,
    pub model: Arc<AppModel>,
}

pub(super) enum SettingsValidationError {
    Toast(ToastLevel, String),
    Save(Error),
}

/// Lock-free reader / serialized writer store for [`ConfigState`].
pub(super) struct ConfigStore {
    current: ArcSwap<ConfigState>,
    writer: Mutex<()>,
    store: Arc<Store>,
    paths: AppPaths,
}

impl ConfigStore {
    pub(super) fn new(initial: ConfigState, store: Arc<Store>, paths: AppPaths) -> Self {
        Self {
            current: ArcSwap::from_pointee(initial),
            writer: Mutex::new(()),
            store,
            paths,
        }
    }

    pub(super) fn state(&self) -> Arc<ConfigState> {
        self.current.load_full()
    }

    fn settings_affect_inbounds(old: &Settings, next: &Settings) -> bool {
        next.mixed_port != old.mixed_port
            || next.allow_lan != old.allow_lan
            || next.separate_lan_port != old.separate_lan_port
            || next.listen_host != old.listen_host
            || next.tun_enabled != old.tun_enabled
            || next.tun_strict_route != old.tun_strict_route
    }

    pub(super) fn edit_model<T>(
        &self,
        domains: &[ConfigSubdomain],
        change: impl FnOnce(&mut AppModel) -> Result<(bool, T)>,
    ) -> Result<T> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.paths)?;
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        let mut next_model = (*before.model).clone();
        let (changed, value) = change(&mut next_model)?;
        if !changed {
            return Ok(value);
        }
        next_model.ensure_stable_ids();
        let profile = self.store.save_active_profile(&next_model)?;
        let mut next = (*before).clone();
        next.model = Arc::new(next_model);
        next.profile_id = Some(profile.clone());
        next.rev.profile_id = Some(profile);
        if !domains.is_empty() {
            next.rev.bump(domains);
        }
        self.current.store(Arc::new(next));
        Ok(value)
    }

    pub(super) fn sync_model_settings(&self, always_save: bool) -> Result<bool> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.paths)?;
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        let mut next_model = (*before.model).clone();
        let before_inbounds = next_model.inbounds.clone();
        before.settings.sync_inbounds(&mut next_model);
        let changed = next_model.inbounds != before_inbounds;
        if !changed && !always_save {
            return Ok(false);
        }
        next_model.ensure_stable_ids();
        let profile = self.store.save_active_profile(&next_model)?;
        let mut next = (*before).clone();
        next.model = Arc::new(next_model);
        next.profile_id = Some(profile.clone());
        next.rev.profile_id = Some(profile);
        if changed {
            next.rev.bump(&[ConfigSubdomain::Inbounds]);
        }
        self.current.store(Arc::new(next));
        Ok(changed)
    }

    pub(super) fn edit_joint<T>(
        &self,
        commit: impl FnOnce(&ConfigState) -> Result<(JointUpdate, T)>,
    ) -> Result<T> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.paths)?;
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        let (update, value) = commit(&before)?;
        let has_change = update.model.is_some()
            || update.subscriptions.is_some()
            || update.bump_subscriptions
            || update.bump_mesh
            || update.refresh_profiles;
        if !has_change {
            return Ok(value);
        }
        let mut next = (*before).clone();
        if let Some((next_model, domains)) = update.model {
            next.model = Arc::new(next_model);
            if !domains.is_empty() {
                next.rev.bump(&domains);
            }
        }
        if let Some(subs) = update.subscriptions {
            next.subscriptions = Arc::new(subs);
        }
        if update.bump_subscriptions {
            next.rev.bump_subscriptions();
        }
        if update.bump_mesh {
            next.rev.bump_mesh();
        }
        if update.refresh_profiles
            && let Ok(profiles) = self.store.profiles()
        {
            next.profiles = Arc::new(profiles);
        }
        self.current.store(Arc::new(next));
        Ok(value)
    }

    pub(super) fn edit_subscriptions<T>(
        &self,
        bump_revision: bool,
        change: impl FnOnce(&mut Vec<Subscription>, &Store) -> Result<(bool, T)>,
    ) -> Result<T> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.paths)?;
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        let mut next_subs = (*before.subscriptions).clone();
        let (changed, value) = change(&mut next_subs, &self.store)?;
        if !changed {
            return Ok(value);
        }
        let mut next = (*before).clone();
        next.subscriptions = Arc::new(next_subs);
        if bump_revision {
            next.rev.bump_subscriptions();
        }
        self.current.store(Arc::new(next));
        Ok(value)
    }

    pub(super) fn switch_profile(
        &self,
        id: &str,
        sync_outbounds: impl FnOnce(&mut AppModel),
    ) -> Result<()> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.paths)?;
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        if let Some(current_id) = before.profile_id.as_deref() {
            let _ = self.store.save_profile_with_id(current_id, &before.model);
        }
        let Some(profile) = self.store.load_profile(id)? else {
            return Err(Error::other("配置不存在"));
        };
        let mut model = profile.model;
        sync_outbounds(&mut model);
        let before_inbounds = model.inbounds.clone();
        before.settings.sync_inbounds(&mut model);
        if model.inbounds != before_inbounds {
            model.ensure_stable_ids();
            let _ = self.store.save_profile_with_id(id, &model);
        }
        self.store.set_active_profile(id)?;
        let profiles = self
            .store
            .profiles()
            .unwrap_or_else(|_| (*before.profiles).clone());
        let mut next = (*before).clone();
        next.profile_id = Some(id.to_string());
        next.model = Arc::new(model);
        next.profiles = Arc::new(profiles);
        next.rev.switch_profile(Some(id.to_string()));
        self.current.store(Arc::new(next));
        Ok(())
    }

    pub(super) fn create_profile(
        &self,
        name: String,
        sync_outbounds: impl FnOnce(&mut AppModel),
    ) -> Result<()> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.paths)?;
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        if let Some(current_id) = before.profile_id.as_deref() {
            let _ = self.store.save_profile_with_id(current_id, &before.model);
        }
        let mut model = AppModel::new(if name.trim().is_empty() {
            "新配置".into()
        } else {
            name
        });
        sync_outbounds(&mut model);
        before.settings.sync_inbounds(&mut model);
        model.ensure_stable_ids();
        let id = self.store.save_profile(&model)?;
        self.store.set_active_profile(&id)?;
        let profiles = self
            .store
            .profiles()
            .unwrap_or_else(|_| (*before.profiles).clone());
        let mut next = (*before).clone();
        next.profile_id = Some(id.clone());
        next.model = Arc::new(model);
        next.profiles = Arc::new(profiles);
        next.rev.switch_profile(Some(id));
        self.current.store(Arc::new(next));
        Ok(())
    }

    /// Deletes `id`, refreshes the profile list, and returns `Some(next_id)` if
    /// the active profile was removed and the caller should switch to `next_id`.
    pub(super) fn delete_profile(&self, id: &str) -> Result<Option<String>> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.paths)?;
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        if before.profiles.len() <= 1 {
            return Err(Error::other("至少保留一个配置"));
        }
        self.store.delete_profile(id)?;
        let profiles = self
            .store
            .profiles()
            .unwrap_or_else(|_| (*before.profiles).clone());
        let next_active = if self.store.active_profile_id().is_none() {
            profiles.first().map(|p| p.id.clone())
        } else {
            None
        };
        let mut next = (*before).clone();
        next.profiles = Arc::new(profiles);
        self.current.store(Arc::new(next));
        Ok(next_active)
    }

    pub(super) fn refresh_profiles(&self) {
        let _guard = self.writer.lock();
        if let Ok(profiles) = self.store.profiles() {
            let before = self.current.load_full();
            let mut next = (*before).clone();
            next.profiles = Arc::new(profiles);
            self.current.store(Arc::new(next));
        }
    }

    pub(super) fn bump_revisions(&self, domains: &[ConfigSubdomain]) {
        if domains.is_empty() {
            return;
        }
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        let mut next = (*before).clone();
        next.rev.bump(domains);
        self.current.store(Arc::new(next));
    }

    pub(super) fn bump_mesh_revision(&self) {
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        let mut next = (*before).clone();
        next.rev.bump_mesh();
        self.current.store(Arc::new(next));
    }

    pub(super) fn edit_settings_validated(
        &self,
        change: impl FnOnce(&mut Settings),
        validate: impl FnOnce(
            &Settings,
            &Settings,
            &AppModel,
        ) -> std::result::Result<(), (ToastLevel, String)>,
    ) -> std::result::Result<SettingsEditOutcome, SettingsValidationError> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.paths)
            .map_err(SettingsValidationError::Save)?;
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        let mut proposed = (*before.settings).clone();
        change(&mut proposed);
        if before.model.work_mode == WorkMode::Mesh {
            proposed.tun_enabled = before.settings.tun_enabled;
            proposed.system_proxy = before.settings.system_proxy;
        }
        validate(&before.settings, &proposed, &before.model)
            .map_err(|(level, msg)| SettingsValidationError::Toast(level, msg))?;
        self.persist_settings_locked(&before, proposed)
            .map_err(SettingsValidationError::Save)
    }

    pub(super) fn try_edit_settings(
        &self,
        change: impl FnOnce(&mut Settings) -> Result<()>,
    ) -> Result<SettingsEditOutcome> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.paths)?;
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        let mut proposed = (*before.settings).clone();
        change(&mut proposed)?;
        self.persist_settings_locked(&before, proposed)
    }

    fn persist_settings_locked(
        &self,
        before: &Arc<ConfigState>,
        proposed: Settings,
    ) -> Result<SettingsEditOutcome> {
        if proposed == *before.settings {
            return Ok(SettingsEditOutcome {
                changed: false,
                old: before.settings.clone(),
                proposed,
                saved: before.settings.clone(),
                model: before.model.clone(),
            });
        }
        let mut saved = proposed.clone();
        // Only the proxy worker commits the state of the OS operation.
        saved.system_proxy = before.settings.system_proxy;
        #[cfg(windows)]
        {
            saved.resume_system_proxy = before.settings.resume_system_proxy;
        }
        let mut next = (**before).clone();
        if Self::settings_affect_inbounds(&before.settings, &saved) {
            let mut next_model = (*before.model).clone();
            let before_inbounds = next_model.inbounds.clone();
            saved.sync_inbounds(&mut next_model);
            if next_model.inbounds != before_inbounds {
                next_model.ensure_stable_ids();
                let pid = self.store.save_active_profile(&next_model)?;
                next.profile_id = Some(pid.clone());
                next.rev.profile_id = Some(pid);
                next.rev.bump(&[ConfigSubdomain::Inbounds]);
                next.model = Arc::new(next_model);
            }
        }
        saved.save(&self.paths.settings_file())?;
        let saved_arc = Arc::new(saved);
        next.settings = saved_arc.clone();
        next.rev.bump_settings();
        let published_model = next.model.clone();
        self.current.store(Arc::new(next));
        Ok(SettingsEditOutcome {
            changed: true,
            old: before.settings.clone(),
            proposed,
            saved: saved_arc,
            model: published_model,
        })
    }

    pub(super) fn record_proxy_state(&self, enabled: bool, _update_resume: bool) -> Result<()> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.paths)?;
        let _guard = self.writer.lock();
        let before = self.current.load_full();
        let mut next_settings = (*before.settings).clone();
        next_settings.system_proxy = enabled;
        #[cfg(windows)]
        if _update_resume {
            next_settings.resume_system_proxy = enabled;
        }
        next_settings.save(&self.paths.settings_file())?;
        let mut next = (*before).clone();
        next.settings = Arc::new(next_settings);
        self.current.store(Arc::new(next));
        Ok(())
    }
}

impl AppService {
    /// Applies `change` to a copy, persists the active profile, then publishes.
    /// `change` returns `(changed, value)`; nothing is saved or published when
    /// unchanged or on error.
    pub(crate) fn edit_model<T>(
        &self,
        domains: &[ConfigSubdomain],
        change: impl FnOnce(&mut AppModel) -> Result<(bool, T)>,
    ) -> Result<T> {
        self.inner.config.edit_model(domains, change)
    }

    /// Joint transactions whose durable write covers more than the profile row
    /// (mesh profiles, subscriptions). `commit` must persist everything it changes
    /// and return a [`JointUpdate`]; it is published only when `commit` succeeds.
    pub(crate) fn commit_joint_config<T>(
        &self,
        commit: impl FnOnce(&ConfigState) -> Result<(JointUpdate, T)>,
    ) -> Result<T> {
        self.inner.config.edit_joint(commit)
    }

    pub(crate) fn toast_save_error(&self, err: &Error) {
        self.toast(ToastLevel::Error, format!("保存配置失败：{err}"));
    }

    /// Publish only after durable storage succeeds; failed edits keep the old snapshot.
    pub(super) fn commit_model_change(
        &self,
        change: impl FnOnce(&mut AppModel) -> Result<bool>,
    ) -> Result<bool> {
        self.commit_model_change_domains(&ConfigSubdomain::ALL, change)
    }

    pub(crate) fn commit_model_change_domains(
        &self,
        domains: &[ConfigSubdomain],
        change: impl FnOnce(&mut AppModel) -> Result<bool>,
    ) -> Result<bool> {
        let changed = self.save_model_change_domains(domains, change)?;
        if changed {
            self.mark_dirty();
        }
        Ok(changed)
    }

    pub(super) fn save_model_change(
        &self,
        change: impl FnOnce(&mut AppModel) -> Result<bool>,
    ) -> Result<bool> {
        self.save_model_change_domains(&ConfigSubdomain::ALL, change)
    }

    pub(crate) fn save_model_change_domains(
        &self,
        domains: &[ConfigSubdomain],
        change: impl FnOnce(&mut AppModel) -> Result<bool>,
    ) -> Result<bool> {
        self.edit_model(domains, |model| change(model).map(|c| (c, c)))
    }

    pub(crate) fn commit_mcp_transaction(
        &self,
        _plan: &crate::mcp::plan::StoredPlan,
        mutator: impl FnOnce(
            &mut AppModel,
            &mut Settings,
            &ProfileRevisions,
        )
            -> crate::mcp::error::McpResult<(bool, bool, Vec<ConfigSubdomain>)>,
    ) -> crate::mcp::error::McpResult<(bool, bool, ProfileRevisions)> {
        let (profile_changed, settings_changed, published_rev) = {
            let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.inner.paths)
                .map_err(|e| crate::mcp::error::McpError::apply_failed(e.to_string()))?;
            let _guard = self.inner.config.writer.lock();
            let before = self.inner.config.state();
            let mut next_model = (*before.model).clone();
            let mut next_settings = (*before.settings).clone();
            let (profile_changed, settings_changed, touched_domains) =
                mutator(&mut next_model, &mut next_settings, &before.rev)?;
            let mut next = (*before).clone();
            if profile_changed {
                next_model.ensure_stable_ids();
                next_model.updated_at = now_unix();
                let pid = self
                    .inner
                    .store
                    .save_active_profile(&next_model)
                    .map_err(|e| crate::mcp::error::McpError::apply_failed(e.to_string()))?;
                next.model = Arc::new(next_model);
                next.profile_id = Some(pid.clone());
                next.rev.profile_id = Some(pid);
                if !touched_domains.is_empty() {
                    next.rev.bump(&touched_domains);
                }
            }
            if settings_changed {
                next_settings
                    .save(&self.inner.paths.settings_file())
                    .map_err(|e| crate::mcp::error::McpError::apply_failed(e.to_string()))?;
                next.settings = Arc::new(next_settings);
                next.rev.bump_settings();
            }
            let published_rev = next.rev.clone();
            if profile_changed || settings_changed {
                self.inner.config.current.store(Arc::new(next));
            }
            (profile_changed, settings_changed, published_rev)
        };
        if profile_changed || settings_changed {
            self.mark_dirty();
        }
        Ok((profile_changed, settings_changed, published_rev))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn restore_pre_commit_state(
        &self,
        pre_model: Arc<AppModel>,
        pre_settings: Arc<Settings>,
        expected_rev: &ProfileRevisions,
        restore_profile: bool,
        restore_settings: bool,
        pre_running: bool,
        trigger_apply: bool,
    ) -> Result<()> {
        if !restore_profile && !restore_settings {
            return Ok(());
        }
        {
            let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.inner.paths)?;
            let _guard = self.inner.config.writer.lock();
            let before = self.inner.config.state();
            if restore_profile
                && (before.rev.profile_id != expected_rev.profile_id
                    || before.rev.profile_revision_token() != expected_rev.profile_revision_token())
            {
                return Err(Error::other("回滚租约期间配置已被修改，已取消自动覆盖"));
            }
            if restore_settings && before.rev.settings != expected_rev.settings {
                return Err(Error::other("回滚租约期间设置已被修改，已取消自动覆盖"));
            }
            let mut next = (*before).clone();
            if restore_profile {
                let mut model = (*pre_model).clone();
                model.ensure_stable_ids();
                let pid = self.inner.store.save_active_profile(&model)?;
                next.model = Arc::new(model);
                next.profile_id = Some(pid.clone());
                next.rev.profile_id = Some(pid);
                next.rev.bump_all_profile();
            }
            if restore_settings {
                pre_settings.save(&self.inner.paths.settings_file())?;
                next.settings = pre_settings;
                next.rev.bump_settings();
            }
            self.inner.config.current.store(Arc::new(next));
        }
        self.mark_dirty();
        if trigger_apply {
            if pre_running && self.is_running() {
                self.apply_config_silent();
            } else if pre_running && !self.is_running() {
                self.start_core();
            } else if !pre_running && self.is_running() {
                self.stop_core();
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn replace_model_for_test(&self, model: AppModel) {
        let _guard = self.inner.config.writer.lock();
        let before = self.inner.config.state();
        let mut next = (*before).clone();
        next.model = Arc::new(model);
        self.inner.config.current.store(Arc::new(next));
    }

    #[cfg(test)]
    pub(crate) fn with_model_for_test(&self, f: impl FnOnce(&mut AppModel)) {
        let _guard = self.inner.config.writer.lock();
        let before = self.inner.config.state();
        let mut next = (*before).clone();
        let mut model = (*before.model).clone();
        f(&mut model);
        next.model = Arc::new(model);
        self.inner.config.current.store(Arc::new(next));
    }

    #[cfg(test)]
    pub(crate) fn with_settings_for_test(&self, f: impl FnOnce(&mut Settings)) {
        let _guard = self.inner.config.writer.lock();
        let before = self.inner.config.state();
        let mut next = (*before).clone();
        let mut settings = (*before.settings).clone();
        f(&mut settings);
        next.settings = Arc::new(settings);
        self.inner.config.current.store(Arc::new(next));
    }

    #[cfg(test)]
    pub(crate) fn set_active_profile_for_test(&self, id: Option<String>) {
        let _guard = self.inner.config.writer.lock();
        let before = self.inner.config.state();
        let mut next = (*before).clone();
        next.profile_id = id.clone();
        next.rev.profile_id = id;
        self.inner.config.current.store(Arc::new(next));
    }

    #[cfg(test)]
    pub(crate) fn with_subscriptions_for_test(
        &self,
        f: impl FnOnce(&mut Vec<crate::subscription::Subscription>),
    ) {
        let _guard = self.inner.config.writer.lock();
        let before = self.inner.config.state();
        let mut next = (*before).clone();
        let mut subs = (*before.subscriptions).clone();
        f(&mut subs);
        next.subscriptions = Arc::new(subs);
        self.inner.config.current.store(Arc::new(next));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::AppPaths;

    fn test_service() -> (AppService, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let service = AppService::with_paths(AppPaths::from_root(dir.path())).unwrap();
        (service, dir)
    }

    fn install_reject_profile_update_trigger(service: &AppService) {
        let db = rusqlite::Connection::open(service.paths().database()).unwrap();
        db.execute_batch(
            "CREATE TRIGGER reject BEFORE UPDATE ON profiles BEGIN SELECT RAISE(ABORT, 'fixture'); END;",
        )
        .unwrap();
    }

    #[test]
    fn edit_model_failure_preserves_model_and_revisions() {
        let (service, _dir) = test_service();
        service
            .edit_model(&[ConfigSubdomain::Routing], |model| {
                model.name = "baseline".into();
                Ok((true, ()))
            })
            .unwrap();
        let model_before = service.model();
        let rev_before = service.revisions();

        install_reject_profile_update_trigger(&service);
        let result = service.edit_model(&[ConfigSubdomain::Routing], |model| {
            model.name = "should-not-publish".into();
            Ok((true, ()))
        });

        assert!(result.is_err());
        assert_eq!(service.model(), model_before);
        assert_eq!(service.revisions(), rev_before);
    }

    #[test]
    fn edit_model_error_or_unchanged_leaves_model_and_revisions_intact() {
        let (service, _dir) = test_service();
        let model_before = service.model();
        let rev_before = service.revisions();

        let err_result: Result<()> = service.edit_model(&[ConfigSubdomain::Dns], |model| {
            model.dns.enabled = !model.dns.enabled;
            Err(Error::config("fixture error"))
        });
        assert!(err_result.is_err());
        assert_eq!(service.model(), model_before);
        assert_eq!(service.revisions(), rev_before);

        let unchanged = service
            .edit_model(&[ConfigSubdomain::Dns], |model| {
                model.dns.enabled = !model.dns.enabled;
                Ok((false, 42usize))
            })
            .unwrap();
        assert_eq!(unchanged, 42);
        assert_eq!(service.model(), model_before);
        assert_eq!(service.revisions(), rev_before);
    }

    #[test]
    fn edit_model_bumps_only_specified_domains_and_persists() {
        let (service, _dir) = test_service();
        let rev_before = service.revisions();
        let next_enabled = !service.model().dns.enabled;

        service
            .edit_model(&[ConfigSubdomain::Dns], |model| {
                model.dns.enabled = next_enabled;
                Ok((true, ()))
            })
            .unwrap();

        let rev_after = service.revisions();
        assert_eq!(rev_after.dns, rev_before.dns + 1);
        assert_eq!(rev_after.global, rev_before.global + 1);
        assert_eq!(rev_after.nodes, rev_before.nodes);
        assert_eq!(rev_after.groups, rev_before.groups);
        assert_eq!(rev_after.routing, rev_before.routing);
        assert_eq!(rev_after.inbounds, rev_before.inbounds);
        assert_eq!(rev_after.node_selection, rev_before.node_selection);
        assert_eq!(rev_after.work_mode, rev_before.work_mode);
        assert_eq!(rev_after.settings, rev_before.settings);

        let active_id = rev_after.profile_id.expect("active profile id");
        let stored = service
            .inner
            .store
            .load_profile(&active_id)
            .unwrap()
            .unwrap()
            .model;
        assert_eq!(stored.dns.enabled, next_enabled);
        assert_eq!(service.model().dns.enabled, next_enabled);
    }

    #[test]
    fn set_dns_enabled_failure_keeps_memory_unchanged() {
        let (service, _dir) = test_service();
        service
            .edit_model(&[], |model| {
                model.name = "dns-baseline".into();
                Ok((true, ()))
            })
            .unwrap();
        let before = service.model().dns.enabled;
        let rev_before = service.revisions();

        install_reject_profile_update_trigger(&service);
        service.set_dns_enabled(!before);

        assert_eq!(service.model().dns.enabled, before);
        assert_eq!(service.revisions(), rev_before);
    }
}
