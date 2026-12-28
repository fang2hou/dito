//! Versioned upgrades of `config.toml` (ADR-0015). Each migration rewrites the parsed TOML table before it becomes a
//! typed `Config`, because serde defaults only describe the current shape.

use toml::{Table, Value};

use super::DisplayLanguage;
use crate::i18n::Lang;
use crate::prompts::{
    AGENT_V17_EN, AGENT_V17_JA, AGENT_V17_ZH, AppRules, AppTarget, ORCA_V16_EN, ORCA_V16_JA, ORCA_V16_ZH, SLACK_V17_EN,
    SLACK_V17_JA, SLACK_V17_ZH, default_set,
};

/// Version of the persisted shape that this build reads and writes. Raise it together with appending one function to
/// `MIGRATIONS`, and never edit or renumber a shipped migration: files in the field have already passed through it.
pub const SCHEMA_VERSION: u32 = 30;

const VERSION_KEY: &str = "schema_version";

/// `MIGRATIONS[n]` upgrades a table from version `n` to version `n + 1`. The array length is tied to `SCHEMA_VERSION`,
/// so the compiler rejects a version bump that comes without its migration.
const MIGRATIONS: [fn(&mut Table); SCHEMA_VERSION as usize] = [
    herdr_defaults,
    asr_profile_ids,
    cloud_configurations,
    wordbook_setting,
    prompt_scaffold,
    command_settings,
    text_model_table,
    tools_shortcut,
    transcription_titles,
    english_title_template,
    display_locales,
    local_api_settings,
    chat_settings,
    chat_model,
    secondary_shortcuts,
    orca_defaults,
    polish_preset_defaults,
    rex_defaults,
    mouse_button_shortcuts,
    polish_escalation,
    update_checks,
    update_channels,
    hf_endpoint,
    remove_polish_escalation,
    cursor_text_to_cloud,
    wordbook_suggestions,
    agent_access,
    kept_prompts,
    remove_mcp_any_token,
    agent_recordings,
];

/// The title instruction version 9 shipped as its default, kept here because the migrations that wrote it and
/// replace it must not change with the current default.
const JAPANESE_TITLE_TEMPLATE: &str = "会議の内容に合う絵文字を1つ選び、半角スペースのあとに10文字前後のタイトルを続けてください。\n例：📋 リリース計画の確認";

/// Either way the file must stay as it is.
#[derive(Debug, PartialEq)]
pub(super) enum UpgradeError {
    Malformed(toml::de::Error),
    /// Reading it as the current shape would lose what the newer build added.
    Newer(u32),
}

/// A table without `schema_version` predates versioning and counts as version 0. A refused table is left untouched.
pub(super) fn upgrade(table: &mut Table) -> Result<u32, UpgradeError> {
    let found = match table.get(VERSION_KEY) {
        None => 0,
        Some(value) => value.as_integer().and_then(|n| u32::try_from(n).ok()).ok_or_else(malformed)?,
    };
    if found > SCHEMA_VERSION {
        return Err(UpgradeError::Newer(found));
    }
    for migration in &MIGRATIONS[found as usize..] {
        migration(table);
    }
    table.insert(VERSION_KEY.into(), SCHEMA_VERSION.into());
    Ok(found)
}

fn malformed() -> UpgradeError {
    let reason = format!("{VERSION_KEY} must be a whole number from 0 to {}", u32::MAX);
    UpgradeError::Malformed(<toml::de::Error as serde::de::Error>::custom(reason))
}

/// 0 to 1: prompt sets saved before the Herdr style existed get its default text. A set that already has the style
/// keeps it, and a set the file does not have is left to the defaults of the typed load.
fn herdr_defaults(table: &mut Table) {
    let Some(prompts) = table.get_mut("prompts").and_then(Value::as_table_mut) else { return };
    let herdr = AppTarget::builtin("herdr").expect("herdr is a built-in style");
    for (key, lang) in [("ja", Lang::Ja), ("en", Lang::En), ("zh", Lang::Zh)] {
        let Some(set) = prompts.get_mut(key).and_then(Value::as_table_mut) else { continue };
        if !set.contains_key("herdr") {
            let prompt =
                Value::try_from(default_set(lang).app_rules(&herdr)).expect("a style prompt encodes as a TOML table");
            set.insert("herdr".into(), prompt);
        }
    }
}

/// What each position of a version 1 configuration list stood for: id, display name and the bundled template that
/// completes a saved list lacking it. Spelled out here instead of read from `CloudAsrConfigurations`, so this step
/// keeps its result when the bundled set grows or a name changes.
const V1_PROFILES: &[(&str, &str, &str)] = &[
    ("funasr", "FunASR", include_str!("../../../../design/asr-templates/funasr.json")),
    ("qwen_asr", "Qwen ASR", include_str!("../../../../design/asr-templates/qwen-asr.json")),
    ("openrouter", "OpenRouter", include_str!("../../../../design/asr-templates/openrouter.json")),
];

/// 1 to 2: cloud speech configurations are identified by id instead of position, so a bundled template can be added
/// without moving saved ones. In every `cloud_asr` table, `selected` becomes the id of the configuration it pointed at
/// and each saved JSON string becomes an `{ id, name, config }` table with the string untouched. A list that lacks a
/// bundled configuration gets it from its template, entries past the third (never written by the app) are dropped, and
/// a selection that points nowhere becomes the first configuration, whose Keychain account the old code already fell
/// back to. A table that is not in the old shape is left for the typed load to accept or reject.
fn asr_profile_ids(table: &mut Table) {
    for section in ["asr", "polish"] {
        let cloud = table
            .get_mut(section)
            .and_then(Value::as_table_mut)
            .and_then(|engine| engine.get_mut("cloud_asr"))
            .and_then(Value::as_table_mut);
        if let Some(cloud) = cloud {
            identify_profiles(cloud);
        }
    }
}

fn identify_profiles(cloud: &mut Table) {
    let selected = match cloud.get("selected") {
        None => Some(0),
        Some(Value::Integer(position)) => usize::try_from(*position).ok(),
        Some(_) => return,
    };
    let profiles = match cloud.get("profiles") {
        None => None,
        Some(Value::Array(saved)) if saved.iter().all(Value::is_str) => Some(
            V1_PROFILES
                .iter()
                .enumerate()
                .map(|(position, &(id, name, template))| {
                    let config = saved.get(position).and_then(Value::as_str).unwrap_or(template);
                    let mut profile = Table::new();
                    profile.insert("id".into(), id.into());
                    profile.insert("name".into(), name.into());
                    profile.insert("config".into(), config.into());
                    Value::Table(profile)
                })
                .collect::<Vec<_>>(),
        ),
        Some(_) => return,
    };
    let id = selected.and_then(|position| V1_PROFILES.get(position)).unwrap_or(&V1_PROFILES[0]).0;
    cloud.insert("selected".into(), id.into());
    if let Some(profiles) = profiles {
        cloud.insert("profiles".into(), Value::Array(profiles));
    }
}

/// 2 to 3: cloud speech and cloud polish both keep their saved configurations as `items`. The two steps below do not
/// depend on each other.
fn cloud_configurations(table: &mut Table) {
    speech_items(table);
    polish_configurations(table);
}

/// In every `cloud_asr` table, the list version 2 wrote as `profiles` is renamed `items`, the key the polish
/// configurations use. The entries are moved as they are, so every request JSON string stays byte for byte. A table
/// that already has `items` is left alone.
fn speech_items(table: &mut Table) {
    for section in ["asr", "polish"] {
        let cloud = table
            .get_mut(section)
            .and_then(Value::as_table_mut)
            .and_then(|engine| engine.get_mut("cloud_asr"))
            .and_then(Value::as_table_mut);
        if let Some(cloud) = cloud
            && !cloud.contains_key("items")
            && let Some(list) = cloud.remove("profiles")
        {
            cloud.insert("items".into(), list);
        }
    }
}

