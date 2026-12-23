use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::watch;

use super::migrate::{self, SCHEMA_VERSION, UpgradeError};
use super::{CloudAsrConfigurations, Config, ConfigError};
use crate::secrets::SecretStore;

type Result<T> = std::result::Result<T, ConfigError>;

pub struct ConfigStore {
    path: PathBuf,
    tx: watch::Sender<Arc<Config>>,
    updating: Mutex<()>,
}

impl ConfigStore {
    /// A missing file yields the defaults and writes nothing. An older file is upgraded first, its original kept as
    /// `<file>.v<old version>.bak`. A newer file is refused and left untouched.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let (cfg, found) = match std::fs::read_to_string(&path) {
            Ok(text) => load(&path, &text)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), SCHEMA_VERSION),
            Err(source) => return Err(ConfigError::Read { path, source }),
        };
        let (tx, _) = watch::channel(Arc::new(cfg));
        let store = Self { path, tx, updating: Mutex::new(()) };
        if found < SCHEMA_VERSION {
            back_up(&store.path, found)?;
            store.write(&store.get())?;
        }
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self) -> Arc<Config> {
        self.tx.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<Config>> {
        self.tx.subscribe()
    }

    /// Apply `f`, persist atomically, then notify subscribers. Nothing is notified if the write fails. Updates from
    /// several threads run one after another, each on the result of the one before; `f` must not call `update`.
    pub fn update(&self, f: impl FnOnce(&mut Config)) -> Result<()> {
        // The lock guards no data, so one left poisoned by a panic in `f` is still good: nothing was saved or sent.
        let _updating = self.updating.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = (*self.get()).clone();
        f(&mut next);
        if next == *self.get() {
            return Ok(());
        }
        self.write(&next)?;
        self.tx.send_replace(Arc::new(next));
        Ok(())
    }

    /// The last configuration and its key stay: `false`.
    pub fn remove_cloud_text_configuration(&self, id: &str, secrets: &dyn SecretStore) -> Result<bool> {
        self.remove_configuration(secrets, |c| {
            c.text_model.text_configurations_mut(c.general.lang()).remove(id).map(|removed| removed.account())
        })
    }

    /// The last configuration and its key stay: `false`.
    pub fn remove_cloud_asr_configuration(&self, id: &str, secrets: &dyn SecretStore) -> Result<bool> {
        self.remove_configuration(secrets, |c| {
            let list = c.asr.cloud_asr.get_or_insert_with(CloudAsrConfigurations::default);
            list.remove(id).map(|removed| removed.account())
        })
    }

    /// `remove` takes a configuration out of its list and returns its Keychain account. The list is saved first, so a
    /// failed save keeps the configuration and its key together. A key that cannot be deleted stays in the Keychain
    /// under an id that is never used again: that is logged, because the configuration is gone either way.
    fn remove_configuration(
        &self,
        secrets: &dyn SecretStore,
        remove: impl FnOnce(&mut Config) -> Option<String>,
    ) -> Result<bool> {
        let mut account = None;
        self.update(|c| account = remove(c))?;
        let Some(account) = account else { return Ok(false) };
        if let Err(error) = secrets.delete(&account) {
            tracing::warn!("could not delete the API key of a removed entry: {error}");
        }
        Ok(true)
    }

    fn write(&self, cfg: &Config) -> Result<()> {
        write_file(&self.path, cfg)
    }
}

/// Write `cfg` to `path` through a temporary file beside it, so a crash leaves the old file or the new one, never a
/// half-written one.
pub(super) fn write_file(path: &Path, cfg: &Config) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = toml::to_string_pretty(cfg)?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn load(path: &Path, text: &str) -> Result<(Config, u32)> {
    let invalid = |source| ConfigError::Invalid { path: path.to_owned(), source };
    let mut table = text.parse::<toml::Table>().map_err(invalid)?;
    let found = migrate::upgrade(&mut table).map_err(|e| match e {
        UpgradeError::Malformed(source) => invalid(source),
        UpgradeError::Newer(found) => {
            ConfigError::NewerSchema { path: path.to_owned(), found, supported: SCHEMA_VERSION }
        }
    })?;
    let cfg: Config = table.try_into().map_err(invalid)?;
    Ok((cfg, found))
}

