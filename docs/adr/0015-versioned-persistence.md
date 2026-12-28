# ADR-0015: Persisted formats are versioned and migrated before loading

- **Status**: accepted
- **Date**: 2026-11-10

## Context

`config.toml` outlived several shapes, and each upgrade was handled by a fix-up inside a `Deserialize` impl, such as inserting a missing prompt style while parsing. These patches are invisible at the file level, run on every load, cannot be tested apart from the type, and give no way to tell which shape a file has. A build that meets a file written by a newer version had no way to notice, so it could read the file as if nothing had changed and overwrite it on the next save.

## Decision

Every persisted format carries a schema version. A change to a persisted shape goes through an ordered, tested migration that runs on the raw data before typed loading. A migration never destroys the previous file: the original is backed up first, then the migrated file is written. Data written by a newer build is refused, not reinterpreted, and the file is left untouched. Fix-ups for old shapes inside `Deserialize` impls are not allowed; serde defaults only describe the current shape.

`config.toml` follows this now: a top-level `schema_version`, with a missing key meaning version 0. `ConfigStore::open` parses the file into a TOML table, runs the migrations in order, saves the original as `config.toml.v<old>.bak` before rewriting, and fails with `ConfigError::NewerSchema` for a version this build does not know. The SQLite store follows the same rule, with `PRAGMA user_version` as its version and ordered migrations run before the store is used.

## Schema versions

The `config.toml` shapes so far, one migration each (`MIGRATIONS` in `migrate.rs`):