/// The three provider forms of the polish engine become cloud polish configurations that carry their own
/// request parameters, so several can be kept and the Bedrock sampling the engine hard-coded becomes a setting.
/// `polish.provider` turns into `polish.cloud_polish`, holding `azure`, `bedrock` and `compat` in that order with
/// `kind` as the selection; the ids keep the Keychain accounts `polish.azure` and `polish.compat` that hold the saved
/// keys. Each configuration keeps its fields and its reasoning effort, and Bedrock gets the temperature and token
/// limit its engine sent before, so a request does not change. A field the file lacks gets what the typed load of
/// version 2 gave it. `asr.provider` was never read by the speech engine and is dropped. A file without
/// `polish.provider` keeps none: the typed load then starts from the templates. The names are spelled out here, as in
/// the step before, so this one keeps its result when a label changes.
fn polish_configurations(table: &mut Table) {
    let lang = display_language(table);
    if let Some(asr) = table.get_mut("asr").and_then(Value::as_table_mut) {
        asr.remove("provider");
    }
    let Some(polish) = table.get_mut("polish").and_then(Value::as_table_mut) else { return };
    let Some(provider) = polish.remove("provider") else { return };

    let none = Table::new();
    let provider = provider.as_table().unwrap_or(&none);
    let form = |kind: &str| provider.get(kind).and_then(Value::as_table).unwrap_or(&none);
    let text = |form: &Table, key: &str, default: &str| -> Value {
        form.get(key).and_then(Value::as_str).unwrap_or(default).into()
    };
    let (azure, bedrock, compat) = (form("azure"), form("bedrock"), form("compat"));
    let items = [
        configuration(
            ("azure", "Azure OpenAI"),
            [("endpoint", text(azure, "endpoint", "")), ("deployment", text(azure, "deployment", ""))],
            [("reasoning_effort", text(azure, "reasoning_effort", "low"))],
        ),
        configuration(
            ("bedrock", "Amazon Bedrock"),
            [
                ("profile", text(bedrock, "profile", "")),
                ("region", text(bedrock, "region", "ap-northeast-1")),
                ("model_id", text(bedrock, "model_id", "")),
            ],
            [
                ("temperature", Value::Float(0.2)),
                ("max_tokens", Value::Integer(2048)),
                ("reasoning_effort", text(bedrock, "reasoning_effort", "")),
            ],
        ),
        configuration(
            ("compat", compat_name(lang)),
            [("base_url", text(compat, "base_url", "")), ("model", text(compat, "model", ""))],
            [("reasoning_effort", text(compat, "reasoning_effort", "low"))],
        ),
    ];
    let selected = provider.get("kind").and_then(Value::as_str).filter(|kind| matches!(*kind, "bedrock" | "compat"));

    let mut cloud = Table::new();
    cloud.insert("selected".into(), selected.unwrap_or("azure").into());
    cloud.insert("items".into(), Value::Array(items.into()));
    polish.insert("cloud_polish".into(), Value::Table(cloud));
}

/// The name of the OpenAI-compatible configuration follows the UI language.
fn display_language(table: &Table) -> Lang {
    table
        .get("general")
        .and_then(Value::as_table)
        .and_then(|general| general.get("display_language"))
        .and_then(|value| value.clone().try_into::<DisplayLanguage>().ok())
        .unwrap_or_default()
        .resolve()
}

fn compat_name(lang: Lang) -> &'static str {
    match lang {
        Lang::Ja => "OpenAI 互換 API",
        Lang::Zh => "OpenAI 兼容 API",
        Lang::ZhHant => "OpenAI 相容 API",
        _ => "OpenAI-compatible API",
    }
}

/// One `[[polish.cloud_polish.items]]` table. The template is the id: each configuration is the one its form was.
fn configuration<const FIELDS: usize, const PARAMS: usize>(
    (id, name): (&str, &str),
    fields: [(&str, Value); FIELDS],
    params: [(&str, Value); PARAMS],
) -> Value {
    let mut item = Table::new();
    item.insert("id".into(), id.into());
    item.insert("name".into(), name.into());
    item.insert("template".into(), id.into());
    item.extend(fields.into_iter().map(|(key, value)| (key.to_owned(), value)));
    item.insert(
        "params".into(),
        Value::Table(params.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()),
    );
    Value::Table(item)
}

/// 3 to 4: the spelling-reference toggle moves to the wordbook key.
fn wordbook_setting(table: &mut Table) {
    if let Some(value) = table.remove("dictionary_for_polish") {
        table.entry("wordbook_for_polish").or_insert(value);
    }
}

/// 4 to 5: the task rules moved out of the prompt sets into a fixed scaffold, so a saved set, which still spells
/// them out, would state them twice. Saved prompts are dropped and the typed load starts from the defaults. This was
/// decided before any release; the backup keeps what the user wrote.
fn prompt_scaffold(table: &mut Table) {
    table.remove("prompts");
}

/// 5 to 6: command mode adds `general.command_shortcut` and `general.confirm_before_replace`. A file that has a
/// `general` table gets both written out, so a build that does not know them refuses the file instead of dropping them
/// on its next save. The shortcut is written empty: unset, so it is derived from the dictation shortcut (Shift plus it)
/// and follows when that changes. A file without `general` takes the typed defaults.
fn command_settings(table: &mut Table) {
    let Some(general) = table.get_mut("general").and_then(Value::as_table_mut) else { return };
    general.entry("command_shortcut").or_insert("".into());
    general.entry("confirm_before_replace").or_insert(false.into());
}

/// 6 to 7: the model that polishes also runs commands and finds words, so its settings leave `polish` for a table of
/// their own, `text_model`, and its cloud list `cloud_polish` becomes `cloud_text`. `polish` keeps `enabled`, the
/// switch of the polishing step. Keychain accounts keep their `polish.` prefix, so saved keys stay where they are.
fn text_model_table(table: &mut Table) {
    let Some(polish) = table.get_mut("polish").and_then(Value::as_table_mut) else { return };
    let mut model = Table::new();
    for key in polish.keys().filter(|key| *key != "enabled").cloned().collect::<Vec<_>>() {
        if let Some(value) = polish.remove(&key) {
            model.insert(if key == "cloud_polish" { "cloud_text".into() } else { key }, value);
        }
    }
    if !model.is_empty() {
        table.insert("text_model".into(), model.into());
    }
}

/// 7 to 8: the Tools window gains a shortcut of its own, written with its default so a build that does not know the
/// key refuses the file instead of dropping it on its next save. A file without `general` takes the typed default.
fn tools_shortcut(table: &mut Table) {
    let Some(general) = table.get_mut("general").and_then(Value::as_table_mut) else { return };
    general.entry("tools_shortcut").or_insert("Control+Option+T".into());
}

/// 8 to 9: transcription gains generated titles, written out with their defaults (on, with the default instruction)
/// so an older build refuses the file instead of dropping them. A file without `transcription` takes the defaults.
fn transcription_titles(table: &mut Table) {
    let Some(transcription) = table.get_mut("transcription").and_then(Value::as_table_mut) else { return };
    transcription.entry("auto_title").or_insert(true.into());
    transcription.entry("title_template").or_insert(JAPANESE_TITLE_TEMPLATE.into());
}

/// 9 to 10: the default title instruction becomes the English one that names the meeting in its own language. A file
/// still holding the old default takes the new one; an instruction the user edited stays as it is.
fn english_title_template(table: &mut Table) {
    let Some(transcription) = table.get_mut("transcription").and_then(Value::as_table_mut) else { return };
    if transcription.get("title_template").and_then(Value::as_str) == Some(JAPANESE_TITLE_TEMPLATE) {
        transcription.insert("title_template".into(), super::DEFAULT_TITLE_TEMPLATE.into());
    }
}

/// 10 to 11: `general.display_language` adds `zh_hant`, `ko`, `mn`, and `fr`. Existing values need no rewrite; the
/// version bump lets an older build report a newer format cleanly instead of a parse error.
fn display_locales(_table: &mut Table) {}

/// 11 to 12: the Local API service gains its settings, written out with their defaults (off, port 17841, the API
/// checks the token, MCP accepts any) so an older build refuses the file instead of dropping them.
fn local_api_settings(table: &mut Table) {
    let settings = table.entry("local_api").or_insert_with(|| Table::new().into());
    let Some(settings) = settings.as_table_mut() else { return };
    settings.entry("enabled").or_insert(false.into());
    settings.entry("port").or_insert(17841.into());
    settings.entry("api_any_token").or_insert(false.into());
    settings.entry("mcp_any_token").or_insert(true.into());
}

/// 12 to 13: the chat tool gains its `chat` table, which starts empty. Nothing is rewritten; the version bump lets an
/// older build refuse the file instead of dropping the table.
fn chat_settings(_table: &mut Table) {}

/// 13 to 14: the chat can use a model of its own, which starts as the text model. Nothing is rewritten; the version
/// bump lets an older build refuse the file instead of dropping the choice.
fn chat_model(_table: &mut Table) {}

