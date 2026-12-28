# Glossary

One word per concept across code, documentation, and UI copy. When a name in code disagrees with this table, the table wins and the code is renamed. Persisted keys (TOML, SQLite, Keychain items) keep their shipped spelling: renaming them requires a migration ([ADR 0015](adr/0015-versioned-persistence.md)). `messages.toml` keys follow the screen copy they name ([ADR 0011](adr/0011-japanese-first.md)).

The **JA**, **EN**, and **ZH** columns give the canonical UI terms (`—` when a concept is internal and never appears in UI copy).

## Dictation flow

| Term | Meaning | JA | EN | ZH | Code | Avoid |
| --- | --- | --- | --- | --- | --- | --- |
| Dictation | One run from shortcut to inserted text | 音声入力 | Dictation | 语音输入 | `controller` actor, `DictationHandle` | session, job (for the whole run) |
| Clip | The audio of one recording, 16 kHz mono | — | — | — | `AudioClip`, `Recorder` | recording (as a noun for the audio), sample |
| ASR | Speech recognition, as a stage and as a model kind | 音声認識 | Speech recognition | 语音识别 | `Transcriber`, `AsrRequest`, `asr_*` | STT, recognizer (except sherpa-onnx's native `Recognizer`) |
| Transcribe | Turning a clip into its raw transcript (`Output::raw`) | 認識 | Transcribe | 识别 | `Transcriber::transcribe`, `PipelinePhase::Transcribing`, `HudState::Transcribing` | recognize, recognized text |
| Polish | Cleaning up and formatting a transcript with the text model | 文章整形（整形） | Polish | 文本润色（润色） | `PolishJob`, `pipeline::polish_text`, `polish.enabled` | rewrite, refine, clean up |
| Text model | The language model that polishes dictation, runs the command tools, chats, and finds words for the wordbook; local or a cloud configuration | テキストモデル（テキスト） | Text model (Text) | 文本模型（文本） | `TextModel`, `TextRequest`, `Config::text_model`, `ModelKind::Text`, `Role::Text` | polish model, polisher, LLM, AI model (Keychain accounts keep their shipped `polish.` prefix) |
| Pipeline | Transcribe, then polish, for one clip; excludes recording and insertion | — | — | — | `pipeline::run`, `PipelineJob`, `PipelinePhase` | |
| Insertion | Putting the final text into the focused app by key input or paste | 入力 | Input | 输入 | `Sink`, `InsertMethod`, `Delivery` | typing-in, output |
| Delivery | The outcome of an insertion: inserted, copied to the clipboard, or failed | — | — | — | `Delivery` | |
| Common rules | The base polish instructions shared across every app for one language | 共通ルール | Common rules | 通用规则 | `PromptSet::base` | base prompt, global style |
| App rules | Polish instructions and optional writing examples layered on top of the common rules for one app target | アプリ別のルール | App rules | 应用规则 | `AppRules`, `BuiltinAppRules`, `PromptSet::app_rules` | style, app style, profile, preset, app settings |
| App target | Which app rules apply: fallback (`Other`), built in (`Slack`, `Teams`, `Herdr`, `Orca`, `Rex`), or a user-configured app | 対象のアプリ（その他） | Application (Other) | 目标应用（其他） | `AppTarget` | style, profile (persisted SQLite `style` column and `disabled_builtin_styles` TOML key keep their shipped spelling) |
| Wordbook | Words the user wants spelled as written: passed to ASR as hotwords, optionally to polish, and written as the term wherever a transcript spells it as it sounds or says one of its spoken forms | 単語帳 | Wordbook | 单词本 | `Store::wordbook_entries`, `WordbookEntry`, `PipelineJob::wordbook`, `wordbook_for_polish`, `spoken_forms::normalize_entries` | dictionary, glossary (this file), vocabulary (except the `reference_vocabulary` prompt tag) |
| Spoken form | How a wordbook term is said rather than written. The user enters one for any term (`meeting` or `ミーティング` for `MTG`), optionally scoped to Japanese, English or Chinese; one is also derived from the shape of a term with a digit, a symbol or mixed case (`one on one` for `1on1`, `c sharp` for `C#`) | 話すときの言い方（任意） | How you say it (optional) | 说话时的说法（可选） | `WordbookEntry::spoken`, `WordbookEntry::lang`, `SpokenForms`, `spoken_forms::normalize_entries` | pronunciation, homophone |
| Word finder | Offers terms for the wordbook from pasted text, a chosen file, or the reply of another AI to a copied prompt | 解析して追加 | Analyze and add | 解析并添加 | `word_finder::find_words`, `read_source`, `read_reply`, `Candidate` | auto learning, extraction, import (that adds a word list as it is) |
| Suggestion | A word the user corrected in an inserted dictation, waiting to be added to the wordbook or removed; in memory only | 修正から見つけた候補 | Found in your corrections | 从改正中找到的候选 | `WordbookSuggestions`, `LearnedCandidate`, `wordbook_suggestions`, `CorrectionSource` | auto learning, candidate (that is a word finder result) |
| Model comparison | Rounds of one recording transcribed blind by up to five chosen speech models, local or cloud, rated good or poor and summed into a ranking | 聞き比べる | Compare | 对比试听 | `asr_compare::{Contender, Scoreboard}`, `services::compare_transcribe`, `settings/models/compare.rs` | benchmark (that is `bench/`), test (that is the connection test) |
| Hotword | A wordbook word as ASR receives it | ホットワード | Hotword | 热词 | `AsrRequest::hotwords`, `is_hotword_echo` | vocabulary, keyword |
| Speech language | The spoken language passed to ASR and used to pick polish rules (`ja`, `en`, `zh`, or `Auto`), named as the language as a whole rather than a script or regional variant | 優先言語（日本語, 英語, 中国語; HUD: 日, En, 中） | Preferred language (Japanese, English, Chinese; HUD: 日, En, 中) | 优先语言（日语, 英语, 中文; HUD: 日, En, 中） | `PreferredLanguage`, `Lang::name` | script or regional variants in speech/HUD/prompt pickers |
| History | Stored dictation runs with their audio, and command runs with their instruction, decision, tool, source text, result, outcome, and step times | 履歴 | History | 历史 | `HistoryEntry`, `HistoryKind`, `CommandDetails` | log (the debug log is `dito_trace`, see [DEBUGGING.md](DEBUGGING.md)) |

## Engines and models

| Term | Meaning | JA | EN | ZH | Code | Avoid |
| --- | --- | --- | --- | --- | --- | --- |
| Source | Where a stage runs: on the Mac (`Local`) or over HTTP (`Provider`) | ローカル, クラウド | Local, Cloud | 本地, 云端 | `config::Source` | mode, backend, "provider" in UI copy |
| Engine | The active implementation built from the settings for one stage | エンジン | Engine | 引擎 | `Engines`, `EngineFactory`, `EngineConfig` | |
| Provider | A cloud service that serves a stage | — | — | — | `provider/`, `ProviderError`, `ProviderResult` | vendor, remote |
| Configuration | One saved cloud setup (name, request or endpoint, model), selected from a row of tiles | 設定 | Configuration | 配置 | `CloudAsrConfiguration`, `CloudTextConfiguration` | profile, preset, connection |
| Template | A bundled starting point for a cloud configuration | テンプレート | Template | 模板 | `CloudAsrTemplate`, `CloudTextTemplate`, `design/asr-templates/` | preset |
| Profile | An AWS shared-config profile | AWS プロファイル | AWS profile | AWS 配置文件 | `aws_profiles` | any other use (`config/migrate.rs` retains the retired `cloud_asr.profiles` key) |
| Model | Downloadable local weights or a remote model identifier | モデル | Model | 模型 | `ModelSpec`, `ModelState`, `ModelManager` | |
| Warm-up | Getting the cloud engines of a run ready while its recording runs: each one built, with a connection open | — | — | — | `Engines::warm_up`, `Engines::warm_up_text`, `Transcriber::preconnect`, `TextModel::preconnect` | preload, prefetch (loading a local model ahead of use is `LocalEngines::warm`) |
| Runtime | A native inference library behind `dito-local` | — | — | — | `Runtime`, `AsrRuntime`, `LlmRuntime`, `dito-runtimes` | engine, backend |
| Backend | The trait through which `dito-core` reaches local engines | — | — | — | `LocalBackend` | |
| Settings | Everything the user can configure, stored in `config.toml` | 設定 | Settings | 设置 | `Config`, `ConfigStore` | preferences, options |

## Command routing

How a command is decided is in [INTENT_ROUTING.md](INTENT_ROUTING.md); how it is shown is in `design:hud/command`.

| Term | Meaning | JA | EN | ZH | Code | Avoid |
| --- | --- | --- | --- | --- | --- | --- |
| Command | One run from the command shortcut to a replaced selection, an answer, or a cancel | コマンド | Command | 命令 | `RunKind::Command`, `controller` actor | agent, action |
| Selection | The text selected in the frontmost app, captured when a command starts and again when recording ends | 選択範囲 | Selection | 所选内容 | `SelectionSource`, `CapturedSelection` | context, target |
| Surrounding text | The rest of the focused field's text around a command's selection or a dictation's cursor (cursor context), trimmed to a budget and passed to tools or polish as reference only | — | — | — | `Surrounding` | selection, context |
| Instruction | What the user asks for, spoken or typed, about the selection | 指示 | Instruction | 指令 | `intent::request` | query, prompt (the prompt is what the model reads) |
| Tool | One prompt for one intent, executed on the selection after routing | — | — | — | `command` module | action, skill |
| Command window | The small window above the capsule when a command needs a choice, text, confirmation, or shows an answer | — | — | — | `HudState::{Choosing, NeedsText, Confirm, Answer}` | panel, dialog, popup |
| Intent | What an instruction asks for: polish, rewrite, translate, summarize, reply, ask, cancel, or none | — | — | — | `Intent` | action, tool |
| Rewrite | Changing length, tone, format, audience, or wording on purpose | 書き換え | Rewrite | 改写 | `Intent::Rewrite`, `RewriteOp` | as a word for the polish stage |
| Router prompt | The fixed prompt listing one lettered option per intent | — | — | — | `intent::system_prompt`, `router_system.txt` | |
| Option | One lettered choice in the router prompt | — | — | — | `intent::OPTIONS` | for anything in settings |
| Reading | What one prompt pass returns without generating tokens | — | — | — | `Reading`, `LlmRuntime::read` | |
| Head | A small fitted classifier over a reading, tied to one model file and one router prompt | — | — | — | `Head`, `Heads` | adapter, layer |
| Decision | The chosen intent with its probability | — | — | — | `Decision` | |

## Interface

| Term | Meaning | JA | EN | ZH | Code | Avoid |
| --- | --- | --- | --- | --- | --- | --- |
| Display language | The UI locale of menus, settings, and the HUD, shown as a self-name including script variant (such as Simplified or Traditional Chinese) | 表示言語（日本語, English, 简体中文, 繁體中文, 한국어, Монгол, Français） | Display language (日本語, English, 简体中文, 繁體中文, 한국어, Монгол, Français) | 界面语言（日本語, English, 简体中文, 繁體中文, 한국어, Монгол, Français） | `DisplayLanguage`, `Lang::native_name` | conflating UI script variants with speech language |
| HUD | The floating capsule that shows live dictation and command state | HUD | HUD | HUD | `hud/`, `HudState`, `HudView` | overlay, toast |
| HUD state | For dictation: hidden, listening, transcribing, polishing, inserted, copied, not polished (inserted or copied), error; command adds thinking, working, its windows, and replaced | — | — | — | `HudState` | |
| Tools window | The standalone workspace window outside Settings that hosts Dito's interactive tools (Transcription, Chat, the Local API and Agents in the `ツール` sidebar) | ツールウィンドウ（メニュー: ツールを開く） | Tools window (menu: Open Tools) | 工具窗口（菜单: 打开工具） | `tools/` | feature window, transcription window |
| Transcription | Continuous live transcription of desktop audio, the microphone, or both into an editable meeting entry inside the Tools window | 書き起こし | Transcription | 转写 | `transcription/` | meeting mode, live dictation |
| Chat | Multi-turn conversation in the Tools window with the chat model, with optional file and meeting transcript attachments | チャット | Chat | 聊天 | `chat/`, `tools/chat/` | assistant |
| Chat model | The model the chat uses: the text model by default, or its own local model or cloud configuration; a separate local one stays loaded or loads only while the chat is open | チャットモデル | Chat model | 聊天模型 | `ChatSettings`, `Config::chat_engine`, `services::chat_model` | assistant model |
| Live meeting notes | The notes beside the transcript of a recording meeting: current topic from the last minute, up to three earlier topics, and a whole-meeting memo updated about every five minutes. The chat model in use writes them; the memo and its watermark are saved with the transcript and shown again after the meeting, the topics stay in memory | 会議メモ | Meeting notes | 会议笔记 | `meeting_notes`, `tools/transcription/notes/` | summary, recap |
| Active recording | The meeting a transcription session is writing, with whether it records, is paused or winds down | 録音中 / 一時停止中 | Recording / Paused | 正在录音 / 已暂停 | `ActiveRecording` | current session |
| Recording mark | The menu bar icon and the running time beside it while a meeting is recorded or paused | — | — | — | `menubar::recording` | tray badge |
| Meeting context | The latest available text of a meeting: closed paragraphs plus the words still being heard | — | — | — | `MeetingContext` | transcript snapshot |
| Linked meeting | A meeting attached in Chat while it records; it stays with the conversation, is read again on every send and is left behind when another chat opens | — | — | — | `ChatPage::linked` | live attachment |
| Local API | The opt-in loopback service (`127.0.0.1`) in the Tools window that serves the active text and speech models over an OpenAI-compatible HTTP API | ローカル API | Local API | 本地 API | `local_api/`, `tools/local_api/` | local server |
| Agent | An AI program outside Dito, such as Claude Code or Codex, that uses Dito for the user | エージェント | Agent | Agent | `agents/`, `tools/agents/` | assistant, client (a client uses the Local API) |
| Agent access | The opt-in service on a Unix socket in the data directory through which agents use Dito, always by way of the `dito` command | — | — | — | `agents/`, `AgentSettings` | Local API, server |
| Command link | The link `~/.local/bin/dito` to the `dito` command in the app bundle, which the Agents page installs and removes and a launch repairs after the app moved | dito コマンド | dito command | dito 命令 | `CommandLink`, `CommandState` | symlink, CLI install |
| Right | What the user allows agents to do: read history and meetings, add words, use models, change settings and prompts, and record meetings. One set for all agents, all off by default | — | — | — | `Right`, `Rights` | permission (that is one macOS grants), scope |
| Confirmation card | The card on which the user accepts or refuses, by a mouse click, a change or a recording an agent asked for | — | — | — | `Confirmations`, `agents::Card`, `hud/view/agent_card.rs` | command window, dialog |
| Kept prompt | The user's own text of a prompt that an agent changed, kept until the user brings it back, accepts the change, edits the prompt or removes its app | — | — | — | `KeptPrompt`, `AgentSettings::kept_prompts` | backup, history (that is the undo steps of an editor) |
| Access log | Which agent called which tool, when, with what outcome, which words it added and which settings it changed; never the text it read, in memory only | — | — | — | `Access`, `Action`, `Outcome` | history |
| Agent tool | One thing an agent can ask Dito for over MCP or with a `dito` subcommand | — | — | — | `AgentTool` | tool on its own (that is a command's prompt) |
| Speech detection | The on-device voice activity detector model role (`Silero VAD`) that cuts live streams into utterances | 発話検出 | Speech detection | 发话检测 | `ModelKind::Vad`, `VoiceDetector` | speaker detection, diarization |
| Tile | The horizontal card control representing one saved cloud configuration | — | — | — | `ConfigTile`, `config_tiles/` | card (cards are grouped containers) |
| Page | One screen of the settings window | — | — | — | `settings/*` | tab |
| Motion scope | The owner of animation state for one view | — | — | — | `MotionScope` | |
| Design section | A board or item of `design/dito.figcraft`, referred to by id | — | — | — | `design:<id>`, `design/sections.toml` | page or board numbers |

## Design references

Code, docs, and skills name a design section as `design:<id>` (for example `design:settings/cloud-models/tile-row`), never by number. `design/sections.toml` maps each id to its board and layer name, so renumbering the design file means editing that file and `design/README.md`. `design/README.md` is the one exception: it documents the file's own numbering and cites layers by the names they carry. `mise run check:design-refs` checks that every reference resolves and that the layer names still exist in the saved design.

## Where each concept lives

| Concept | Crate | ADR |
| --- | --- | --- |
| Dictation flow, pipeline, controller | `dito-core` | [3](adr/0003-never-lose-speech.md), [5](adr/0005-reliable-delivery.md) |
| Cloud ASR requests | `dito-core` (`provider/configured_asr`) | [7](adr/0007-declarative-cloud-asr.md) |
| Local models and runtimes | `dito-local`, `dito-runtimes` | [2](adr/0002-local-first.md) |
| Intent routing | `dito-core` (`intent`), read through `dito-local`'s `LlmRuntime` | |
| Microphone | `dito-audio` | |
| Shortcuts, permissions, insertion, Keychain | `dito-platform` | [6](adr/0006-minimal-permissions.md) |
| Settings, schema versions | `dito-core` (`config`) | [10](adr/0010-one-home-per-setting.md), [15](adr/0015-versioned-persistence.md) |
| History, wordbook, stats, transcripts, chats | `dito-core` (`store`) | [8](adr/0008-data-stays-local.md) |
| Meeting transcription, live meeting notes, chat, Local API | `dito-core` (`transcription`, `meeting_notes`, `chat`, `local_api`), `dito-app` (`tools`) | [6](adr/0006-minimal-permissions.md), [8](adr/0008-data-stays-local.md), [13](adr/0013-ui-state-ownership.md) |
| Agent access | `dito-core` (`agents`), `dito-agent` | [17](adr/0017-agent-socket.md) |
| UI copy | `dito-core` (`i18n/messages.toml`) | [11](adr/0011-japanese-first.md) |
| Shared controls, motion, typography, color tokens | `dito-ui` (`crates/dito-ui/src`) | [13](adr/0013-ui-state-ownership.md), [16](adr/0016-ui-kit-crate.md) |
| App-bound UI, HUD, settings, Tools window, onboarding | `dito-app` (`crates/dito-app/src/ui` for app-bound controls) | [4](adr/0004-hud-out-of-the-way.md), [13](adr/0013-ui-state-ownership.md), [14](adr/0014-silent-launch.md) |