| Version | What changed from the one before |
| --- | --- |
| 1 | Prompt sets gain the Herdr style with its default text |
| 2 | Cloud speech configurations are identified by id instead of position (the list was then named `cloud_asr.profiles`) |
| 3 | The three provider forms become named cloud polish configurations (`polish.cloud_polish`) with request parameters, the Bedrock temperature and token limit that were hard-coded become its parameters, `asr.provider` is dropped, and the cloud speech list `cloud_asr.profiles` is renamed `cloud_asr.items`, as in `polish.cloud_polish`, with its entries unchanged |
| 4 | Rename the spelling-reference toggle to `wordbook_for_polish` |
| 5 | Saved prompts are dropped and the defaults take their place, because the task rules moved from the prompt sets into the fixed scaffold (ADR-0012). Decided before any release; the backup keeps the old text |
| 6 | Command mode: `general.command_shortcut` (empty, meaning unset: derived as Shift plus the dictation shortcut, so it follows when that changes) and `general.confirm_before_replace` (off) are written into an existing `general` table |
| 7 | The model settings leave `polish` for their own table `text_model`, and `cloud_polish` is renamed `cloud_text`, because the model that polishes also runs commands and finds words. `polish` keeps `enabled`. Keychain accounts keep the `polish.` prefix |
| 8 | The Tools window gains a shortcut: `general.tools_shortcut` is written into an existing `general` table with its default, `Control+Option+T` |
| 9 | Transcription gains generated titles: `transcription.auto_title` (on) and `transcription.title_template` (the default instruction) are written into an existing `transcription` table |
| 10 | The default `transcription.title_template` becomes the language-agnostic English instruction; user-edited instructions stay unchanged |
| 11 | `general.display_language` adds `zh_hant`, `ko`, `mn`, and `fr`; existing values stay unchanged, and the version bump lets older builds report `NewerSchema` cleanly |
| 12 | The Local API service gains its `local_api` table: `enabled` (off), `port` (17841), `api_any_token` (off) and `mcp_any_token` (on). The access token is stored separately as the owner-only `local_api.token` file in Dito's data directory |
| 13 | The chat tool gains its `chat` table: `thinking` maps a text model (`local:` with the catalog id, `cloud:` with the configuration id) to its thinking choice. It starts empty and nothing is rewritten |
| 14 | The chat can use a model of its own, which starts as the text model. Nothing is rewritten; the version bump lets older builds report `NewerSchema` instead of dropping the choice |
| 15 | Dictation and Command each gain an optional second shortcut in `general`. The existing shortcut ids and record mode keep their meanings. Both second slots start absent |
| 16 | Saved prompt sets gain the default Orca rules wherever the Orca entry is missing. Existing rules and custom application targets keep their values |
| 17 | The Slack, Herdr and Orca presets get revised instructions only where both the saved instruction and style samples match the previous built-in preset exactly. Custom rules, bindings and disabled presets keep their settings |
| 18 | Saved prompt sets gain the shared agent rules for Rex wherever the Rex entry is missing. Existing rules and custom application targets keep their values |
| 19 | Shortcut ids in `general` may name an extra mouse button: `Mouse3` (middle), `Mouse4` or `Mouse5` (side buttons), alone or with modifiers such as `Shift+Mouse4`. Nothing is rewritten; the version bump lets older builds report `NewerSchema` instead of reading a saved mouse shortcut as an unknown id and falling back to the default |
| 20 | Dictation polish gains `polish.escalation` (tiered polish): `enabled` (off), an optional `target` (`local` with a catalog id or `cloud` with a configuration id), an optional `min_chars` and `app_bundle_ids` (empty). Nothing is rewritten; the version bump lets older builds report `NewerSchema` instead of dropping the table |
| 21 | `general` gains `auto_check_updates` (on: check for a newer release on launch and periodically) and an optional `include_prereleases` (absent: a prerelease build is offered prereleases and a stable build is not; `true` or `false` is the user's choice). Nothing is rewritten; the version bump lets older builds report `NewerSchema` instead of dropping the choices |
| 22 | `general.include_prereleases` becomes `general.update_channel` (`stable`, `beta` or `alpha`): `true` becomes `alpha`, `false` becomes `stable`, and an absent value stays absent, so the channel follows the running build (`-alpha` builds Alpha, other prerelease builds Beta, release builds Stable) until the user picks one |
| 23 | `hf_endpoint`, an optional top-level `https://` base URL that model files are downloaded from before Hugging Face. Absent means Hugging Face only. Nothing is rewritten; the version bump lets older builds report `NewerSchema` instead of dropping the choice |
| 24 | `polish.escalation` is removed, because tiered polish left the app before any screen could set it up. The rest of `polish` keeps its values, and the backup keeps a table written by hand |
| 25 | `general` gains `cursor_text_to_cloud` (off: a cloud text model gets no text from around the cursor or the selection). Nothing is rewritten; the version bump lets older builds, which always send that text, report `NewerSchema` instead of dropping the choice |
| 26 | `wordbook_suggestions` at the top level (on, also for a file from before it: an inserted dictation is read back once to suggest the words the user corrected). Nothing is rewritten; the version bump lets older builds report `NewerSchema` instead of dropping the choice of a user who switched it off |
| 27 | Agent access gains its `agents` table: `enabled` (off) and `agents.rights` with `read_history_and_meetings`, `add_words`, `use_models` and `change_settings_and_prompts` (all off). Nothing is rewritten; the version bump lets older builds report `NewerSchema` instead of dropping what the user allowed |
| 28 | `agents` gains `kept_prompts`: the user's own text of each prompt an agent changed (`prompt.language`, `prompt.target`, absent for the common rules, and `text`), until the user undoes, keeps or edits the change. Nothing is rewritten; the version bump lets older builds report `NewerSchema` instead of dropping these texts |
| 29 | `local_api.mcp_any_token` is removed with the MCP endpoint of the Local API, whose place agent access takes. The rest of `local_api` keeps its values |
| 30 | `agents.rights` gains `record_meetings` (off: an agent may not ask for a recording). Nothing is rewritten; the version bump lets older builds report `NewerSchema` instead of dropping what the user allowed |

Version 3 keeps the Keychain accounts `polish.azure` and `polish.compat` working by giving the migrated configurations the ids `azure`, `bedrock` and `compat`; every later configuration has a random id suffix, so the key of a removed one is never picked up by a new one.

A build that supports config schema 14 leaves a schema-15 file untouched and reports that it was saved by a newer Dito. After an upgrade from schema 14, keep the current file separately and restore `config.toml.v14.bak` as `config.toml` to use the earlier build with its pre-upgrade settings.

The SQLite store counts its migrations in `PRAGMA user_version` (`MIGRATIONS` in `store/schema.rs`):

| Version | What changed from the one before |
| --- | --- |
| 1 | The schema from before versioning, adopted unchanged |
| 2 | `history` gains the engine labels `asr_engine` and `polish_engine` |
| 3 | The wordbook table is renamed in place and keeps its rows |
| 4 | `history` gains `asr_ms` and `polish_ms` (step times), `source` (the text a command worked on) and `command` (the details of a command run as JSON); all nullable, so earlier rows are unchanged |
| 5 | Transcription sessions and their paragraphs: `transcripts` and `transcript_paragraphs`. A paragraph keeps the text the user reads and edits and the recognized words, so a failed polish never loses them |
| 6 | `transcripts` gains `recorded_ms`, the time recorded across its sessions without the gaps between them; nullable, so an earlier transcript uses its span from start to end |
| 7 | Chat conversations: `chats` and `chat_messages`. A message keeps the files and meetings it carried as a JSON list in `attachments`, with their text copied in |
| 8 | Spoken forms of a wordbook term: `wordbook_spoken`, one row per form a transcript may say instead of the term. `lang` is NULL when the form counts for every language, else `ja`, `en` or `zh`. The wordbook keeps its rows unchanged: a word without spoken forms has none |
| 9 | History search index: `history_fts`, an external-content FTS5 table with the `trigram` tokenizer over `raw`, `polished` and `source`, kept in step by insert, update and delete triggers on `history`. The migration rebuilds it from the rows already there; `history` keeps its rows unchanged |
| 10 | The memo of a meeting's live notes: `meeting_notes`, one row per transcript, deleted with it (`ON DELETE CASCADE`, with foreign keys on for every connection). `memo` holds its groups as JSON; `span_from_ms`, `span_until_ms` and `covered_ms` say how far it reaches. Earlier meetings have no row |

Version 4 stores the details of a command in one JSON column, `CommandDetails`. Its shape is a persisted shape like any column: a change to it is a new migration of the stored JSON, and `CommandDetails` gets no serde defaults to paper over old rows. A row whose details a build cannot read (written by a newer build) still lists, without them.

`chat_messages.attachments` follows the same rule: the `Attachment` shape gets no serde defaults, a change to it is a new migration of the stored JSON, and a message whose attachments a build cannot read still lists, without them. A reply found `generating` when the store opens was cut short and is set to `stopped` with its words.

`meeting_notes.memo` follows the same rule for its shape, `PersistedMemo`, which gets no serde defaults. A memo a build cannot read is `StoreError::MalformedMeetingNotes`, never an empty memo, and the error keeps only the JSON error's category, line and column, never its message, which can quote the memo (ADR-0008): the notes then start over, and their next memo replaces the row. A language a build does not know reads as unset.

## Alternatives Considered

### Tolerant `Deserialize` impls and serde defaults only

- Pros: No version field; old files load without a rewrite
- Cons: Shapes cannot be told apart, renames and removals cannot be expressed, fixes run on every load and are not tested as steps
- Why not chosen: This is the state that caused the problem

### Rewrite in place without a backup

- Pros: Simpler; no leftover files
- Cons: A faulty migration or a downgrade loses the user's settings with no way back
- Why not chosen: Rejected; settings and prompts are user-written content

### Reset to defaults when the file cannot be read

- Pros: The app always starts
- Cons: Silently discards the user's configuration
- Why not chosen: Rejected; an unreadable or newer file is reported and kept

## Consequences

Each shape change costs one migration function and one test, and the schema version is a visible fact in the file. Downgrading to an older build after a migration is refused rather than corrupting data; the user's previous file remains as the backup. Backups accumulate one per migrated version and are never deleted by Dito.

## Pitfalls

Moves that look reasonable but go against this decision:

- Patching old shapes inside serde impls, `#[serde(default)]` tricks or `Value` round-trips.
- Renumbering or editing a migration that has shipped; add a new one instead.
- Reading names, templates or defaults from live code inside a migration. Spell them out, so the step keeps its result when a label or a bundled template changes.
- Silently resetting an unreadable file, or loading a newer file and saving it back.
- Changing a persisted shape without bumping the schema version.

## Review Triggers

A second persisted format needs a shared migration runner, or users need to move between builds in both directions.

## Code

`crates/dito-core/src/config/migrate.rs`, `crates/dito-core/src/config/store.rs`, `crates/dito-core/src/store/schema.rs`.
