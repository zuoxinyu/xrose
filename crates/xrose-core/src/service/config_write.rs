//! Serialized model write entry points for [`AppService`].
//!
//! All mutations to `Inner::model` must go through this module so disk
//! persistence succeeds before the updated model and revisions are published.

use crate::error::{Error, Result};
use crate::model::AppModel;
use crate::settings::Settings;
use crate::util::now_unix;

use super::{AppService, ConfigSubdomain, ProfileRevisions, ToastLevel};

impl AppService {
    /// Applies `change` to a copy, persists the active profile, then publishes.
    /// `change` returns `(changed, value)`; nothing is saved or published when
    /// unchanged or on error.
    pub(crate) fn edit_model<T>(
        &self,
        domains: &[ConfigSubdomain],
        change: impl FnOnce(&mut AppModel) -> Result<(bool, T)>,
    ) -> Result<T> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.inner.paths)?;
        let mut current = self.inner.model.write();
        let mut next = current.clone();
        let (changed, value) = change(&mut next)?;
        if !changed {
            return Ok(value);
        }
        next.ensure_stable_ids();
        let profile = self.inner.store.save_active_profile(&next)?;
        *current = next;
        {
            let mut rev = self.inner.revisions.write();
            rev.profile_id = Some(profile.clone());
            if !domains.is_empty() {
                rev.bump(domains);
            }
        }
        *self.inner.active_profile.write() = Some(profile);
        drop(current);
        Ok(value)
    }

    /// Joint transactions whose durable write covers more than the profile row
    /// (mesh profiles, subscriptions). `commit` must persist everything it changes
    /// and return the next model; it is published only when `commit` succeeds.
    pub(crate) fn commit_persisted_model<T>(
        &self,
        commit: impl FnOnce(&AppModel) -> Result<(Option<(AppModel, Vec<ConfigSubdomain>)>, T)>,
    ) -> Result<T> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.inner.paths)?;
        let mut current = self.inner.model.write();
        let (next, value) = commit(&current)?;
        if let Some((next_model, domains)) = next {
            *current = next_model;
            if !domains.is_empty() {
                self.inner.revisions.write().bump(&domains);
            }
        }
        drop(current);
        Ok(value)
    }

    /// Profile switch/create: caller has already persisted `model` and the
    /// active-profile row.
    pub(crate) fn publish_profile(&self, id: String, model: AppModel) {
        *self.inner.model.write() = model;
        self.inner
            .revisions
            .write()
            .switch_profile(Some(id.clone()));
        *self.inner.active_profile.write() = Some(id);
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
    ) -> crate::mcp::error::McpResult<(bool, bool)> {
        let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.inner.paths)
            .map_err(|e| crate::mcp::error::McpError::apply_failed(e.to_string()))?;
        let mut current_model = self.inner.model.write();
        let mut current_settings = self.inner.settings.write();
        let mut next_model = current_model.clone();
        let mut next_settings = current_settings.clone();
        let (profile_changed, settings_changed, touched_domains) = {
            let rev_read = self.inner.revisions.read();
            mutator(&mut next_model, &mut next_settings, &rev_read)?
        };
        if profile_changed {
            next_model.ensure_stable_ids();
            next_model.updated_at = now_unix();
            let pid = self
                .inner
                .store
                .save_active_profile(&next_model)
                .map_err(|e| crate::mcp::error::McpError::apply_failed(e.to_string()))?;
            *current_model = next_model;
            {
                let mut rev = self.inner.revisions.write();
                rev.profile_id = Some(pid.clone());
                if !touched_domains.is_empty() {
                    rev.bump(&touched_domains);
                }
            }
            *self.inner.active_profile.write() = Some(pid);
        }
        if settings_changed {
            next_settings
                .save(&self.inner.paths.settings_file())
                .map_err(|e| crate::mcp::error::McpError::apply_failed(e.to_string()))?;
            *current_settings = next_settings;
            self.inner.revisions.write().bump_settings();
        }
        drop(current_settings);
        drop(current_model);
        drop(_write_lock);
        if profile_changed || settings_changed {
            self.mark_dirty();
        }
        Ok((profile_changed, settings_changed))
    }

    pub(crate) fn restore_pre_commit_state(
        &self,
        mut pre_model: AppModel,
        pre_settings: Settings,
        pre_running: bool,
        trigger_apply: bool,
    ) -> Result<()> {
        {
            let _write_lock = crate::mcp::owner::DirectoryWriteLock::acquire(&self.inner.paths)?;
            let mut current_model = self.inner.model.write();
            let mut current_settings = self.inner.settings.write();
            pre_model.ensure_stable_ids();
            let pid = self.inner.store.save_active_profile(&pre_model)?;
            pre_settings.save(&self.inner.paths.settings_file())?;
            *current_model = pre_model;
            *current_settings = pre_settings;
            {
                let mut rev = self.inner.revisions.write();
                rev.profile_id = Some(pid.clone());
                rev.bump_all_profile();
                rev.bump_settings();
            }
            *self.inner.active_profile.write() = Some(pid);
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
        *self.inner.model.write() = model;
    }

    #[cfg(test)]
    pub(crate) fn with_model_for_test(&self, f: impl FnOnce(&mut AppModel)) {
        let mut model = self.inner.model.write();
        f(&mut model);
    }
}