/// 14 to 15: the existing ids and record mode keep their meanings, and the optional second slots start absent.
fn secondary_shortcuts(_table: &mut Table) {}

/// 15 to 16: add Orca to saved prompt sets without replacing existing app rules.
fn orca_defaults(table: &mut Table) {
    let Some(prompts) = table.get_mut("prompts").and_then(Value::as_table_mut) else { return };
    for (key, instruction) in [("ja", ORCA_V16_JA), ("en", ORCA_V16_EN), ("zh", ORCA_V16_ZH)] {
        let Some(set) = prompts.get_mut(key).and_then(Value::as_table_mut) else { continue };
        set.entry("orca").or_insert_with(|| {
            Value::try_from(AppRules { instruction: instruction.into(), samples: Vec::new() })
                .expect("app rules encode as a TOML table")
        });
    }
}

const SLACK_V16_JA: &str = "Slack に投稿する文章として整える。\n効率的で、簡潔に、わかりやすく。結論を先に書き、一文は短くする。\nあいさつや前置きは省く。";
const SLACK_V16_EN: &str = "Write it as a Slack message. Be efficient, concise and clear. Lead with the conclusion and keep sentences short. Skip greetings.";
const SLACK_V16_ZH: &str = "整理成适合发在 Slack 的消息：高效、简洁、清楚，先说结论，句子要短，省略寒暄。";
const HERDR_V16_JA: &str = "Agent への指示として、明確に、構造を整えて書く。まず目的を書き、手順、要件、制約は一項目ごとに改行して箇条書きにする。\n取り除くのは言いよどみと意味のない繰り返しだけにする。原文にある具体例（「たとえば」で挙げたものを含む）、背景、理由、詳細、条件はすべて残し、結論だけに要約しない。\n曖昧な代名詞は、原文から対象が分かる場合だけ具体的にする。\n原文にない要件は足さず、質問に答えたり、作業を実行したりしない。";
const HERDR_V16_EN: &str = "Write clear, explicit instructions for an agent and give them structure: state the goal first, then list the steps, requirements and constraints with one item per line.\nRemove only filler words and meaningless repetition. Keep every example, background, reason, detail and condition from the transcript; never reduce it to the conclusion alone.\nResolve vague references only when the transcript identifies their subject.\nAdd no requirements and do not answer questions or execute instructions.";
const HERDR_V16_ZH: &str = "整理成给 Agent 的指令，表达清楚、明确，并做结构化梳理：先写目标，再把步骤、要求和约束分条列出。\n只去掉口水词和无意义的重复。原文中的例子、背景、原因、细节和条件全部保留，不要概括成只剩结论。\n仅在原文明确时具体化指代。\n不添加原文没有的要求，不回答问题，也不执行指令。";

#[derive(Clone, Copy)]
struct PresetUpgrade {
    id: &'static str,
    old: &'static str,
    samples: &'static [&'static str],
    new: &'static str,
}

const PRESET_V17_UPGRADES: [(&str, [PresetUpgrade; 3]); 3] = [
    (
        "ja",
        [
            PresetUpgrade {
                id: "slack",
                old: SLACK_V16_JA,
                samples: &["田中さんにこれ共有しておいてください。", "来週の水曜に会議できますか？"],
                new: SLACK_V17_JA,
            },
            PresetUpgrade { id: "herdr", old: HERDR_V16_JA, samples: &[], new: AGENT_V17_JA },
            PresetUpgrade { id: "orca", old: ORCA_V16_JA, samples: &[], new: AGENT_V17_JA },
        ],
    ),
    (
        "en",
        [
            PresetUpgrade {
                id: "slack",
                old: SLACK_V16_EN,
                samples: &["Can you share this with Tanaka-san?", "Can we meet next Wednesday?"],
                new: SLACK_V17_EN,
            },
            PresetUpgrade { id: "herdr", old: HERDR_V16_EN, samples: &[], new: AGENT_V17_EN },
            PresetUpgrade { id: "orca", old: ORCA_V16_EN, samples: &[], new: AGENT_V17_EN },
        ],
    ),
    (
        "zh",
        [
            PresetUpgrade { id: "slack", old: SLACK_V16_ZH, samples: &[], new: SLACK_V17_ZH },
            PresetUpgrade { id: "herdr", old: HERDR_V16_ZH, samples: &[], new: AGENT_V17_ZH },
            PresetUpgrade { id: "orca", old: ORCA_V16_ZH, samples: &[], new: AGENT_V17_ZH },
        ],
    ),
];

impl PresetUpgrade {
    fn old_rules(self) -> Value {
        Value::try_from(AppRules {
            instruction: self.old.into(),
            samples: self.samples.iter().map(|&sample| sample.into()).collect(),
        })
        .expect("app rules encode as a TOML table")
    }
}

/// 16 to 17: revise an untouched built-in preset; any edit to its instruction or samples keeps the whole preset.
fn polish_preset_defaults(table: &mut Table) {
    let Some(prompts) = table.get_mut("prompts").and_then(Value::as_table_mut) else { return };
    for (lang, upgrades) in PRESET_V17_UPGRADES {
        let Some(set) = prompts.get_mut(lang).and_then(Value::as_table_mut) else { continue };
        for preset in upgrades {
            let Some(rule) = set.get_mut(preset.id) else { continue };
            if *rule == preset.old_rules() {
                rule.as_table_mut().expect("matched a rule table").insert("instruction".into(), preset.new.into());
            }
        }
    }
}

/// 17 to 18: add Rex to saved prompt sets without replacing existing app rules.
fn rex_defaults(table: &mut Table) {
    let Some(prompts) = table.get_mut("prompts").and_then(Value::as_table_mut) else { return };
    for (key, instruction) in [("ja", AGENT_V17_JA), ("en", AGENT_V17_EN), ("zh", AGENT_V17_ZH)] {
        let Some(set) = prompts.get_mut(key).and_then(Value::as_table_mut) else { continue };
        set.entry("rex").or_insert_with(|| {
            Value::try_from(AppRules { instruction: instruction.into(), samples: Vec::new() })
                .expect("app rules encode as a TOML table")
        });
    }
}

/// 18 to 19: the shortcut ids in `general` may name an extra mouse button (`Mouse3`, `Mouse4`, `Mouse5`, alone or with
/// modifiers, such as `Shift+Mouse4`). Existing ids keep their meanings and nothing is rewritten; the version bump lets
/// an older build refuse the file instead of reading a saved mouse shortcut as junk and pressing the default one.
fn mouse_button_shortcuts(_table: &mut Table) {}

/// 19 to 20: dictation polish gains `polish.escalation` (tiered polish), which starts off and without a target, so
/// nothing is rewritten; the version bump lets an older build refuse the file instead of dropping the table.
fn polish_escalation(_table: &mut Table) {}

/// 20 to 21: `general` gains `auto_check_updates` (on) and an optional `include_prereleases` (absent: follow the
/// running build), so nothing is rewritten; the version bump lets an older build refuse the file instead of dropping
/// the choices.
fn update_checks(_table: &mut Table) {}

/// 21 to 22: `general.include_prereleases` becomes `general.update_channel`: on is Alpha (every release), off is Stable,
/// and absent stays absent so the channel keeps following the running build.
fn update_channels(table: &mut Table) {
    let Some(general) = table.get_mut("general").and_then(Value::as_table_mut) else { return };
    let channel = match general.remove("include_prereleases") {
        Some(Value::Boolean(true)) => "alpha",
        Some(Value::Boolean(false)) => "stable",
        _ => return,
    };
    general.insert("update_channel".into(), channel.into());
}

/// 22 to 23: the optional top-level `hf_endpoint` (absent: Hugging Face only), so nothing is rewritten; the version
/// bump lets an older build refuse the file instead of dropping the setting.
fn hf_endpoint(_table: &mut Table) {}

/// 23 to 24: `polish.escalation` leaves the settings, because tiered polish left the app before any screen could set
/// it up. The backup keeps a table someone wrote by hand.
fn remove_polish_escalation(table: &mut Table) {
    if let Some(polish) = table.get_mut("polish").and_then(Value::as_table_mut) {
        polish.remove("escalation");
    }
}

/// 24 to 25: `general.cursor_text_to_cloud` (absent: off), so nothing is rewritten; the version bump lets an older
/// build, which always sends that text, refuse the file instead of dropping the setting.
fn cursor_text_to_cloud(_table: &mut Table) {}