/// Keep the file as it was before an upgrade, as `<file>.v<version>.bak` beside it. A backup that already exists is the
/// older original and stays.
fn back_up(path: &Path, version: u32) -> std::io::Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".v{version}.bak"));
    let backup = PathBuf::from(name);
    if backup.try_exists()? {
        return Ok(());
    }
    // Copy under a temporary name first: a copy that fails midway must not leave a truncated file that a later run
    // would trust as the backup.
    let partial = backup.with_extension("bak.tmp");
    std::fs::copy(path, &partial)?;
    std::fs::rename(&partial, &backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        Appearance, CloudAsrConfigurations, DEFAULT_SHORTCUT, DEFAULT_TEXT_LOCAL, MusicMuteMode, ReasoningEffort,
    };
    use crate::i18n::Lang;
    use crate::prompts::default_set;

    fn config_file(contents: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, contents).unwrap();
        (dir, path)
    }

    fn file_count(dir: &tempfile::TempDir) -> usize {
        std::fs::read_dir(dir.path()).unwrap().count()
    }

    #[test]
    fn missing_file_yields_defaults_and_update_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let store = ConfigStore::open(&path).unwrap();
        assert_eq!(*store.get(), Config::default());
        assert!(!path.exists(), "opening alone writes nothing");
        store.update(|c| c.general.launch_at_login = false).unwrap();
        let reopened = ConfigStore::open(&path).unwrap();
        assert!(!reopened.get().general.launch_at_login);
    }

    #[test]
    fn unknown_or_missing_fields_fall_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[general]\nsound_effects = false\n").unwrap(); // removed field: ignored
        let cfg = ConfigStore::open(&path).unwrap().get();
        assert_eq!(cfg.general.shortcut, DEFAULT_SHORTCUT);
        assert_eq!(cfg.general.music_mute, MusicMuteMode::Auto, "legacy config without the field mutes by default");
        assert_eq!(cfg.general.hud_appearance, Appearance::Dark);
        assert_eq!(cfg.text_model.local_model, DEFAULT_TEXT_LOCAL);
    }

    #[test]
    fn subscribers_see_updates_but_noop_updates_are_silent() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::open(dir.path().join("c.toml")).unwrap();
        let mut rx = store.subscribe();
        store.update(|_| {}).unwrap();
        assert!(!rx.has_changed().unwrap());
        store.update(|c| c.onboarded = true).unwrap();
        assert!(rx.has_changed().unwrap());
        assert!(rx.borrow_and_update().onboarded);
    }

    #[test]
    fn concurrent_updates_all_land_in_memory_and_on_disk() {
        const WRITERS: usize = 8;
        const ROUNDS: usize = 8;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let store = ConfigStore::open(&path).unwrap();
        let start = std::sync::Barrier::new(WRITERS);
        std::thread::scope(|scope| {
            for writer in 0..WRITERS {
                let (store, start) = (&store, &start);
                scope.spawn(move || {
                    start.wait();
                    for round in 0..ROUNDS {
                        let key = format!("local:{writer}-{round}");
                        store.update(|c| drop(c.chat.thinking.insert(key, "on".into()))).unwrap();
                    }
                });
            }
        });

        let expected: Vec<String> =
            (0..WRITERS).flat_map(|writer| (0..ROUNDS).map(move |round| format!("local:{writer}-{round}"))).collect();
        let saved = |config: Arc<Config>| config.chat.thinking.keys().cloned().collect::<Vec<_>>();
        assert_eq!(saved(store.get()), expected);
        assert_eq!(saved(ConfigStore::open(&path).unwrap().get()), expected, "on disk");
        assert_eq!(file_count(&dir), 1, "no temporary file is left");
    }

    #[test]
    fn invalid_toml_is_an_error_not_silent_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "general = [").unwrap();
        assert!(matches!(ConfigStore::open(&path), Err(ConfigError::Invalid { .. })));
    }

    #[test]
    fn cloud_speech_nulls_and_custom_requests_survive_toml_storage() {
        let mut config = Config::default();
        let mut configurations = CloudAsrConfigurations::default();
        configurations.select("openrouter");
        configurations.items[2].config["connection"]["model"] = "my-model".into();
        configurations.items[2].config["language_map"]["ja"] = "JP".into();
        config.asr.cloud_asr = Some(configurations);
        let encoded = toml::to_string(&config).unwrap();
        let decoded: Config = toml::from_str(&encoded).unwrap();
        assert_eq!(config, decoded);
        assert!(decoded.asr.cloud_asr.unwrap().active().unwrap().config["language_map"]["auto"].is_null());
    }

    #[test]
    fn reasoning_effort_accepts_future_values_and_empty_default() {
        for value in ["low", "", "xhigh", "provider-new-value"] {
            let effort: ReasoningEffort = value.to_owned().into();
            assert_eq!(effort.as_str(), value);
            assert_eq!(serde_json::to_string(&effort).unwrap(), serde_json::to_string(value).unwrap());
        }
    }

    #[test]
    fn legacy_file_is_upgraded_once_and_the_original_is_kept() {
        let original = "onboarded = true\n\n[general]\nshortcut = \"LeftOption\"\n";
        let (dir, path) = config_file(original);

        let cfg = ConfigStore::open(&path).unwrap().get();
        assert!(cfg.onboarded);
        assert_eq!(cfg.general.shortcut, "LeftOption");
        assert_eq!(cfg.schema_version, SCHEMA_VERSION);
        assert_eq!(std::fs::read(dir.path().join("config.toml.v0.bak")).unwrap(), original.as_bytes());
        let upgraded = std::fs::read_to_string(&path).unwrap();
        assert!(upgraded.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")), "{upgraded}");

        assert_eq!(ConfigStore::open(&path).unwrap().get(), cfg);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), upgraded);
        assert_eq!(file_count(&dir), 2);
    }

    #[test]
    fn an_existing_backup_is_never_replaced() {
        let (dir, path) = config_file("onboarded = true\n");
        let backup = dir.path().join("config.toml.v0.bak");
        std::fs::write(&backup, "the first original").unwrap();

        assert!(ConfigStore::open(&path).unwrap().get().onboarded);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "the first original");
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("schema_version"), "the file is still upgraded");
    }

    #[test]
    fn prompts_saved_before_the_scaffold_are_replaced_by_the_defaults_and_kept_in_the_backup() {
        let (dir, path) = config_file("[prompts.ja]\nbase = \"my existing rule\"\n");

        let prompts = ConfigStore::open(path).unwrap().get().prompts.clone();
        assert_eq!(prompts.ja, default_set(Lang::Ja));
        let backup = std::fs::read_to_string(dir.path().join("config.toml.v0.bak")).unwrap();
        assert!(backup.contains("my existing rule"));
    }

    #[test]
    fn a_version_one_cloud_speech_list_keeps_its_selection_edits_and_keychain_account() {
        let edited = r#"{"connection":{"model":"my-model"},"language_map":{"auto":null,"ja":"JP"}}"#;
        let untouched = "{}";
        let (dir, path) = config_file(&format!(
            r#"
schema_version = 1

[asr]
source = "provider"

[asr.cloud_asr]
selected = 2
profiles = ['{untouched}', '{untouched}', '{edited}']
"#
        ));

        let cfg = ConfigStore::open(&path).unwrap().get();
        let configurations = cfg.asr.cloud_asr.as_ref().unwrap();
        assert_eq!(configurations.selected, "openrouter");
        let active = configurations.active().unwrap();
        assert_eq!(active.id, "openrouter");
        assert_eq!(active.account(), "asr.openrouter", "the Keychain account is the one the position had");
        assert_eq!(configurations.active_name(), Some("OpenRouter"));
        let expected: serde_json::Value = serde_json::from_str(edited).unwrap();
        assert_eq!(active.config, expected, "edits and nulls stay");
        assert!(dir.path().join("config.toml.v1.bak").exists(), "the original is kept");

        assert_eq!(ConfigStore::open(&path).unwrap().get(), cfg);
    }

    #[test]
    fn a_version_two_file_keeps_its_polish_behavior_as_configurations_and_the_original_is_kept() {
        let original = r#"schema_version = 2
onboarded = true

[general]
display_language = "ja"

[asr]
source = "local"
local_model = "qwen3-asr-1.7b"

[asr.provider]
kind = "azure"

[asr.provider.azure]
endpoint = ""
deployment = ""
reasoning_effort = "low"

[polish]
enabled = true
source = "provider"
local_model = "qwen3.5-9b-instruct"

[polish.provider]
kind = "compat"

[polish.provider.azure]
endpoint = "https://dito.openai.azure.com/"
deployment = "gpt-6.1-terra"
reasoning_effort = "low"

[polish.provider.bedrock]
profile = "work"
region = "ap-northeast-1"
model_id = "jp.anthropic.claude-sonnet-4-5"
reasoning_effort = "low"

[polish.provider.compat]
base_url = "https://router.example/v1"
model = "vendor/model"
reasoning_effort = "minimal"
"#;
        let (dir, path) = config_file(original);

        let cfg = ConfigStore::open(&path).unwrap().get();
        let configurations = cfg.text_model.text_configurations(cfg.general.lang());
        assert_eq!(configurations.selected, "compat", "the selected form stays selected");
        let compat = configurations.active().unwrap();
        assert_eq!(
            (compat.name.as_str(), compat.target.address(), compat.target.model()),
            ("OpenAI 互換 API", "https://router.example/v1", "vendor/model")
        );
        assert_eq!(compat.params.reasoning_effort.as_str(), "minimal");
        assert_eq!(compat.account(), "polish.compat", "the key saved under the old account keeps working");
        assert_eq!(cfg.text_model.label(), "compat:vendor/model");
        let bedrock = configurations.get("bedrock").unwrap();
        assert_eq!((bedrock.params.temperature, bedrock.params.max_tokens), (Some(0.2), Some(2048)));
        assert_eq!(bedrock.params.reasoning_effort.as_str(), "low");
        assert_eq!(configurations.get("azure").unwrap().account(), "polish.azure");
        assert!(cfg.onboarded && cfg.asr.cloud_asr.is_none(), "the rest of the file is as it was");

        assert_eq!(std::fs::read(dir.path().join("config.toml.v2.bak")).unwrap(), original.as_bytes());
        let upgraded = std::fs::read_to_string(&path).unwrap();
        assert!(upgraded.starts_with(&format!("schema_version = {}\n", crate::config::SCHEMA_VERSION)), "{upgraded}");
        assert!(upgraded.contains("[text_model.cloud_text]"), "{upgraded}");
        assert!(!upgraded.contains("[polish.provider") && !upgraded.contains("[asr.provider"), "{upgraded}");

        assert_eq!(ConfigStore::open(&path).unwrap().get(), cfg);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), upgraded);
        assert_eq!(file_count(&dir), 2);
    }

    #[test]
    fn configurations_and_local_parameters_survive_toml_and_the_speech_section_stays_free_of_them() {
        use crate::config::{CloudTextConfigurations, CloudTextTemplate, LocalTextParams};
        let mut config = Config::default();
        let mut configurations = CloudTextConfigurations::new(Lang::En);
        let added = configurations.add_from_template(CloudTextTemplate::Azure, "Mine");
        let mine = configurations.get_mut(&added).unwrap();
        *mine.target.model_mut() = "gpt-x".into();
        mine.params.temperature = Some(0.7);
        mine.params.max_tokens = Some(300);
        mine.params.extra = serde_json::from_str(r#"{"seed": 7, "stop": null}"#).unwrap();
        config.text_model.cloud_text = Some(configurations);
        let params =
            LocalTextParams { temperature: Some(0.3), top_p: Some(0.8), top_k: Some(40), max_tokens: Some(512) };
        config.text_model.set_local_params("qwen3.5-9b-instruct", params);
        config.text_model.set_local_params("qwen3.5-2b-instruct", LocalTextParams::default());

        let encoded = toml::to_string(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&encoded).unwrap(), config);
        let table: toml::Table = encoded.parse().unwrap();
        assert!(table["asr"].get("cloud_text").is_none() && table["asr"].get("local_params").is_none());
        assert!(table["text_model"].get("cloud_asr").is_none());
        assert_eq!(
            table["text_model"]["local_params"].as_table().unwrap().len(),
            1,
            "parameters that set nothing are not kept"
        );
        assert_eq!(config.text_model.local_params_for("qwen3.5-9b-instruct"), params);
        assert_eq!(config.text_model.local_params_for("other"), LocalTextParams::default());
    }

    #[test]
    fn removing_a_polish_or_speech_configuration_saves_the_list_and_deletes_its_key() {
        use crate::secrets::{MemorySecrets, SecretError};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let store = ConfigStore::open(&path).unwrap();
        let secrets = MemorySecrets::default();
        for account in ["polish.azure", "polish.bedrock", "polish.compat", "asr.funasr", "asr.openrouter"] {
            secrets.set(account, "key").unwrap();
        }

        assert!(store.remove_cloud_text_configuration("azure", &secrets).unwrap());
        let config = store.get();
        let list = config.text_model.text_configurations(config.general.lang());
        assert_eq!(list.items.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["bedrock", "compat"]);
        assert_eq!(list.selected, "bedrock");
        assert_eq!(secrets.get("polish.azure").unwrap(), None);
        assert_eq!(secrets.get("polish.compat").unwrap().as_deref(), Some("key"));
        let reopened = ConfigStore::open(&path).unwrap().get();
        assert_eq!(reopened.text_model.text_configurations(reopened.general.lang()).items.len(), 2, "on disk");

        assert!(store.remove_cloud_text_configuration("bedrock", &secrets).unwrap());
        assert!(!store.remove_cloud_text_configuration("compat", &secrets).unwrap());
        assert!(!store.remove_cloud_text_configuration("missing", &secrets).unwrap());
        assert_eq!(secrets.get("polish.compat").unwrap().as_deref(), Some("key"));

        assert!(store.remove_cloud_asr_configuration("funasr", &secrets).unwrap());
        assert_eq!(secrets.get("asr.funasr").unwrap(), None);
        assert_eq!(secrets.get("asr.openrouter").unwrap().as_deref(), Some("key"));
        assert_eq!(store.get().asr.cloud_asr.as_ref().unwrap().selected, "qwen_asr");

        // A Keychain that refuses the deletion does not bring the configuration back.
        struct Locked;
        impl SecretStore for Locked {
            fn get(&self, _: &str) -> std::result::Result<Option<String>, SecretError> {
                Ok(None)
            }
            fn has(&self, _: &str) -> bool {
                false
            }
            fn set(&self, _: &str, _: &str) -> std::result::Result<(), SecretError> {
                Err(SecretError::Backend("locked".into()))
            }
            fn delete(&self, _: &str) -> std::result::Result<(), SecretError> {
                Err(SecretError::Backend("locked".into()))
            }
        }
        assert!(store.remove_cloud_asr_configuration("qwen_asr", &Locked).unwrap());
        assert_eq!(store.get().asr.cloud_asr.as_ref().unwrap().items.len(), 1);
    }

    #[test]
    fn version_fourteen_keeps_the_primary_shortcuts_and_press_style() {
        let old = "schema_version = 14\n[general]\nshortcut = 'F8'\ncommand_shortcut = 'F9'\nrecord_mode = 'hold'\n";
        let (dir, path) = config_file(old);
        let migrated = ConfigStore::open(&path).unwrap();
        let config = migrated.get();
        assert_eq!(config.general.shortcut, "F8");
        assert_eq!(config.general.command_shortcut, "F9");
        assert_eq!(config.general.record_mode, crate::config::RecordMode::Hold);
        assert_eq!(config.general.secondary_shortcut, None);
        assert_eq!(config.general.secondary_command_shortcut, None);
        assert_eq!(std::fs::read_to_string(dir.path().join("config.toml.v14.bak")).unwrap(), old);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")) && !saved.contains("secondary_"));
        assert_eq!(ConfigStore::open(path).unwrap().get(), config);
    }

    #[test]
    fn version_eighteen_upgrades_in_place_and_mouse_shortcuts_round_trip() {
        let old = "schema_version = 18\n[general]\nshortcut = 'RightOption'\nsecondary_shortcut = 'F8'\n";
        let (dir, path) = config_file(old);
        let store = ConfigStore::open(&path).unwrap();
        assert_eq!(store.get().general.shortcut, "RightOption");
        assert_eq!(store.get().general.secondary_shortcut.as_deref(), Some("F8"));
        assert_eq!(std::fs::read_to_string(dir.path().join("config.toml.v18.bak")).unwrap(), old);

        store
            .update(|c| {
                c.general.shortcut = "Mouse4".into();
                c.general.command_shortcut = "Shift+Mouse5".into();
                c.general.secondary_command_shortcut = Some("Command+Mouse3".into());
                c.general.tools_shortcut = "Mouse5".into();
            })
            .unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")), "{saved}");
        let reopened = ConfigStore::open(&path).unwrap().get();
        assert_eq!(reopened, store.get());
        assert_eq!(reopened.general.shortcut, "Mouse4");
        assert_eq!(reopened.general.command_shortcut, "Shift+Mouse5");
        assert_eq!(reopened.general.secondary_command_shortcut.as_deref(), Some("Command+Mouse3"));
        assert_eq!(reopened.general.tools_shortcut, "Mouse5");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved, "a current file is not rewritten");
    }

    #[test]
    fn a_saved_mouse_shortcut_from_a_newer_schema_is_refused_rather_than_reset() {
        let newer = format!("schema_version = {}\n[general]\nshortcut = 'Mouse4'\n", SCHEMA_VERSION + 1);
        let (_dir, path) = config_file(&newer);
        let Err(refused) = ConfigStore::open(&path) else { panic!("a newer schema must not load") };
        assert!(matches!(refused, ConfigError::NewerSchema { supported: SCHEMA_VERSION, .. }));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), newer);
    }

    #[test]
    fn a_newer_schema_is_refused_and_the_file_is_left_alone() {
        let newer = "schema_version = 999\nfuture_setting = true\n";
        let (dir, path) = config_file(newer);

        let Err(refused) = ConfigStore::open(&path) else { panic!("a newer schema must not load") };
        assert!(matches!(refused, ConfigError::NewerSchema { found: 999, supported: SCHEMA_VERSION, .. }));
        let message = refused.to_string();
        assert!(message.contains("config.toml") && message.contains("999"), "{message}");
        assert_eq!(std::fs::read(&path).unwrap(), newer.as_bytes());
        assert_eq!(file_count(&dir), 1, "no backup or temporary file");
    }

    #[test]
    fn a_current_file_is_not_rewritten_on_open() {
        // A comment and hand-written layout: saving through the serializer would change these bytes.
        let current = format!("# my notes\nschema_version = {SCHEMA_VERSION}\nonboarded = true\n");
        let (dir, path) = config_file(&current);

        assert!(ConfigStore::open(&path).unwrap().get().onboarded);
        assert_eq!(std::fs::read(&path).unwrap(), current.as_bytes());
        assert_eq!(file_count(&dir), 1, "no backup");
    }

    #[test]
    fn schema_version_leads_the_serialized_config_and_round_trips() {
        let encoded = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(encoded.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")), "{encoded}");
        assert_eq!(toml::from_str::<Config>(&encoded).unwrap(), Config::default());
    }
}
