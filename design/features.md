# Dito: Goals and Features

What the app is for and what it does, from the user's side. How it looks and moves is in `dito.figcraft` (conventions in [README.md](README.md)); how it is built is in [docs](../docs/README.md).

## Goals

- **Speak instead of type, anywhere.** One shortcut, then talk; polished text appears where the cursor is, in any app.
- **Never lose what was said.** If polishing fails, the raw text is inserted and the HUD says that it is the original. If there is nowhere to type, the text goes to the clipboard. Every result stays in History.
- **Stay out of the way.** The HUD never takes focus, never covers menus, and disappears when done. Starting Dito opens no window. Settings change in one place each.
- **Local first, cloud when wanted.** Speech recognition and polishing each run on the Mac or through a provider, chosen separately.
- **Japanese first.** The UI is designed in Japanese; English, Simplified Chinese, Traditional Chinese, Korean, Mongolian and French are available. The speech language is a separate setting.
- **Calm and precise.** Short, purposeful motion; no flashing; Reduce Motion respected everywhere.

## Dictation

- Press either configured dictation shortcut (right ⌥ alone by default), speak, and the speech is transcribed, optionally polished, and typed at the cursor.
- **Toggle mode** (default): press to start, press again to finish. **Hold mode**: speak while holding the key, release to finish. While recording in either mode, a new dictation or command shortcut press finishes the current run.
- Esc or × cancels while recording, for a dictation and for a command; ✓ finishes; Stop cancels transcription or polishing.
- Each lone-modifier shortcut has its own 0.4 s typing window. An ordinary key pressed within that window drops the recording that modifier press started.
- Recordings stop at 5 minutes; a countdown appears in the last minute.
- Insertion uses key input (default) or paste, with automatic fallback, and restores the clipboard afterwards.
- Other audio is muted while the microphone is live (on by default).
- Silent or very short clips are discarded quietly.
- With a local text model, polishing and commands use the text around the cursor or the selection as reference. With a cloud text model they do so only when カーソル付近の文章を送る is on (General, off by default, shown only for a cloud text model); off, that text is not read, polishing sends only what was said, and a command sends only the instruction and the selected or entered text. Terminals, password fields and fields under secure keyboard entry are never read for this, with any model (`design:settings/general/cursor-text`).
- The polishing style follows the app in front. Dito offers built-in rules for Slack, Teams, Herdr, Orca, and Rex when those apps are installed, along with custom app rules and an Other fallback.

## Command

- Either configured command shortcut starts a command. The primary shortcuts support the chord described below. Each secondary shortcut triggers its action directly.