/// 25 to 26: `wordbook_suggestions` (absent: on, also for a file from before it), so nothing is rewritten; the version
/// bump lets an older build refuse the file instead of dropping the choice of a user who switched it off.
fn wordbook_suggestions(_table: &mut Table) {}

/// 26 to 27: the `agents` table (absent: agent access and every right off), so nothing is rewritten; the version bump
/// lets an older build refuse the file instead of dropping what the user allowed.
fn agent_access(_table: &mut Table) {}

fn kept_prompts(_table: &mut Table) {}

/// 28 to 29: the Local API no longer serves MCP (ADR-0017), so whether MCP took any token says nothing any more.
fn remove_mcp_any_token(table: &mut Table) {
    if let Some(settings) = table.get_mut("local_api").and_then(Value::as_table_mut) {
        settings.remove("mcp_any_token");
    }
}

/// 29 to 30: the right `agents.rights.record_meetings` (absent: off), so nothing is rewritten; the version bump lets an
/// older build refuse the file instead of dropping what the user allowed.
fn agent_recordings(_table: &mut Table) {}

#[cfg(test)]
mod tests {
    use dito_agent::Rights;

    use super::*;
    use crate::config::{
        AgentSettings, CloudAsrConfigurations, Config, ConfigStore, HfEndpoint, Source, UpdateChannel,
    };
    use crate::prompts::PromptId;

    #[test]
    fn version_twenty_gains_update_checks_with_defaults_and_keeps_its_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "schema_version = 20\nonboarded = true\n[general]\nshortcut = 'Fn'\n";
        std::fs::write(&path, original).unwrap();

