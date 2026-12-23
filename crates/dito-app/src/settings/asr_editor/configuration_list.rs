//! Changes to the saved cloud speech configurations. Each names its configuration by id, never by place: tiles are
//! reordered and the selection moves, and a draft that is still being checked must land in the configuration it was
//! typed into.

use std::borrow::Cow;

use anyhow::Result;
use dito_core::config::{CloudAsrConfigurations, CloudAsrTemplate, Config, ConfigStore};
use dito_core::secrets::SecretStore;
use serde_json::Value;

/// The saved list, or the bundled templates before anything was saved and after the list was emptied by hand.
pub(super) fn of(config: &Config) -> Cow<'_, CloudAsrConfigurations> {
    match &config.asr.cloud_asr {
        Some(list) if !list.items.is_empty() => Cow::Borrowed(list),
        _ => Cow::Owned(CloudAsrConfigurations::default()),
    }
}

/// The first change saves the bundled templates that stood in for the list.
fn of_mut(config: &mut Config) -> &mut CloudAsrConfigurations {
    let list = config.asr.cloud_asr.get_or_insert_with(CloudAsrConfigurations::default);
    if list.items.is_empty() {
        *list = CloudAsrConfigurations::default();
    }
    list
}

pub(super) fn select(cfg: &ConfigStore, id: &str) -> Result<()> {
    cfg.update(|config| {
        of_mut(config).select(id);
    })?;
    Ok(())
}

/// A blank name is refused and the last one stays.
pub(super) fn rename(cfg: &ConfigStore, id: &str, name: &str) -> Result<()> {
    cfg.update(|config| {
        of_mut(config).rename(id, name);
    })?;
    Ok(())
}

/// Put `id` at `index` of the list as it is afterwards.
pub(super) fn move_to(cfg: &ConfigStore, id: &str, index: usize) -> Result<()> {
    cfg.update(|config| {
        of_mut(config).move_to(id, index);
    })?;
    Ok(())
}

/// Also selects the new configuration.
pub(super) fn add(cfg: &ConfigStore, template: CloudAsrTemplate, name: &str) -> Result<String> {
    let mut added = String::new();
    cfg.update(|config| added = of_mut(config).add_from_template(template, name))?;
    Ok(added)
}

/// The copy is selected and does not get the key. `None` when there is no `id`.
pub(super) fn duplicate(cfg: &ConfigStore, id: &str, name: &str) -> Result<Option<String>> {
    let mut copy = None;
    cfg.update(|config| copy = of_mut(config).duplicate(id, name))?;
    Ok(copy)
}

/// Also removes the key, and selects the neighbour when `id` was in use. `false` for the last configuration, which
/// stays, and for an unknown id.
pub(super) fn remove(cfg: &ConfigStore, secrets: &dyn SecretStore, id: &str) -> Result<bool> {
    Ok(cfg.remove_cloud_asr_configuration(id, secrets)?)
}

/// `saved` is [the mask](crate::settings::saved_key::MASK) while the stored key has not been read.
pub(super) struct KeyChange<'a> {
    pub typed: &'a str,
    pub saved: &'a str,
}

/// Touches nothing but configuration `id`: not the selection, not another configuration. The configuration is saved
/// first so a failed disk write never touches the Keychain; if a subsequent Keychain write fails, the configuration is
/// rolled back to its previous value so an old secret is never paired with a new endpoint. The Keychain is never read
/// here. `false` when no configuration has that id any more: it was deleted while its draft was still being checked,
/// and neither its JSON nor its key may come back.
pub(super) fn save_draft(
    cfg: &ConfigStore,
    secrets: &dyn SecretStore,
    id: &str,
    config: Value,
    key: &KeyChange<'_>,
) -> Result<bool> {
    let mut previous = None;
    let mut found = false;
    cfg.update(|current| {
        if of(current).items.iter().any(|configuration| configuration.id == id) {
            let was_none = current.asr.cloud_asr.is_none();
            if let Some(configuration) = of_mut(current).items.iter_mut().find(|configuration| configuration.id == id) {
                let old_config = std::mem::replace(&mut configuration.config, config);
                previous = Some((was_none, old_config));
                found = true;
            }
        }
    })?;
    if !found {
        return Ok(false);
    }
    if key.typed != key.saved
        && key.typed != crate::settings::saved_key::MASK
        && let Err(error) = write_key(secrets, &dito_core::secrets::asr_account(id), key.typed)
    {
        if let Some((was_none, old_config)) = previous
            && let Err(rollback) = cfg.update(|current| {
                if let Some(list) = current.asr.cloud_asr.as_mut()
                    && let Some(configuration) = list.items.iter_mut().find(|configuration| configuration.id == id)
                {
                    configuration.config = old_config;
                    if was_none && *list == CloudAsrConfigurations::default() {
                        current.asr.cloud_asr = None;
                    }
                }
            })
        {
            tracing::warn!(%rollback, "could not roll back the speech configuration after a Keychain failure");
        }
        return Err(error);
    }
    Ok(true)
}