- Select text in any app, press the command shortcut (Shift plus the dictation shortcut by default, so ⇧ right ⌥ at first; it follows the dictation shortcut until you set your own in General) and say what to do with it: polish, rewrite, translate, summarize, reply to it or ask something about it. A polish, rewrite or translation replaces the selection; a reply is the response to a message you received, shown for confirmation with Copy only, never written over the message or inserted. Text that cannot be edited (a preview, a web page, a read-only view) is never written over: the confirm window opens with Copy only, as for a reply, and only an editable selection whose write fails falls back to the gold Copied outcome. Apps that expose no text to Accessibility, such as Zed, are read by copying the selection (also in a read-only preview, where the Edit menu's Copy item stays disabled); the clipboard is put back as it was, and the result is pasted over the selection when the app's Cut item shows it can be edited.
- The two keys of the default command shortcut can go down in either order. When the dictation modifier lands first and Shift follows within 0.4 s, the recording that just started becomes a command in place (the selection is read then and the capsule turns blue) instead of being cancelled and started again; Shift added later is ignored. Recording starts at the first key either way, but the capsule waits up to 150 ms for Shift: with Shift it pops in blue and never gold, without it pops in gold 150 ms later than a plain dictation, and a typing chord such as Cmd+C inside the wait shows no capsule at all. Shift after the wait fades the visible gold capsule to blue over 160 ms (the reverse handover fades back the same way). The gap between the two keys is logged as `chord_gap_ms` for tuning the wait. The selection is read again when the recording ends, so you can change it while you speak; if that second reading fails, the first one stands. In toggle mode press once, speak, and press again to finish; Esc cancels.
- The instruction can be typed instead: hovering the capsule shows a keyboard button that opens a field. A polish button next to it polishes the selection at once.
- The capsule turns blue for a command and shows only the state: transcribing, thinking, working, then a blue check.
- A small window opens above the capsule only when needed: to choose between tools when the instruction is unclear, to enter text when nothing is selected, to confirm a result before it replaces the selection (always for a summary, for everything with the setting on), and to show the answer to a question. A reply always waits for confirmation. Something Dito cannot do, such as "send this to Sato", is not a command: nothing runs, and a gray capsule says the instruction was not recognized, then hides after 3 s. A question asked with nothing selected is answered on its own, without the text of the field around the cursor.
- A command needs a local text model, which also decides what the instruction asks for.
- One step per instruction for now.

## Transcription

- Lives in the Tools window (ツールウィンドウ), outside Settings, opened from the menu bar (ツールを開く), the Dock menu or its global shortcut (Control+Option+T by default, set in General under システム). The 書き起こし page is the first tool under ツール.
- Started and stopped from the bottom Dock Panel; nothing is recorded until the user starts a session. At rest the panel is a small tray around the 新しい会議 button; sources are chosen while recording, not before. Pressing it folds the button into the 停止 circle at the panel's right end while the panel widens and grows into one live lane per source above a bar with the timer, the title, the two source toggles and a 一時停止 circle that freezes the clock while the session is paused; the controls grow out of the center and keep fixed 8 pt gaps. A start that takes longer than a moment shows 準備中 first. Stop asks once: the first press widens the circle into a 停止する？ pill that flashes once and keeps a soft halo, the second ends the meeting, and a pause, Esc or four seconds without a press folds it back into the circle. Browsing the list or an older transcript during a session tucks it back into that bar. Stopping keeps the transcript open and folds the panel into a status capsule that only reads 整形中 while the last words are polished, then returns it to the tray around 新しい会議. The tray is available beneath both the list and finished transcripts. Starting a session opens its new transcript. While recording, each lane's 聞き取り中 breathes gently; a pause shows 一時停止中 in the lanes and the title and turns the recording dots muted.
- The list groups transcripts by day under 今日, 昨日 and the date, with a search field and すべて, 今日, 今週 filters. It scrolls under the floating tray, shows a scroll thumb while hovered, and a generated title keeps its leading emoji.
- A finished meeting can be continued while its last recording ended less than 3 hours ago: the tray widens to show 録音を再開 beside 新しい会議, and continuing appends a new session to the same transcript. Pressing either button folds 録音を再開 into the 一時停止 circle and 新しい会議 into the 停止 circle as the tray grows into the panel. Older meetings keep only 新しい会議.
- The gear beside the page title opens this tool's settings dialog. タイトルの自動生成 is on by default: when recording ends and polishing finishes, the text model gives an untitled meeting a short title from what was said, following an editable prompt that asks for one emoji and about ten characters. A title the user typed is never replaced; without a text model the meeting stays 無題.
- Before the first session, a readiness check lists what is missing: the マイク and システムオーディオ録音 permissions and the voice activity model, each with one fix.
- Records one or both sources the user picks: デスクトップ音声 (what the Mac plays, through a system audio tap on macOS 14.6 or later) and マイク (the user's own voice, such as a long monologue). With both, meant for headphones, the two are kept apart as 自分 and 相手. Either source can be turned off or back on during a session (at least one stays on): an off source is closed, so the macOS microphone indicator goes out, and its lane folds away.
- Speech is cut into utterances by Silero VAD and recognized as each one ends with the speech engine chosen for dictation. While an utterance goes on, it is recognized again about every second when the engine is free; the final recognition of a finished utterance always goes first and cancels a partial one in progress.
- The paragraph still being heard stays in its speaker's lane of the Dock Panel for the whole session: its settled words in normal text, then the unsettled words with a sweeping gradient and a trailing ellipsis (trailing punctuation removed). Unsettled words stay until their final text replaces them. Only closed paragraphs are rows, first marked 整形中 and then editable; a reader at the end of the entry stays at the end as rows arrive.
- Utterances are grouped into paragraphs at a 2 second pause, a change of speaker, the first sentence end past 80 characters (about three sentences), or 280 characters without one. A closed paragraph goes to polishing at once.
- Each paragraph is polished with the two paragraphs before it as read-only context, plus the wordbook when it applies to polishing. A paragraph keeps the recognized words if polishing fails or is off.
- Each session is one entry, like a memo: a title, the start time and length, and its paragraphs with time and speaker. Finished paragraphs are edited in place; an entry can be copied as text or deleted.
- The voice activity model (Silero VAD, about 0.6 MB) is downloaded from the 発話検出 tab of the Models page, like every other model.
- While a meeting records, the book button beside すべてをコピー opens 会議メモ beside the transcript (`design:tools/recording/live-notes`). A pinned 今の話題 block at the top says what is being discussed now in a topic of up to two lines, with the time it covers. It is rewritten from the last minute of speech about every 30 seconds while new speech arrives, with more time between requests when the model is slow. Up to three earlier topics stay under it in muted text, without a label, until the memo takes them in.
- Below it, これまでの要点 is a memo of the whole meeting in four groups: 決まったこと, やること (with an owner and deadline when someone said them), 未決, and 話の流れ with times. Every five minutes it is rewritten from the previous memo and the new speech, never from the 今の話題 hints, so it corrects them; empty groups are hidden and each group has a cap, so a long meeting keeps a memo of the same size.
- The first 今の話題 comes as soon as the panel has speech, and the memo follows immediately when the panel opens on an already long meeting. New results replace the text in place, with no loading indicator. When paused, only the first topic can be written. During silence the last notes stay in place. When the meeting ends, one last memo is written and 今の話題 is hidden. A failed request keeps the last result. A failure line appears after two consecutive topic failures or any memo failure. The notes are written in the meeting's language, whatever the app's language. They use the chat model in use, on this Mac or in the cloud. The memo is saved with the meeting and deleted with it; the topics stay in memory.
- Every ended meeting keeps the book button, between copy and delete, and its panel shows the saved memo (`design:tools/detail/meeting-notes`). Opening it only reads. A chat model on this Mac finishes the memo by itself when a meeting ends, whether the panel is open, closed or was never opened. With a cloud model and a closed panel nothing is sent: a meeting without a memo offers メモを作成, a memo that stops early says so and offers 続きを作成, and a line above either button names the cloud model. A failure keeps the saved memo and offers 再試行. Writing goes on when the panel closes or another meeting opens. A meeting without speech says that there is nothing to write from. A meeting in which nothing was worth noting says so without a button, also when it is opened again, until more is recorded.
- The copy button in the panel header copies the memo and the current topic as plain text. The panel slides in over 240 ms with the transcript narrowing and the recording dock fixed; in a window too narrow for both, the same button swaps them.
- A question asked in the panel is a chat about the meeting as it is then, and one round button continues the same conversation in Chat with the meeting still attached.

## Chat

- A chat page in the Tools window uses the selected text model and supports attaching files or completed meeting transcripts. It streams replies with Markdown, code and tables.
- A meeting that is still recording can be attached too, and it stays linked for follow-ups: each message carries what was said up to then, with the time of each utterance so an answer can name them. While any recording is active or paused, the toolbar offers a capsule 書き起こしに戻る that opens the recording without stopping it, whichever conversation is open.
- When the chat uses a separate local model, the conversation stays on the Mac. The README documents the chat as shipped (`README.md`, `Chat and Local API`).

## Local API

- An opt-in HTTP service listens only on the loopback address and exposes OpenAI-compatible chat and transcription endpoints for other apps on the Mac.
- The Local API page shows an endpoint and connection token and requires the user to enable it explicitly. It is implemented under `crates/dito-core/src/local_api` and is traced to `design:tools/local-api`.

## Agents

- An AI agent on this Mac, such as Claude Code or Codex, can use Dito over MCP or with the `dito` command. Everything is off by default: the user turns on agent access, and then each of the five rights (read history and meetings, add to the wordbook, change settings and prompts, record meetings, use the models).
- The Agents page also installs, repairs and removes the `dito` command (the link `~/.local/bin/dito`), gives the commands that connect Claude Code, Codex and the Skill, and lists the last 50 accesses until Dito quits. It is implemented under `crates/dito-core/src/agents` and `crates/dito-app/src/tools/agents` and is traced to `design:tools/agents`.

## HUD

- A small capsule above the Dock, or following the pointer. It never takes focus and stays above app windows. Only a command window with a text field takes the keyboard, and gives it back when it closes.
- States: listening (with a live waveform), transcribing, polishing, inserted, copied, inserted or copied without polishing because it failed (the same capsule with the label 原文のまま or 原文コピー済み), and errors (authentication, no speech, microphone, network, other).
- Errors explain the reason and offer Retry or Open Settings; they close after 3 seconds, and hovering keeps them open.
- Hovering shows the speech language selector, button tooltips and the Stop button.
- Its appearance (system, light or dark; dark by default) is set separately from the settings window.
- When an AI agent asks for a change that needs the user's consent, a card above the place of the capsule names the agent, the old and new values and where content would go. Only the mouse answers it, the app in front keeps the keyboard, and after 45 seconds without an answer nothing changes (`design:hud/agent-confirm`). For a prompt the card shows the changed lines. The Prompts page then says エージェントが変更しました, with 元に戻す for the user's own text and × to keep the change (`design:settings/prompts/agent-change`).
- An AI agent with the right 会議の録音 can ask for a meeting to be recorded. The card names the sources, the speech model and where audio and text would go, and nothing is recorded before the click on 録音を開始 (`design:hud/agent-confirm/recording`). An agent can stop only a recording that an agent asked for; 録音を停止しました then says for 4 seconds which one did it (`design:hud/agent-confirm/recording-result`).

## Settings

| Page | What it does |
| --- | --- |
| 一般 (General) | Dictation and Command each have a primary shortcut and an optional second shortcut, with a button to restore the default Command shortcut. Also includes record mode, music mute, polish, text near the cursor (cloud text model only), insert method, microphone (automatic or fixed), speech language, HUD appearance and position, launch at login, display language, appearance, the Tools window shortcut, and restart onboarding |
| モデル (Models) | Three tabs: 音声認識, テキスト and 発話検出 (the Silero VAD used by transcription, local only and active once downloaded). Local models (download, pause, resume, verify, delete, switch with 使用する, move the folder), with request parameters per local text model; cloud configurations for speech and for polishing, shown as a scrolling row of tiles that can be added from a template (FunASR, Qwen ASR, OpenRouter for speech; Azure OpenAI, Amazon Bedrock, OpenAI-compatible for polishing), duplicated, renamed, reordered by dragging and deleted; cloud speech edits the full request in the inline JSON editor with valid-draft autosave, native undo and redo, and a single documentation help dialog with four scrollable reference cards; cloud polishing has request parameters (temperature, top-p, max tokens, reasoning effort, extra JSON); connection tests |
| 単語帳 (Wordbook) | Words passed to speech recognition as hotwords, optionally also to polishing, and written as the term wherever a transcript spells it as it sounds or says one of the spoken forms entered for it (comma-separated, optionally scoped to Japanese, English or Chinese), beside the automatic one for a word with a digit, a symbol or mixed case; a word is edited in a dialog, search matches a term or a spoken form; import, export and confirmed bulk deletion; a banner when an action fails; finding words in pasted text or in a Markdown, plain text, Word or PowerPoint file with the text model, or in the reply of another AI that was given a copied prompt and files Dito cannot read (PDF, images), then choosing which to add; words the user corrected in a dictation just inserted, read back once on this Mac, are suggested in a list above the words, each to add with what was heard or to remove until Dito quits, with a dot on the page's sidebar entry and a switch that is on by default (`design:settings/wordbook/suggestions`) |
| プロンプト (Prompts) | Shared rules and app writing styles per language, installed-app icons, add or remove an app style, copy settings to another app, optional style examples and a safe preview. `design:settings/prompts`: taller editors, grouped undo and redo, draft autosave, scoped reset confirmation and plain-text before and after panes |
| 履歴 (History) | Search and filter by period, text or app; entries from configured apps carry the app name and the rest read as Other; each entry shows the polished text and the original; transcribe again, polish again, copy, play audio, delete; a dictation whose polishing failed says so under its text, with the reason when it is a known one, and offers 再整形 in the row; polishing again without success keeps the previous text and shows the new reason until the next attempt or until Settings closes |
| 統計 (Stats) | Time saved first, then characters, recordings and speaking speed; characters per day as a week of tiles, a month calendar or a heatmap since first use, following the period, top apps and languages |
| ステータス (Status) | Whether dictation works right now: a verdict, then shortcut, microphone, speech recognition, polishing and insertion in order, each with what it uses or how long it takes, and the reason and one fix when it fails; the システムオーディオ録音 permission for transcription is listed too but never blocks dictation |
| Dito について (About) | The app icon, wordmark, tagline and installed version with its channel; the update checks and preferences; the license and source code links; the contributors, with avatars from GitHub and initials while offline (`design:settings/about`) |

The sidebar groups pages under 設定 (Settings) and 利用状況 (Activity). It shows a health dot (green when ready, red with the reason when a local model is stopped) and collapses to a rail in narrow windows.

In General, Dictation and Command each accept a primary shortcut and an optional second shortcut (`design:settings/general/multiple-shortcuts`). The add button opens capture immediately. Escape or the remove button cancels capture of an empty second field. A second shortcut already in use shows a three-second warning and keeps the previous setting. The remove button clears a saved second shortcut.

The Wordbook can find candidate terms in pasted text or in a Markdown, plain text, Word or PowerPoint file, and can generate a prompt for pasting into another AI that received a PDF or image Dito cannot read. It uses the selected text model and lets the user choose which candidates to add (`README.md`, `Wordbook`; `crates/dito-app/src/services/find_words.rs`).

## Models

- Local speech recognition: Qwen3-ASR 1.7B (default, most accurate) and 0.6B, both with hotwords; SenseVoice Small (fastest); Nemotron 3.5 Transcribe 30B-A4B (Apple silicon only). Optional downloads to compare: Confucius4-R2T2, Fun-ASR-MLT-Nano-2512, whisper-large-v3 and whisper-large-v3-turbo (all with hotwords), and Haas-ja v1.0.
- Local text processing: Qwen3.5 Instruct 2B, 4B, 9B (default), Qwen3.8 27B, and Ternary Bonsai 2.5 27B (Apple silicon only).
- Each local model lists from small to large and carries labels for its parameter count, quantization, language (speech models) and download size. Hovering a label explains it in everyday words (`design:settings/local-models/labels`).
- 聞き比べる compares speech models on the user's own voice: the user picks up to five from downloaded local models and saved cloud configurations, each round records once and every chosen model transcribes it with its name hidden, the user marks results 良い or いまいち for as many rounds as they like, and ending shows a personal ranking with 使用する on the winner (`design:settings/compare-models`).
- Nothing downloads until the user asks; downloads resume and are verified. Models in use start at launch.

## Menu Bar

A waveform icon showing the engine status and today's character count, with shortcuts to the Tools window, History, Wordbook, Status, Settings and Quit. When a newer release is available, a conditional item appears above Settings (`design:hud/menu-bar/update-available`) and opens the standalone updater window without adding a badge dot to the menu bar icon. It never changes settings.

While a meeting is recorded, whoever started it, the icon becomes a ring with a dot and the time runs beside it; while the recording is paused, the ring holds two bars and the time stands still (`design:hud/menu-bar/meeting-recording`). A group at the top of the menu then says the same and opens the meeting in the Tools window, pauses or resumes the recording, or stops it at once. The stopped meeting is saved and can be continued. A dictation does not change the mark.

## Updates

- Dito checks the release manifest on GitHub Pages silently at launch when auto-check is enabled, without opening any window or sending usage data. Preferences (auto-check on launch and the update channel: Stable, Beta or Alpha, each also taking every more stable channel, never downgrading) and manual checks live on the Dito について page under アップデート (`design:settings/about`), its only home.
- While an update is available, a 6 pt gold indicator appears on Dito について in both the expanded sidebar and the collapsed rail (`design:settings/sidebar/update-indicator`), leaving the brand health dot strictly for engine health.
- Installing runs in a standalone signed helper window (`Contents/Helpers/Dito Updater.app`, `design:settings/updater`) copied outside the app bundle so it stays visible while Dito quits, replaces the bundle atomically with rollback on failure, and relaunches. Every downloaded disk image is verified by SHA-256, Developer ID code signature, Team ID and Gatekeeper assessment before installation, and restarting is blocked while dictation or meeting transcription is active.

## Dock

- **Dock icon (General, off by default).** Off, Dito runs from the menu bar alone and has no Dock tile. While a window is open the tile comes back, so the window can be found with the Dock and Cmd-Tab, and it leaves again when the last window closes.
- **Dock menu.** Right-clicking the tile lists ツールを開く, then Settings and the History, Wordbook and Status rows of the menu bar menu, with no status line. It only opens windows and pages.
- **Reopen.** Clicking the tile, or opening Dito again from Finder or Spotlight, while it runs with no window opens Settings on General.

## Onboarding

Shown on first launch and restartable from General, in seven steps: welcome, permissions (Microphone and Accessibility, plus System Audio Recording for transcription, which never blocks continuing), how to use (with a looping demo), recording shortcut, engine choice (local or provider), preparing the models or the connection, and trying a dictation. Steps slide forward and back; with Reduce Motion they cross-fade.

The first-run onboarding can play an intro film over the welcome page. The film is skippable and does not move to the welcome page until it finishes or is skipped; its design and assets are traced to `22.10 Intro Film` (`design:onboarding`, `crates/dito-app/src/onboarding/intro.rs`).

Local setup offers three model pairs (`design:onboarding`): Ultra fast uses SenseVoice Small and Qwen3.5-2B-Instruct; Balanced uses Qwen3-ASR-1.7B and Qwen3.5-9B-Instruct; High quality uses Qwen3-ASR-1.7B and Qwen3.8-27B. A new installation selects Balanced. Nothing downloads until requested. Once both models are downloaded, Continue starts the selected pair before the dictation trial. Existing saved model choices stay unchanged.

Cloud setup connects speech recognition first, then a text model on a second page of the same step (`design:onboarding/cloud/text-model`). When the speech service also runs text models with the same key (FunASR, Qwen ASR, OpenRouter, or an edited request sent to `/chat/completions` with the key as Bearer), its address and key are filled in, on the same host, so a region keeps its own address. Any other service fills in nothing, and a text configuration that has an address is never filled over. Continue needs a successful test, makes the tested model the text model in use and turns polishing on; Skip turns polishing off and keeps what was typed only in a configuration that had no address. The cloud route itself is saved by these two buttons, so leaving before that keeps the speech source, text source and polishing as they were, and going back to Local in the same window puts polishing back. Local is saved at the engine step; continuing there with Cloud again in the same window undoes that. Voice commands still need a local text model, which the page says and does not download.

## Behavior Details

Design decisions that aren't visible in a single screen. Timings and sizes themselves live in `dito.figcraft`.

- **Recording limit.** Recordings stop at 5 minutes and are processed, never discarded. The countdown appears at 4:00, in its own reserved space so the HUD never moves, and turns amber for the last 10 seconds.
- **Music mute.** Other audio is muted only while the microphone is live, and only if something is playing and the output isn't already muted. When recording stops, the previous state is restored, not simply unmuted.
- **Automatic microphone.** Automatic picking opens only wired devices (built-in, USB, Thunderbolt and similar). Opening a Bluetooth headset drops it to its low-quality call profile, and opening an iPhone wakes it as a Continuity microphone, so those are chosen by hand. This holds even when macOS makes one of them the default input; with no allowed device connected, recording does not start and the microphone error shows.
- **HUD size.** The capsule is 105 × 33 pt (72 pt wide in hold mode while listening), drawn at 1× in whole points, with opaque surfaces and one soft shadow.
- **HUD screen.** The HUD opens on the screen under the pointer and changes screens with it, in both position modes. Centered moves when the pointer enters another screen; while a mouse button is held, it waits for the release.
- **Outcome timing.** The HUD hides when its outcome animation ends: about 1.1 s after Inserted and 1.9 s after Copied. Errors stay 3 s, and hovering keeps them open.

- **Silent launch.** Starting Dito, at login or by hand, means the user wants to dictate, not to configure. No window opens, the app never takes focus, and the menu bar icon is the sign that it runs. Four things may open a window by themselves: Onboarding on first run, Settings when a permission is missing, because dictation cannot work without it (General when Accessibility is missing, where the banner explains it; Status when only the Microphone is denied), the startup failure window when the settings or data cannot be read, which shows the file and the reason and can restore default settings, and, once after an in-app update, Settings on About to confirm the new version. Otherwise Settings open on request: menu bar, Dock menu, Dock click, or opening the app again while it runs.

## Known Gaps

- The display language follows the system by default; the goal is Japanese by default with English, 简体中文, 繁體中文, 한국어, Монгол, and Français selectable.