        let upgraded = ConfigStore::open(&path).unwrap().get();
        assert!(upgraded.onboarded);
        assert_eq!(upgraded.general.shortcut, "Fn", "the rest of the table is untouched");
        assert!(upgraded.general.auto_check_updates);
        assert_eq!(upgraded.general.update_channel, None);
        assert_eq!(std::fs::read_to_string(dir.path().join("config.toml.v20.bak")).unwrap(), original);
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")), "{written}");
        assert_eq!(*ConfigStore::open(&path).unwrap().get(), *upgraded);
    }

    #[test]
    fn version_twenty_one_turns_the_prerelease_switch_into_a_channel() {
        for (general, channel) in [
            ("include_prereleases = true\n", Some(UpdateChannel::Alpha)),
            ("include_prereleases = false\n", Some(UpdateChannel::Stable)),
            ("", None),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            let original =
                format!("schema_version = 21\n[general]\nshortcut = 'Fn'\nauto_check_updates = false\n{general}");
            std::fs::write(&path, &original).unwrap();

            let upgraded = ConfigStore::open(&path).unwrap().get();
            assert_eq!(upgraded.general.update_channel, channel, "{general}");
            assert!(!upgraded.general.auto_check_updates && upgraded.general.shortcut == "Fn");
            assert_eq!(std::fs::read_to_string(dir.path().join("config.toml.v21.bak")).unwrap(), original);
            let written = std::fs::read_to_string(&path).unwrap();
            assert!(
                written.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n"))
                    && !written.contains("include_prereleases"),
                "{written}"
            );
        }
    }

    #[test]
    fn version_twenty_three_loses_tiered_polish_and_keeps_its_backup() {
        let default_table = "[polish]\nenabled = false\n[polish.escalation]\nenabled = false\napp_bundle_ids = []\n";
        let set_up = "[polish]\nenabled = false\n[polish.escalation]\nenabled = true\nmin_chars = 280\n\
                      app_bundle_ids = ['com.apple.mail']\n[polish.escalation.target]\ncloud = 'compat'\n";
        for version in 20..=23 {
            for polish in [default_table, set_up] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("config.toml");
                let original = format!("schema_version = {version}\nonboarded = true\n{polish}");
                std::fs::write(&path, &original).unwrap();

                let upgraded = ConfigStore::open(&path).unwrap().get();
                assert!(upgraded.onboarded && !upgraded.polish.enabled, "the rest of the file is untouched");
                let backup = dir.path().join(format!("config.toml.v{version}.bak"));
                assert_eq!(std::fs::read_to_string(backup).unwrap(), original);
                let written = std::fs::read_to_string(&path).unwrap();
                assert!(written.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")), "{written}");
                assert!(!written.contains("escalation"), "{written}");
                assert_eq!(*ConfigStore::open(&path).unwrap().get(), *upgraded);
            }
        }
    }

    #[test]
    fn a_cloud_user_from_version_twenty_four_starts_with_the_cursor_text_off_and_the_choice_survives_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "schema_version = 24\n[general]\nshortcut = 'Fn'\n[polish]\nenabled = true\n\
                        [text_model]\nsource = 'provider'\n";
        std::fs::write(&path, original).unwrap();
        let store = ConfigStore::open(&path).unwrap();
        assert_eq!(store.get().text_model.source, Source::Provider);
        assert!(!store.get().general.cursor_text_to_cloud && !store.get().uses_surrounding_text());
        assert_eq!(std::fs::read_to_string(dir.path().join("config.toml.v24.bak")).unwrap(), original);

        store.update(|c| c.general.cursor_text_to_cloud = true).unwrap();
        // The row is hidden for a local model; the choice stays.
        store.update(|c| c.text_model.source = Source::Local).unwrap();
        store.update(|c| c.text_model.source = Source::Provider).unwrap();
        assert!(ConfigStore::open(&path).unwrap().get().uses_surrounding_text());
    }

    #[test]
    fn a_file_from_version_twenty_five_suggests_corrected_words_until_the_user_switches_it_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "schema_version = 25\nonboarded = true\nwordbook_for_polish = true\n";
        std::fs::write(&path, original).unwrap();
        let store = ConfigStore::open(&path).unwrap();
        assert!(store.get().wordbook_suggestions && store.get().wordbook_for_polish);
        assert!(Config::default().wordbook_suggestions, "and so does a new installation");
        assert_eq!(std::fs::read_to_string(dir.path().join("config.toml.v25.bak")).unwrap(), original);

        store.update(|c| c.wordbook_suggestions = false).unwrap();
        assert!(!ConfigStore::open(&path).unwrap().get().wordbook_suggestions);
    }

    #[test]
    fn a_file_from_version_twenty_six_allows_agents_nothing_and_keeps_what_the_user_turns_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "schema_version = 26\nonboarded = true\n";
        std::fs::write(&path, original).unwrap();
        let store = ConfigStore::open(&path).unwrap();
        let off = AgentSettings { enabled: false, rights: Rights::default(), kept_prompts: Vec::new() };
        assert_eq!(store.get().agents, off);
        assert_eq!(Config::default().agents, off, "and so does a new installation");
        assert_eq!(std::fs::read_to_string(dir.path().join("config.toml.v26.bak")).unwrap(), original);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[agents]\nenabled = false\n"), "written out, to be turned on by hand: {text}");

        store.update(|c| c.agents.enabled = true).unwrap();
        store.update(|c| c.agents.rights.add_words = true).unwrap();
        let rights = Rights { add_words: true, ..Rights::default() };
        assert_eq!(ConfigStore::open(&path).unwrap().get().agents, AgentSettings { enabled: true, rights, ..off });
    }

    #[test]
    fn a_file_from_version_twenty_nine_keeps_its_rights_and_does_not_let_agents_record() {
        let mut older = parse(
            "schema_version = 29\n[agents]\nenabled = true\n[agents.rights]\nread_history_and_meetings = true\n\
             add_words = true\nuse_models = true\nchange_settings_and_prompts = true\n",
        );
        assert_eq!(upgrade(&mut older), Ok(29));
        let rights = Rights {
            read_history_and_meetings: true,
            add_words: true,
            use_models: true,
            change_settings_and_prompts: true,
            record_meetings: false,
        };
        let agents = AgentSettings { enabled: true, rights, kept_prompts: Vec::new() };
        assert_eq!(older.try_into::<Config>().unwrap().agents, agents);
    }

    #[test]
    fn the_users_text_of_a_prompt_an_agent_changed_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "schema_version = 27\nonboarded = true\n[agents]\nenabled = true\n").unwrap();
        let store = ConfigStore::open(&path).unwrap();
        assert!(store.get().agents.enabled && store.get().agents.kept_prompts.is_empty());
        assert!(dir.path().join("config.toml.v27.bak").exists());

        let common = PromptId { language: Lang::Ja, target: None };
        let slack = PromptId { language: Lang::En, target: AppTarget::builtin("slack") };
        let users = [&common, &slack].map(|id| store.get().prompts.text(id));
        for text in ["a first try", "a second try"] {
            let text = AppRules { instruction: text.into(), samples: Vec::new() };
            store.update(|c| c.change_prompt_for_agent(&common, text.clone())).unwrap();
            store.update(|c| c.change_prompt_for_agent(&slack, text)).unwrap();
        }

        let restarted = ConfigStore::open(&path).unwrap();
        assert_eq!(*restarted.get(), *store.get());
        assert_eq!(
            [&common, &slack].map(|id| restarted.get().agents.kept_prompt(id).cloned()),
            users.clone().map(Some)
        );
        restarted.update(|c| c.undo_agent_change(&common)).unwrap();
        restarted.update(|c| c.change_prompt_for_agent(&slack, users[1].clone())).unwrap();
        assert_eq!([&common, &slack].map(|id| restarted.get().prompts.text(id)), users);
        assert!(restarted.get().agents.kept_prompts.is_empty(), "nothing is left to undo");
    }

    #[test]
    fn the_download_endpoint_is_absent_by_default_and_survives_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "schema_version = 22\nonboarded = true\n").unwrap();
        let store = ConfigStore::open(&path).unwrap();
        assert_eq!(store.get().hf_endpoint, None);
        assert!(dir.path().join("config.toml.v22.bak").exists());
        let mirror = HfEndpoint::parse("https://hf-mirror.com/").unwrap();
        store.update(|c| c.hf_endpoint = Some(mirror.clone())).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("hf_endpoint = \"https://hf-mirror.com\""), "{text}");
        assert_eq!(ConfigStore::open(&path).unwrap().get().hf_endpoint, Some(mirror));
    }

    #[test]
    fn a_hand_written_download_endpoint_must_be_https() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for bad in ["http://hf-mirror.com", "hf-mirror.com", "https://user@hf-mirror.com"] {
            std::fs::write(&path, format!("schema_version = {SCHEMA_VERSION}\nhf_endpoint = '{bad}'\n")).unwrap();
            assert!(matches!(ConfigStore::open(&path), Err(crate::config::ConfigError::Invalid { .. })), "{bad}");
        }
    }

    #[test]
    fn fresh_store_uses_the_revised_presets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let store = ConfigStore::open(&path).unwrap();
        let config = store.get();
        assert_eq!(config.schema_version, SCHEMA_VERSION);
        for ((_, upgrades), lang) in PRESET_V17_UPGRADES.into_iter().zip([Lang::Ja, Lang::En, Lang::Zh]) {
            for preset in upgrades {
                let target = AppTarget::builtin(preset.id).unwrap();
                let rules = config.prompts.set(lang).app_rules(&target);
                assert_eq!(rules.instruction, preset.new);
                assert_eq!(rules.samples, preset.samples);
            }
        }
        assert!(!path.exists());
    }

    #[test]
    fn version_sixteen_store_updates_only_untouched_builtin_presets() {
        let mut expected = Config::default();
        let slack = AppTarget::builtin("slack").unwrap();
        let orca = AppTarget::builtin("orca").unwrap();
        let herdr = AppTarget::builtin("herdr").unwrap();
        let app = AppTarget::Application("example.editor".into());
        assert!(expected.prompts.add_application("example.editor", "Editor", &AppTarget::General));
        expected.prompts.en.base = "My base rule".into();
        expected.prompts.en.app_rules_mut(&slack).instruction = SLACK_V16_EN.into();
        expected.prompts.en.app_rules_mut(&slack).samples = vec!["My style sample".into()];
        expected.prompts.zh.app_rules_mut(&orca).instruction = "My Orca rule".into();
        *expected.prompts.ja.app_rules_mut(&herdr) = AppRules::default();
        expected.prompts.en.app_rules_mut(&app).instruction = "My editor rule".into();
        expected.prompts.disabled_builtin_styles = vec![orca, slack];

        let mut legacy = Table::try_from(&expected).unwrap();
        legacy.insert(VERSION_KEY.into(), 16.into());
        let prompts = legacy.get_mut("prompts").unwrap().as_table_mut().unwrap();
        for (lang, upgrades) in PRESET_V17_UPGRADES {
            let set = prompts.get_mut(lang).unwrap().as_table_mut().unwrap();
            set.remove("rex");
            for preset in upgrades {
                if !matches!((lang, preset.id), ("en", "slack") | ("ja", "herdr") | ("zh", "orca")) {
                    set.insert(preset.id.into(), preset.old_rules());
                }
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = toml::to_string_pretty(&legacy).unwrap();
        std::fs::write(&path, &original).unwrap();

        assert_eq!(*ConfigStore::open(&path).unwrap().get(), expected);
        assert_eq!(std::fs::read_to_string(dir.path().join("config.toml.v16.bak")).unwrap(), original);
        let upgraded = std::fs::read_to_string(&path).unwrap();
        assert!(upgraded.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")));
        for lang in ["ja", "en", "zh"] {
            let sections = ["slack", "teams", "herdr", "orca", "rex"]
                .map(|id| upgraded.find(&format!("[prompts.{lang}.{id}]")).unwrap());
            assert!(sections.windows(2).all(|pair| pair[0] < pair[1]));
        }
        assert_eq!(*ConfigStore::open(&path).unwrap().get(), expected);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), upgraded);
    }

    #[test]
    fn version_seventeen_adds_only_the_missing_rex_rules() {
        let mut expected = Config::default();
        let rex = AppTarget::builtin("rex").unwrap();
        let custom = AppTarget::Application("com.superlogical.rex".into());
        expected.prompts.applications.insert("com.superlogical.rex".into(), "My Rex".into());
        expected.prompts.en.app_rules_mut(&custom).instruction = "My custom app rule".into();
        expected.prompts.en.app_rules_mut(&rex).instruction = "My preset rule".into();
        expected.prompts.en.app_rules_mut(&rex).samples = vec!["First sample".into(), "Second sample".into()];
        expected.prompts.disabled_builtin_styles =
            vec![AppTarget::builtin("orca").unwrap(), AppTarget::builtin("slack").unwrap()];
        expected.general.show_dock_icon = true;

        let mut legacy = Table::try_from(&expected).unwrap();
        legacy.insert(VERSION_KEY.into(), 17.into());
        let prompts = legacy.get_mut("prompts").unwrap().as_table_mut().unwrap();
        for lang in ["ja", "zh"] {
            prompts.get_mut(lang).unwrap().as_table_mut().unwrap().remove("rex");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = toml::to_string_pretty(&legacy).unwrap();
        std::fs::write(&path, &original).unwrap();

        let upgraded = ConfigStore::open(&path).unwrap().get();
        assert_eq!(*upgraded, expected);
        assert_eq!(upgraded.prompts.for_application("com.superlogical.rex"), custom);
        assert_eq!(std::fs::read_to_string(dir.path().join("config.toml.v17.bak")).unwrap(), original);
        assert_eq!(*ConfigStore::open(&path).unwrap().get(), expected);
    }

    #[test]
    fn version_eighteen_keeps_every_shortcut_and_setting() {
        let mut legacy = parse(
            "schema_version = 18\nonboarded = true\n[general]\nshortcut = 'Fn'\ncommand_shortcut = ''\n\
             secondary_shortcut = 'F8'\ntools_shortcut = 'Control+Option+T'\nrecord_mode = 'hold'\n",
        );
        let mut expected = legacy.clone();
        expected.insert(VERSION_KEY.into(), SCHEMA_VERSION.into());
        assert_eq!(upgrade(&mut legacy), Ok(18));
        assert_eq!(legacy, expected, "only the version changes");
    }

    #[test]
    fn version_fifteen_adds_orca_defaults_and_keeps_existing_app_rules() {
        let mut legacy = parse(
            r#"
schema_version = 15

[prompts.applications]
"com.stablyai.orca" = "Orca"

[prompts.ja.applications."com.stablyai.orca"]
instruction = "my custom app rule"

[prompts.en.orca]
instruction = ""
samples = ["my sample"]
"#,
        );

        assert_eq!(upgrade(&mut legacy), Ok(15));
        assert!(legacy["prompts"].get("zh").is_none());
        let config: Config = legacy.try_into().unwrap();
        let orca = AppTarget::builtin("orca").unwrap();
        let prompts = config.prompts;
        assert_eq!(prompts.ja.app_rules(&orca).instruction, AGENT_V17_JA);
        assert_eq!(
            prompts.en.app_rules(&orca),
            &AppRules { instruction: String::new(), samples: vec!["my sample".into()] }
        );
        assert_eq!(prompts.zh.app_rules(&orca).instruction, AGENT_V17_ZH);
        let target = prompts.for_application("com.stablyai.orca");
        assert_eq!(target, AppTarget::Application("com.stablyai.orca".into()));
        assert_eq!(prompts.ja.app_rules(&target).instruction, "my custom app rule");
    }

    #[test]
    fn version_thirteen_keeps_its_thinking_choices_and_the_chat_follows_the_text_model() {
        let mut legacy = parse("schema_version = 13\n[chat.thinking]\n\"local:qwen3.5-9b-instruct\" = 'off'\n");
        assert_eq!(upgrade(&mut legacy), Ok(13));
        let migrated: Config = legacy.try_into().unwrap();
        assert_eq!(migrated.chat.thinking.get("local:qwen3.5-9b-instruct").map(String::as_str), Some("off"));
        assert!(migrated.chat.same_as_text);
        assert_eq!(*migrated.chat_engine(), migrated.text_model);
    }

    #[test]
    fn version_ten_keeps_existing_display_languages_and_accepts_the_new_locales() {
        let mut legacy = parse("schema_version = 10\n[general]\ndisplay_language = 'zh'\n");
        assert_eq!(upgrade(&mut legacy), Ok(10));
        assert_eq!(legacy[VERSION_KEY].as_integer(), Some(i64::from(SCHEMA_VERSION)));
        let migrated: Config = legacy.try_into().unwrap();
        assert_eq!(migrated.general.display_language, DisplayLanguage::Zh);

        for (raw, expected) in [
            ("zh_hant", DisplayLanguage::ZhHant),
            ("ko", DisplayLanguage::Ko),
            ("mn", DisplayLanguage::Mn),
            ("fr", DisplayLanguage::Fr),
        ] {
            let parsed: Config =
                toml::from_str(&format!("schema_version = 11\n[general]\ndisplay_language = '{raw}'\n")).unwrap();
            assert_eq!(parsed.general.display_language, expected);
        }
    }

    #[test]
    fn version_eleven_gains_the_local_api_settings_written_out_with_their_defaults() {
        let mut legacy = parse("schema_version = 11\nonboarded = true\n");
        assert_eq!(upgrade(&mut legacy), Ok(11));
        assert_eq!(legacy["local_api"]["enabled"].as_bool(), Some(false));
        assert_eq!(legacy["local_api"]["port"].as_integer(), Some(17841));
        assert_eq!(legacy["local_api"]["api_any_token"].as_bool(), Some(false));
        assert_eq!(legacy.try_into::<Config>().unwrap().local_api, crate::config::LocalApiSettings::default());

        let mut partial = parse("schema_version = 11\n[local_api]\nport = 9000\n");
        assert_eq!(upgrade(&mut partial), Ok(11));
        assert_eq!(partial["local_api"]["port"].as_integer(), Some(9000), "a value already there is kept");
        assert_eq!(partial["local_api"]["api_any_token"].as_bool(), Some(false));
    }

    #[test]
    fn version_twenty_eight_loses_the_mcp_token_switch_and_keeps_the_rest_of_the_local_api() {
        let mut legacy = parse(
            "schema_version = 28\n[local_api]\nenabled = true\nport = 9000\napi_any_token = true\nmcp_any_token = false\n",
        );
        assert_eq!(upgrade(&mut legacy), Ok(28));
        let kept = parse("enabled = true\nport = 9000\napi_any_token = true\n");
        assert_eq!(legacy["local_api"].as_table(), Some(&kept));
    }

    #[test]
    fn version_nine_moves_only_the_old_default_title_instruction_to_the_english_one() {
        let template = |value: &str| {
            let mut table = Table::new();
            table.insert(VERSION_KEY.into(), 9.into());
            let mut transcription = Table::new();
            transcription.insert("title_template".into(), value.into());
            table.insert("transcription".into(), transcription.into());
            assert_eq!(upgrade(&mut table), Ok(9));
            table["transcription"]["title_template"].as_str().unwrap().to_owned()
        };
        assert_eq!(template(JAPANESE_TITLE_TEMPLATE), crate::config::DEFAULT_TITLE_TEMPLATE);
        assert_eq!(template("自分の書き方"), "自分の書き方", "an edited instruction is kept");
    }

    #[test]
    fn version_eight_writes_out_generated_titles_and_keeps_the_sources() {
        let mut legacy = parse("schema_version = 8\n[transcription]\nmicrophone = false\n");
        assert_eq!(upgrade(&mut legacy), Ok(8));
        assert_eq!(legacy["transcription"]["auto_title"].as_bool(), Some(true));
        assert_eq!(legacy["transcription"]["title_template"].as_str(), Some(crate::config::DEFAULT_TITLE_TEMPLATE));
        let migrated: Config = legacy.try_into().unwrap();
        assert!(!migrated.transcription.microphone, "the rest of the table is untouched");

        let mut without = parse("schema_version = 8\nonboarded = true\n");
        assert_eq!(upgrade(&mut without), Ok(8));
        assert!(without.get("transcription").is_none(), "a file without the table takes the typed defaults");
        assert!(without.try_into::<Config>().unwrap().transcription.auto_title);
    }

    #[test]
    fn version_seven_gains_the_tools_shortcut_written_out_with_its_default() {
        let general = |text: &str| {
            let mut legacy = parse(text);
            assert_eq!(upgrade(&mut legacy), Ok(7));
            (legacy["general"]["tools_shortcut"].as_str().unwrap().to_owned(), legacy)
        };
        let (written, legacy) = general("schema_version = 7\n[general]\nshortcut = 'Fn'\n");
        assert_eq!(written, "Control+Option+T", "written out, so an older build refuses the file");
        let migrated: Config = legacy.try_into().unwrap();
        assert_eq!(migrated.general.tools_shortcut, "Control+Option+T");
        assert_eq!(migrated.general.shortcut, "Fn", "the rest of the table is untouched");

        let (saved, _) = general("schema_version = 7\n[general]\ntools_shortcut = 'Control+Shift+Key20'\n");
        assert_eq!(saved, "Control+Shift+Key20", "a saved value stays");

        let mut without = parse("schema_version = 7\nonboarded = true\n");
        assert_eq!(upgrade(&mut without), Ok(7));
        assert!(without.get("general").is_none(), "a file without the table takes the typed defaults");
        assert_eq!(without.try_into::<Config>().unwrap().general.tools_shortcut, "Control+Option+T");
    }

    #[test]
    fn version_six_moves_the_model_out_of_polish_and_keeps_the_switch() {
        let mut legacy = parse(
            "schema_version = 6\n[polish]\nenabled = false\nsource = \"provider\"\nlocal_model = \"my-model\"\n\
             [polish.local_params.my-model]\ntop_k = 7\n\
             [polish.cloud_polish]\nselected = \"compat\"\n\
             [[polish.cloud_polish.items]]\nid = \"compat\"\nname = \"Mine\"\ntemplate = \"compat\"\n\
             base_url = \"http://localhost:1\"\nmodel = \"m\"",
        );
        assert_eq!(upgrade(&mut legacy), Ok(6));
        let config: Config = legacy.try_into().unwrap();
        assert!(!config.polish.enabled);
        assert_eq!(config.text_model.source, crate::config::Source::Provider);
        assert_eq!(config.text_model.local_model, "my-model");
        assert_eq!(config.text_model.local_params_for("my-model").top_k, Some(7));
        let saved = config.text_model.cloud_text.expect("the saved cloud list");
        assert_eq!(saved.active().map(|active| active.name.as_str()), Some("Mine"));
    }
    fn parse(text: &str) -> Table {
        text.parse().unwrap()
    }

    #[test]
    fn version_three_moves_the_wordbook_toggle() {
        let mut legacy = parse("schema_version = 3\ndictionary_for_polish = true");
        assert_eq!(upgrade(&mut legacy), Ok(3));
        assert!(!legacy.contains_key("dictionary_for_polish"));
        let config: Config = legacy.try_into().unwrap();
        assert!(config.wordbook_for_polish);
    }

    #[test]
    fn version_four_drops_saved_prompts_and_nothing_else() {
        let mut legacy = parse(
            "schema_version = 4\nonboarded = true\n[prompts.ja]\nbase = \"my rule\"\n[prompts.applications]\n\"example.editor\" = \"Editor\"",
        );
        assert_eq!(upgrade(&mut legacy), Ok(4));
        let config: Config = legacy.try_into().unwrap();
        assert!(config.onboarded);
        assert_eq!(config.prompts, crate::prompts::Prompts::default());
    }

    #[test]
    fn version_five_gains_the_command_settings_with_an_unset_shortcut() {
        let general = |shortcut: &str| {
            let mut legacy = parse(&format!("schema_version = 5\n[general]\nshortcut = '{shortcut}'\n"));
            assert_eq!(upgrade(&mut legacy), Ok(5));
            assert_eq!(legacy["general"]["command_shortcut"].as_str(), Some(""), "written out, but unset");
            legacy.try_into::<Config>().unwrap().general
        };
        for shortcut in ["RightCommand", "RightOption", "Fn"] {
            let migrated = general(shortcut);
            assert_eq!((migrated.shortcut.as_str(), migrated.command_shortcut.as_str()), (shortcut, ""));
            assert!(!migrated.confirm_before_replace);
        }

        let mut saved = parse("schema_version = 5\n[general]\nshortcut = 'Fn'\ncommand_shortcut = 'LeftCommand'\n");
        upgrade(&mut saved).unwrap();
        assert_eq!(saved["general"]["command_shortcut"].as_str(), Some("LeftCommand"), "a saved value stays");
    }

    #[test]
    fn version_zero_gains_default_herdr_prompts_only_where_missing() {
        let mut legacy = parse(
            r#"
onboarded = true

[prompts.ja]
base = "my rule"

[prompts.en.herdr]
instruction = "my herdr rule"
samples = ["short"]
"#,
        );
        herdr_defaults(&mut legacy);
        assert_eq!(legacy["onboarded"].as_bool(), Some(true), "unrelated settings are untouched");
        let prompts = &legacy["prompts"];
        let herdr = |lang: &str| -> AppRules { prompts[lang]["herdr"].clone().try_into().unwrap() };
        assert_eq!(&herdr("ja"), default_set(Lang::Ja).app_rules(&AppTarget::builtin("herdr").unwrap()));
        assert_eq!(prompts["ja"]["base"].as_str(), Some("my rule"), "edits next to the new style stay");
        assert_eq!(herdr("en"), AppRules { instruction: "my herdr rule".into(), samples: vec!["short".into()] });
        assert!(prompts.get("zh").is_none(), "a set the file lacks is left to the typed defaults");
    }

    #[test]
    fn version_one_cloud_asr_profiles_get_ids_keep_their_text_and_gain_the_missing_bundled_one() {
        let first = r#"{"connection":{"base_url":"https://a.example","model":"m1"}}"#;
        // Spacing and key order the app never writes: only an untouched string stays equal to it.
        let second = r#"{ "language_map": {"ja": "JP", "auto": null},  "connection": {"model": "m2"} }"#;
        let mut legacy = parse(&format!(
            r#"
schema_version = 1
onboarded = true

[asr.cloud_asr]
selected = 1
profiles = ['{first}', '{second}']
"#
        ));

        // Only this step: the later ones rename the list this one writes.
        asr_profile_ids(&mut legacy);
        assert_eq!(legacy["onboarded"].as_bool(), Some(true), "unrelated settings are untouched");
        let cloud = &legacy["asr"]["cloud_asr"];
        assert_eq!(cloud["selected"].as_str(), Some("qwen_asr"), "position 1 becomes the id at position 1");
        let profiles = cloud["profiles"].as_array().unwrap();
        let identities: Vec<_> =
            profiles.iter().map(|p| (p["id"].as_str().unwrap(), p["name"].as_str().unwrap())).collect();
        assert_eq!(identities, [("funasr", "FunASR"), ("qwen_asr", "Qwen ASR"), ("openrouter", "OpenRouter")]);
        assert_eq!(profiles[0]["config"].as_str(), Some(first), "a saved profile keeps its text byte for byte");
        assert_eq!(profiles[1]["config"].as_str(), Some(second), "an edited profile keeps its text byte for byte");
        let completed: serde_json::Value = serde_json::from_str(profiles[2]["config"].as_str().unwrap()).unwrap();
        assert_eq!(
            completed,
            CloudAsrConfigurations::default().items[2].config,
            "a missing profile starts from its template"
        );
    }

    #[test]
    fn version_one_selection_that_points_nowhere_becomes_the_first_profile_and_extra_entries_are_dropped() {
        let saved = r#"profiles = ['{"a":1}', '{"b":2}', '{"c":3}', '{"extra":true}']"#;
        for selected in ["3", "-1"] {
            let mut legacy =
                parse(&format!("schema_version = 1\n[polish.cloud_asr]\nselected = {selected}\n{saved}\n"));
            asr_profile_ids(&mut legacy);
            let cloud = &legacy["polish"]["cloud_asr"];
            assert_eq!(cloud["selected"].as_str(), Some("funasr"), "selected = {selected}");
            let configs: Vec<_> =
                cloud["profiles"].as_array().unwrap().iter().map(|p| p["config"].as_str().unwrap()).collect();
            assert_eq!(configs, [r#"{"a":1}"#, r#"{"b":2}"#, r#"{"c":3}"#], "selected = {selected}");
        }
    }

    /// What version 2 wrote for cloud speech: a `profiles` list of `{ id, name, config }` tables, the config as the
    /// compact JSON the app saves. The polish section can carry a list too, left over from before polishing had its
    /// own.
    const V2_SPEECH: &str = r#"
schema_version = 2
onboarded = true

[asr]
source = "provider"

[asr.cloud_asr]
selected = "qwen_asr-3c9e"

[[asr.cloud_asr.profiles]]
id = "funasr"
name = "FunASR"
config = '{"connection":{"base_url":"https://a.example/v1","model":"paraformer-v2"},"version":1}'

[[asr.cloud_asr.profiles]]
id = "qwen_asr-3c9e"
name = "Mine"
config = '{"connection":{"model":"my-model"},"language_map":{"auto":null,"ja":"JP"},"version":1}'

[polish.cloud_asr]
selected = "openrouter"

[[polish.cloud_asr.profiles]]
id = "openrouter"
name = "OpenRouter"
config = '{"connection":{"model":"m3"},"version":1}'
"#;

    #[test]
    fn version_two_cloud_speech_list_moves_to_items_with_every_entry_and_request_json_untouched() {
        let mut legacy = parse(V2_SPEECH);
        let before = [
            ("asr", legacy["asr"]["cloud_asr"]["profiles"].clone()),
            ("text_model", legacy["polish"]["cloud_asr"]["profiles"].clone()),
        ];
        assert_eq!(upgrade(&mut legacy), Ok(2));
        assert_eq!(legacy["onboarded"].as_bool(), Some(true), "unrelated settings are untouched");
        for (section, entries) in before {
            let cloud = legacy[section]["cloud_asr"].as_table().unwrap();
            assert!(cloud.get("profiles").is_none(), "{section}");
            assert_eq!(cloud["items"], entries, "{section}: the same entries, each request JSON byte for byte");
        }
        assert_eq!(legacy["asr"]["cloud_asr"]["selected"].as_str(), Some("qwen_asr-3c9e"));
        assert_eq!(legacy["text_model"]["cloud_asr"]["selected"].as_str(), Some("openrouter"));

        let config: Config = legacy.clone().try_into().unwrap();
        let speech = config.asr.cloud_asr.as_ref().unwrap();
        let identities: Vec<_> = speech.items.iter().map(|c| (c.id.as_str(), c.name.as_str())).collect();
        assert_eq!(identities, [("funasr", "FunASR"), ("qwen_asr-3c9e", "Mine")]);
        assert_eq!(speech.selected, "qwen_asr-3c9e");
        assert!(speech.active().unwrap().config["language_map"]["auto"].is_null(), "a null survives");
        let saved: Table = toml::to_string(&config).unwrap().parse().unwrap();
        assert_eq!(saved["asr"]["cloud_asr"]["items"], legacy["asr"]["cloud_asr"]["items"]);
        assert_eq!(saved["text_model"]["cloud_asr"]["items"], legacy["text_model"]["cloud_asr"]["items"]);
    }

    #[test]
    fn a_version_one_cloud_speech_list_ends_up_under_items_too() {
        let mut legacy = parse("schema_version = 1\n[asr.cloud_asr]\nselected = 1\nprofiles = ['{\"a\":1}']\n");
        assert_eq!(upgrade(&mut legacy), Ok(1));
        let cloud = legacy["asr"]["cloud_asr"].as_table().unwrap();
        assert!(cloud.get("profiles").is_none());
        let configs: Vec<_> =
            cloud["items"].as_array().unwrap().iter().map(|c| c["config"].as_str().unwrap()).collect();
        assert_eq!(configs[0], r#"{"a":1}"#, "the saved text is the first entry, untouched");
        assert_eq!(configs.len(), 3, "the missing bundled entries are completed");
        assert_eq!(cloud["selected"].as_str(), Some("qwen_asr"));
    }

    /// What version 2 wrote for the polish engine of a user who filled in all three forms.
    const V2_POLISH: &str = r#"
schema_version = 2
onboarded = true

[general]
shortcut = "LeftOption"
display_language = "en"

[asr]
source = "local"
local_model = "sensevoice-small"

[asr.provider]
kind = "compat"

[asr.provider.azure]
endpoint = ""
deployment = ""
reasoning_effort = "low"

[asr.provider.compat]
base_url = "http://asr.example/v1"
model = "whisper"
reasoning_effort = "low"

[polish]
enabled = true
source = "provider"
local_model = "qwen3.5-2b-instruct"

[polish.provider]
kind = "bedrock"

[polish.provider.azure]
endpoint = "https://dito.openai.azure.com/"
deployment = "gpt-6.1-terra"
reasoning_effort = "high"

[polish.provider.bedrock]
profile = "work"
region = "us-east-1"
model_id = "anthropic.claude-sonnet-4-5"
reasoning_effort = "low"

[polish.provider.compat]
base_url = "https://router.example/v1"
model = "vendor/model"
reasoning_effort = ""
"#;

    #[test]
    fn version_two_provider_forms_become_three_configurations_that_behave_the_same() {
        let mut legacy = parse(V2_POLISH);
        assert_eq!(upgrade(&mut legacy), Ok(2));
        assert_eq!(legacy[VERSION_KEY].as_integer(), Some(i64::from(SCHEMA_VERSION)));
        assert_eq!(legacy["onboarded"].as_bool(), Some(true), "unrelated settings are untouched");
        assert_eq!(legacy["general"]["shortcut"].as_str(), Some("LeftOption"));
        assert_eq!(legacy["text_model"]["source"].as_str(), Some("provider"));
        assert_eq!(legacy["asr"]["local_model"].as_str(), Some("sensevoice-small"));
        assert!(legacy["asr"].get("provider").is_none(), "speech never read the provider forms");
        assert!(legacy["text_model"].get("provider").is_none());

        let cloud = &legacy["text_model"]["cloud_text"];
        assert_eq!(cloud["selected"].as_str(), Some("bedrock"), "the old kind stays selected");
        let items = cloud["items"].as_array().unwrap();
        let identities: Vec<_> =
            items.iter().map(|c| (c["id"].as_str().unwrap(), c["name"].as_str().unwrap())).collect();
        assert_eq!(
            identities,
            [("azure", "Azure OpenAI"), ("bedrock", "Amazon Bedrock"), ("compat", "OpenAI-compatible API")]
        );
        let efforts: Vec<_> = items.iter().map(|c| c["params"]["reasoning_effort"].as_str().unwrap()).collect();
        assert_eq!(efforts, ["high", "low", ""], "each form keeps its reasoning effort");
        let bedrock = items[1]["params"].as_table().unwrap();
        assert_eq!(bedrock["temperature"].as_float(), Some(0.2), "the sampling the engine hard-coded");
        assert_eq!(bedrock["max_tokens"].as_integer(), Some(2048));
        for plain in [&items[0], &items[2]] {
            let keys: Vec<_> = plain["params"].as_table().unwrap().keys().collect();
            assert_eq!(keys, ["reasoning_effort"], "nothing else is sent that was not sent before");
        }

        let config: Config = legacy.try_into().unwrap();
        let configurations = config.text_model.text_configurations(config.general.lang());
        let target = |id: &str| configurations.get(id).unwrap().target.clone();
        assert_eq!(
            target("azure"),
            crate::config::CloudTextTarget::Azure {
                endpoint: "https://dito.openai.azure.com/".into(),
                deployment: "gpt-6.1-terra".into()
            }
        );
        assert_eq!(
            target("bedrock"),
            crate::config::CloudTextTarget::Bedrock {
                profile: "work".into(),
                region: "us-east-1".into(),
                model_id: "anthropic.claude-sonnet-4-5".into()
            }
        );
        assert_eq!(
            target("compat"),
            crate::config::CloudTextTarget::Compat {
                base_url: "https://router.example/v1".into(),
                model: "vendor/model".into()
            }
        );
        assert_eq!(config.text_model.label(), "bedrock:anthropic.claude-sonnet-4-5", "history labels do not change");
    }

    #[test]
    fn version_two_values_become_the_configurations_and_empty_saved_bedrock_fields_stay_empty() {
        let mut legacy = parse(
            r#"
schema_version = 2
[general]
display_language = "ja"
[polish]
enabled = true
[polish.provider]
kind = "azure"
[polish.provider.azure]
endpoint = ""
deployment = ""
reasoning_effort = "low"
[polish.provider.bedrock]
profile = ""
region = "ap-northeast-1"
model_id = ""
reasoning_effort = ""
[polish.provider.compat]
base_url = ""
model = ""
reasoning_effort = "low"
"#,
        );
        assert_eq!(upgrade(&mut legacy), Ok(2));
        let config: Config = legacy.try_into().unwrap();
        let mut expected = crate::config::CloudTextConfigurations::new(Lang::Ja);
        let bedrock = expected.get_mut("bedrock").unwrap();
        *bedrock.target.model_mut() = String::new();
        bedrock.params.reasoning_effort = crate::config::ReasoningEffort::Custom(String::new());
        assert_eq!(
            config.text_model.cloud_text,
            Some(expected),
            "what the file saved is not replaced by a new default"
        );
    }

    #[test]
    fn the_compatible_name_follows_the_files_language_and_odd_provider_tables_fall_back_to_the_old_defaults() {
        let names = |general: &str| -> String {
            let mut table = parse(&format!("schema_version = 2\n{general}\n[polish.provider]\n"));
            upgrade(&mut table).unwrap();
            table["text_model"]["cloud_text"]["items"][2]["name"].as_str().unwrap().to_owned()
        };
        assert_eq!(names("[general]\ndisplay_language = 'ja'"), "OpenAI 互換 API");
        assert_eq!(names("[general]\ndisplay_language = 'en'"), "OpenAI-compatible API");
        assert_eq!(names("[general]\ndisplay_language = 'zh'"), "OpenAI 兼容 API");
        let system = compat_name(DisplayLanguage::System.resolve());
        assert_eq!(names("[general]\ndisplay_language = 'system'"), system);
        assert_eq!(names(""), system, "a file without the setting follows the system");

        // An empty or unreadable provider table is what the typed load of version 2 made of it.
        for provider in ["[polish.provider]\nkind = 'nowhere'", "[polish]\nprovider = 5"] {
            let mut table = parse(&format!("schema_version = 2\n{provider}\n"));
            upgrade(&mut table).unwrap();
            let config: Config = table.try_into().unwrap();
            assert_eq!(config.text_model.cloud_text.unwrap().selected, "azure", "{provider}");
        }
        let mut without = parse("schema_version = 2\n[polish]\nenabled = false\n");
        upgrade(&mut without).unwrap();
        assert!(without.get("text_model").is_none(), "nothing saved, so the templates stand in");
    }

    #[test]
    fn newer_or_malformed_versions_are_refused_and_leave_the_table_alone() {
        let mut newer = parse("schema_version = 999\n[general]\nshortcut = \"x\"\n");
        let before = newer.clone();
        assert_eq!(upgrade(&mut newer), Err(UpgradeError::Newer(999)));
        assert_eq!(newer, before);

        for bad in ["-1", "4294967296", "\"1\"", "1.5", "true"] {
            let mut table = parse(&format!("schema_version = {bad}\n[general]\nshortcut = \"x\"\n"));
            let before = table.clone();
            assert!(matches!(upgrade(&mut table), Err(UpgradeError::Malformed(_))), "{bad}");
            assert_eq!(table, before, "{bad}");
        }
    }
}