/// An emptied key is removed instead of stored.
fn write_key(secrets: &dyn SecretStore, account: &str, key: &str) -> Result<()> {
    if key.is_empty() { secrets.delete(account) } else { secrets.set(account, key) }?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use dito_core::secrets::MemorySecrets;
    use serde_json::json;

    use super::*;
    use crate::settings::saved_key::MASK;

    fn store() -> (tempfile::TempDir, ConfigStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::open(dir.path().join("config.toml")).unwrap();
        (dir, store)
    }

    fn ids(cfg: &ConfigStore) -> Vec<String> {
        of(&cfg.get()).items.iter().map(|configuration| configuration.id.clone()).collect()
    }

    fn config_of(cfg: &ConfigStore, id: &str) -> Value {
        let saved = cfg.get();
        let configuration = of(&saved).items.iter().find(|configuration| configuration.id == id).cloned();
        configuration.unwrap().config
    }

    #[test]
    fn every_change_reaches_the_file_and_names_its_configuration_by_id() {
        let (dir, cfg) = store();
        let added = add(&cfg, CloudAsrTemplate::ALL[1], "Mine").unwrap();
        assert!(added.starts_with("qwen_asr-"), "{added}");
        let copy = duplicate(&cfg, "openrouter", "Copy").unwrap().unwrap();
        assert_eq!(duplicate(&cfg, "missing", "Copy").unwrap(), None);
        rename(&cfg, &added, "Renamed").unwrap();
        rename(&cfg, &added, "   ").unwrap();
        move_to(&cfg, &copy, 0).unwrap();
        select(&cfg, "qwen_asr").unwrap();

        // The file holds what the store holds: the first change saved the templates, the rest followed.
        let on_disk = ConfigStore::open(dir.path().join("config.toml")).unwrap().get();
        let configurations = on_disk.asr.cloud_asr.as_ref().unwrap();
        let named: Vec<_> = configurations.items.iter().map(|p| (p.id.as_str(), p.name.as_str())).collect();
        assert_eq!(
            named,
            [
                (copy.as_str(), "Copy"),
                ("funasr", "FunASR"),
                ("qwen_asr", "Qwen ASR"),
                ("openrouter", "OpenRouter"),
                (added.as_str(), "Renamed"),
            ],
            "a blank name was refused, the copy moved to the front"
        );
        assert_eq!(configurations.selected, "qwen_asr");
    }

    #[test]
    fn a_draft_lands_in_its_own_configuration_whatever_the_selection_and_the_order() {
        let (_dir, cfg) = store();
        let secrets = MemorySecrets::default();
        secrets.set("asr.qwen_asr", "other key").unwrap();
        move_to(&cfg, "funasr", 2).unwrap();
        select(&cfg, "qwen_asr").unwrap();
        let before = cfg.get().asr.cloud_asr.clone().unwrap();

        let mut draft = config_of(&cfg, "funasr");
        draft["connection"]["model"] = json!("paraformer-v2");
        let key = KeyChange { typed: "typed key", saved: "" };
        assert!(save_draft(&cfg, &secrets, "funasr", draft.clone(), &key).unwrap());

        let after = cfg.get().asr.cloud_asr.clone().unwrap();
        assert_eq!(config_of(&cfg, "funasr"), draft);
        assert_eq!(after.selected, before.selected, "saving a draft never selects its configuration");
        assert_eq!(ids(&cfg), before.items.iter().map(|p| p.id.clone()).collect::<Vec<_>>(), "nor reorders");
        for configuration in before.items.iter().filter(|p| p.id != "funasr") {
            assert_eq!(
                config_of(&cfg, &configuration.id),
                configuration.config,
                "{} was not touched",
                configuration.id
            );
        }
        assert_eq!(secrets.get("asr.funasr").unwrap().as_deref(), Some("typed key"));
        assert_eq!(secrets.get("asr.qwen_asr").unwrap().as_deref(), Some("other key"));

        // An emptied key leaves the Keychain; an unchanged key is not written at all.
        let emptied = KeyChange { typed: "", saved: "typed key" };
        assert!(save_draft(&cfg, &secrets, "funasr", draft.clone(), &emptied).unwrap());
        assert_eq!(secrets.get("asr.funasr").unwrap(), None);
        secrets.set("asr.funasr", "kept").unwrap();
        let unchanged = KeyChange { typed: "same", saved: "same" };
        assert!(save_draft(&cfg, &secrets, "funasr", draft.clone(), &unchanged).unwrap());
        assert_eq!(secrets.get("asr.funasr").unwrap().as_deref(), Some("kept"));
        let masked = KeyChange { typed: MASK, saved: MASK };
        assert!(save_draft(&cfg, &secrets, "funasr", draft.clone(), &masked).unwrap());
        assert_eq!(secrets.get("asr.funasr").unwrap().as_deref(), Some("kept"), "a key shown masked is never written");
        let replaced = KeyChange { typed: "replaced", saved: MASK };
        assert!(save_draft(&cfg, &secrets, "funasr", draft, &replaced).unwrap());
        assert_eq!(secrets.get("asr.funasr").unwrap().as_deref(), Some("replaced"));
    }

    #[test]
    fn a_draft_of_a_deleted_configuration_comes_back_neither_as_json_nor_as_key() {
        let (_dir, cfg) = store();
        let secrets = MemorySecrets::default();
        secrets.set("asr.funasr", "key").unwrap();
        assert!(remove(&cfg, &secrets, "funasr").unwrap());
        assert_eq!(secrets.get("asr.funasr").unwrap(), None);

        let late = KeyChange { typed: "typed just before the delete", saved: "key" };
        assert!(!save_draft(&cfg, &secrets, "funasr", json!({"version": 1}), &late).unwrap());
        assert_eq!(secrets.get("asr.funasr").unwrap(), None, "the key of a deleted configuration is not written back");
        assert!(!ids(&cfg).contains(&"funasr".to_owned()));
        assert_eq!(cfg.get().asr.cloud_asr.as_ref().unwrap().selected, "qwen_asr", "the neighbour took over");
        assert!(!remove(&cfg, &secrets, "funasr").unwrap(), "an id nobody has is not a removal");
    }

    #[test]
    fn a_save_that_fails_leaves_the_key_as_it_was() {
        let (dir, cfg) = store();
        let secrets = crate::settings::saved_key::tests::RecordingSecrets::default();
        secrets.set("asr.qwen_asr", "old").unwrap();
        // A directory where the file belongs: every write fails.
        std::fs::create_dir(dir.path().join("config.toml")).unwrap();

        let before_qwen = config_of(&cfg, "qwen_asr");
        let mut draft = before_qwen.clone();
        draft["connection"]["base_url"] = json!("https://other.example/asr");
        draft["connection"]["model"] = json!("changed");

        let replace_known = KeyChange { typed: "new", saved: "old" };
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft.clone(), &replace_known).is_err());
        assert_eq!(config_of(&cfg, "qwen_asr"), before_qwen, "the configuration did not change either");

        let replace_masked = KeyChange { typed: "new-from-mask", saved: MASK };
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft.clone(), &replace_masked).is_err());
        assert_eq!(config_of(&cfg, "qwen_asr"), before_qwen, "the old endpoint stays committed");

        let clear_masked = KeyChange { typed: "", saved: MASK };
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft.clone(), &clear_masked).is_err());
        assert_eq!(config_of(&cfg, "qwen_asr"), before_qwen, "the old endpoint stays committed");

        let before_openrouter = config_of(&cfg, "openrouter");
        let first_key = KeyChange { typed: "new", saved: "" };
        assert!(save_draft(&cfg, &secrets, "openrouter", draft, &first_key).is_err());
        assert_eq!(config_of(&cfg, "openrouter"), before_openrouter);

        assert_eq!(secrets.gets(), 0, "a failed config save never reads the Keychain");
        assert_eq!(
            secrets.get("asr.qwen_asr").unwrap().as_deref(),
            Some("old"),
            "the original secret was never touched"
        );
        assert_eq!(secrets.get("asr.openrouter").unwrap(), None, "a key that did not exist before was never written");
    }

    #[test]
    fn a_keychain_write_failure_does_not_publish_a_new_endpoint() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        #[derive(Default)]
        struct LockedSecrets {
            gets: AtomicUsize,
        }
        impl SecretStore for LockedSecrets {
            fn get(&self, _: &str) -> std::result::Result<Option<String>, dito_core::secrets::SecretError> {
                self.gets.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }
            fn has(&self, _: &str) -> bool {
                true
            }
            fn set(&self, _: &str, _: &str) -> std::result::Result<(), dito_core::secrets::SecretError> {
                Err(dito_core::secrets::SecretError::Backend("locked".into()))
            }
            fn delete(&self, _: &str) -> std::result::Result<(), dito_core::secrets::SecretError> {
                Err(dito_core::secrets::SecretError::Backend("locked".into()))
            }
        }

        let (dir, cfg) = store();
        let secrets = LockedSecrets::default();
        let before = config_of(&cfg, "qwen_asr");
        let mut draft = before.clone();
        draft["connection"]["base_url"] = json!("https://other.example/asr");

        let replace = KeyChange { typed: "new-key", saved: MASK };
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft.clone(), &replace).is_err());
        assert_eq!(config_of(&cfg, "qwen_asr"), before, "a failed Keychain set must roll back the new endpoint");
        assert!(cfg.get().asr.cloud_asr.is_none(), "initial default state is also restored");

        let first = KeyChange { typed: "new-key", saved: "" };
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft.clone(), &first).is_err());
        assert_eq!(config_of(&cfg, "qwen_asr"), before, "a failed first Keychain set must roll back the new endpoint");

        let clear = KeyChange { typed: "", saved: MASK };
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft.clone(), &clear).is_err());
        assert_eq!(config_of(&cfg, "qwen_asr"), before, "a failed Keychain delete must roll back the new endpoint");

        // Also verify rollback when `cloud_asr` was already materialized on disk.
        select(&cfg, "qwen_asr").unwrap();
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft.clone(), &replace).is_err());
        assert_eq!(config_of(&cfg, "qwen_asr"), before, "materialized config rolls back after Keychain set failure");
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft, &clear).is_err());
        assert_eq!(config_of(&cfg, "qwen_asr"), before, "materialized config rolls back after Keychain delete failure");
        assert_eq!(cfg.get().asr.cloud_asr.as_ref().unwrap().selected, "qwen_asr");

        assert_eq!(secrets.gets.load(Ordering::SeqCst), 0, "saving a draft never reads the Keychain");
        let on_disk = ConfigStore::open(dir.path().join("config.toml")).unwrap();
        assert_eq!(config_of(&on_disk, "qwen_asr"), before, "the new endpoint is not left on disk");
    }

    #[test]
    fn saving_drafts_over_a_masked_key_never_reads_the_keychain() {
        let (_dir, cfg) = store();
        let secrets = crate::settings::saved_key::tests::RecordingSecrets::default();
        secrets.set("asr.qwen_asr", "sk-original").unwrap();

        let mut draft = config_of(&cfg, "qwen_asr");
        draft["connection"]["model"] = json!("qwen3-asr-edited");
        let untouched = KeyChange { typed: MASK, saved: MASK };
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft.clone(), &untouched).unwrap());
        assert_eq!(secrets.gets(), 0, "saving non-key edits never reads the stored key");
        assert!(secrets.has("asr.qwen_asr"));

        let unchanged_empty = KeyChange { typed: "", saved: "" };
        assert!(save_draft(&cfg, &secrets, "openrouter", draft.clone(), &unchanged_empty).unwrap());
        assert_eq!(secrets.gets(), 0, "saving without a key change never reads the Keychain");

        let replaced = KeyChange { typed: "sk-updated", saved: MASK };
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft.clone(), &replaced).unwrap());
        assert_eq!(secrets.gets(), 0, "replacing a masked key never reads the old one");

        let cleared = KeyChange { typed: "", saved: "sk-updated" };
        assert!(save_draft(&cfg, &secrets, "qwen_asr", draft, &cleared).unwrap());
        assert_eq!(secrets.gets(), 0, "clearing a key never reads it");
        assert!(!secrets.has("asr.qwen_asr"));
    }
}
