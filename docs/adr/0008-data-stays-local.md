# ADR-0008: User data and secrets stay on the Mac

- **Status**: accepted
- **Date**: 2026-11-05

## Context

Dictations contain whatever people say at work. The only acceptable place for audio and text to leave the Mac is the provider the user chose.

## Decision

- API keys live only in the macOS Keychain, never in config files, logs or copied text.
- History, wordbook, audio and models are stored locally.
- A command run is stored in History with the text it handled: the instruction, the selected or entered text, the result, the router's decision, the tool, the outcome, the time and engine of each step, and any error. It is local, like a dictation, and there is no audio for it.
- Nothing is sent anywhere except to the providers the user configured; there is no analytics or telemetry.
- Starting a local model download fetches a static URL manifest (`GET https://fang2hou.github.io/dito/models/v1.json`) so deployed builds can recover if an upstream model host moves files. The request runs only when the user initiates a download, carries no user data, tokens or telemetry, and falls back silently to the compiled-in URLs when offline or unavailable (2026-11-25).
- A model file hosted on `https://huggingface.co` is downloaded from there unless the user has set their own Hugging Face endpoint (`hf_endpoint` in `config.toml`, set on the Models page, an `https://` base URL, off by default). With one set, each such file is requested from it first, with the same path, then from Hugging Face if that fails, and an endpoint that failed is not asked again for the rest of that download. The endpoint operator then sees the request for the file (which model, the IP and the `User-Agent`) and nothing else: no user data, token or telemetry. Files hosted elsewhere, such as GitHub release assets, never go to it. It is the user's choice of host, so it is a configured destination, never a default. The compiled-in size and, where the catalog pins one, the SHA-256 are checked on its bytes as on any other source, and a file without a SHA-256 is never resumed from bytes another host sent (2026-12-18).
- The update check reads the static release manifest on GitHub Pages (`GET https://fang2hou.github.io/dito/releases/v1.json`, the newest published release of each channel, schema in [IMPLEMENTATION.md](../IMPLEMENTATION.md)) with no account, token or user data: only Dito's version in `User-Agent` and, after the first check, the cached `ETag` in `If-None-Match`, so an unchanged manifest costs a `304` and nothing else. The chosen update channel is applied on the Mac and never sent. The manifest and its ETag are cached in `updater_cache.json` in Dito's data directory, never in `config.toml`. Offline, a manifest of an unknown schema or any other failure ends the check silently until the next one. `general.auto_check_updates` (on by default) is the opt-out in Settings; with it off Dito checks only when the user asks. `DITO_UPDATE_FEED_URL` replaces the manifest URL, and an empty value disables every check, as `DITO_MODEL_MANIFEST_URL` does for the model manifest. The disk image it downloads is checked against the release's SHA-256, its code signature and Gatekeeper before it replaces the app (2026-12-16, manifest since 2026-12-17).
- The contributor list on the About page is a snapshot written before packaging by `scripts/contributors-snapshot.sh` (`mise run contributors:refresh`) and bundled with the app; the app never fetches it. Only the contributors' avatars are loaded at runtime, and only once the About page is shown: one `GET` per avatar to `https://avatars.githubusercontent.com/` (any other host, a redirect or a body over 1 MB is refused), with Dito's version in `User-Agent` and no cookie, token or user data. Closing Settings cancels the requests still in flight, and `--mock` sends none. Each avatar is decoded off the main thread to one still frame of at most 512 by 512 px and kept in memory for the page only, never written to disk. Offline, an error or an image that is larger or does not decode shows the contributor's initials instead, with no message and nothing in the default log (2026-12-18).
- While a recording runs, Dito opens the connection to the cloud speech and polish engines in use, so the requests after the recording start sooner. The request that opens it is `HEAD /` to the host of the configured endpoint. It carries no key, no audio and no text, it never follows a redirect to another host, and a press that turns out to be typing does not send it. From it the provider learns only that a recording started. The dictation would tell it the same a moment later, except for a recording that is cancelled or holds no speech, which the provider did not hear of before (2026-11-19). For a Bedrock engine the AWS SDK prepares and signs a Converse call, which is replaced before it is sent by `HEAD /` with no header and no body, so the signature and the model never leave the Mac; the AWS credentials are resolved as for the request that follows (2026-12-13).
- The word finder sends the text the user pasted and the text of the file they chose to the text model, and keeps neither: only the words the user then adds are stored. When that model is a cloud model, the dialog names it and the search starts only after the user confirms, each time it opens, that the text is sent there (2026-11-13). Its other AI source sends nothing: the user copies a prompt, gives it and their files to an AI of their choice themselves, and pastes the reply back.
- Chat conversations are stored locally with the files and meetings attached to them (their text is copied in when a message is sent). A conversation goes only to the text model in use, and message text appears in logs only in the `dito_trace` target.
- Live meeting notes, and the questions asked from their panel, go to the chat model in use, like any chat: on this Mac, or to the provider the user chose for a cloud chat model. Meeting paragraphs go to the text model in use for polishing, local or cloud. A question asked from the panel is an ordinary chat stored locally with the meeting's text copied in (2026-11-27). The memo of the notes and how far it reaches are stored locally with the meeting's transcript and deleted with it; the topic hints are held in memory only. A memo that cannot be saved or read is logged without its text (2026-12-13).
- After a meeting, its notes go to a cloud chat model only because the user is looking or asked. A panel that is open when the user ends the recording, and stays open, gets one last memo; one opened after that moment gets none from a cloud model. Otherwise nothing is sent until the user presses the button in the panel, which stands under a line naming the model; opening the notes of an ended meeting only reads what is saved. What the user agreed to is that one model, the one in use when the recording is ended or the one named at the press: when another cloud model is chosen while the notes are being written, the rest waits for another press. A model on this Mac finishes the notes by itself when a meeting ends, with the panel open or closed, and never hands them to the cloud (2026-12-25).
- A dictation with polish on reads the text around the cursor of the field it will be typed into, through Accessibility only, and gives a small part of it with the transcript to the polish model in use as reference, on the condition below for a cloud model. It is never read by copying (no clipboard, no keys), never from a password field, while secure keyboard entry is on or from a terminal, and it is not stored: the history row keeps only the transcript and the polished text. Default logs record nothing of it; only the opt-in `dito_trace` debug log records its length, and its text only inside the full polish prompt that log already holds (2026-12-13).
- Text near the cursor reaches a cloud text model only when the user turns on `general.cursor_text_to_cloud` (`design:settings/general/cursor-text`, off for new and existing configurations). It covers the text around a dictation's cursor and the text around a command's selection. Off, that text is not read for a cloud model and no request holds it: polish gets the transcript, a command gets the instruction and the selected or entered text. The configuration snapshot that picks the engine decides again when the request is built, so text read for a local model never follows a switch to a cloud one. A local text model gets it whatever the switch says. With any model it is never read in a terminal, in a password field or while secure keyboard entry is on (`may_read_surrounding`); before this a command skipped only password fields, so a local command in a terminal no longer gets the scrollback as reference. The selected text itself is read as before (2026-12-25).
- Text copied for AI help contains no keys or recordings.
- Wordbook suggestions learned from the user's corrections to an inserted dictation (`wordbook_learn`) live in memory only, bounded, and end with the app: no raw text, edit or suggestion is stored or logged, and a term reaches the wordbook only when the user adds it. The edited span is read back through Accessibility alone, never by copying or through the clipboard, and never from a password field, while secure input is on, or from a terminal (Herdr and Rex included); the anchor keeps positions and hashes, not the field's text. Nothing calls it until the design has the screen for the suggestions (2026-12-13).
- The Local API (off by default, bound to 127.0.0.1) is the one inbound path. It lends the models Dito is set to to apps on this Mac; a request that reaches a cloud model is forwarded with the stored key, which the client never sees, and a failure reaches the client as its kind only, never as provider details. Its access token is an owner-only `local_api.token` file in Dito's data directory, and a copied specification shows a placeholder instead of it. Builds without a Team ID are asked for the login Keychain password after every update when they read a Keychain item written by an older build. The token only guards a loopback service whose clients already keep the same token in their own configuration files (2026-11-20).
- Logs never hold keys or audio. Full prompts, instructions and texts appear only in the `dito_trace` debug log, which is off by default and recorded only when the user switches it on: with `RUST_LOG=dito_trace=debug`, or with the Detailed log switch in the Log view of the Status page. A panic is logged with its thread and its place in the code only, because its message can quote a text.
- The Log view shows the app's own log lines since launch from a bounded buffer in memory (the newest 1 000 lines). The buffer is never written to disk or sent anywhere, and it ends with the app. The Detailed log switch is not a saved setting: it is off at every launch and lives for the session, because the detailed log holds full texts. The copy button in the view puts the shown lines on the clipboard, and nothing else leaves the buffer.

## Alternatives Considered

### Keys in the config file

- Pros: Portable
- Cons: Leaks through copies, sync and bug reports
- Why not chosen: Rejected

### Usage telemetry

- Pros: Product insight
- Cons: Breaks the promise; needs consent design
- Why not chosen: Not adopted

## Consequences

Debugging relies on local logs the user chooses to share, or copies from the Log view. Any future sync or telemetry needs explicit consent design and a new ADR.

## Pitfalls

Moves that look reasonable but go against this decision:

- Adding key fields to the config.
- Logging full dictations, audio or keys at the default level, or anywhere other than the opt-in `dito_trace` target (never audio or keys, even there).
- Writing the Log view's buffer to disk, sending it anywhere, or saving the Detailed log switch in the config so that full texts are recorded at the next launch.
- Adding analytics, crash upload or sync without a consent design.
- Giving the request that opens a connection ahead of a dictation a key, a body or an API path, or sending it to a host the user did not configure.
- Defaulting the Hugging Face endpoint to a mirror, choosing one from the locale or the region, or sending model requests to a third-party host the user did not set.
- Fetching the contributor list at runtime, loading avatars from a host other than `avatars.githubusercontent.com`, before the About page is shown, or caching them on disk without revisiting this decision.
- Adding an install id, usage counts, settings or any other user data to the update check, or checking for updates while `auto_check_updates` is off without the user asking.
- Writing the notes of an ended meeting with a cloud model when its panel is opened, when the app starts or when the chat model changes.
- Storing learned wordbook suggestions or the text they came from, or reading a corrected span by copying it when Accessibility does not expose it.
- Reading the text around the cursor or a selection for a cloud text model while `cursor_text_to_cloud` is off, turning it on by default, or deciding it from another configuration snapshot than the one that picks the engine.
- Reading a dictation's cursor context by copying when Accessibility publishes no text, reading it from a terminal or a secure field, or storing it in the history row.

## Review Triggers

Multi-device sync or crash reporting is proposed.

## Code

`crates/dito-core/src/secrets.rs`, `crates/dito-core/src/provider/preconnect.rs` and `HeadRootOnly` in `crates/dito-core/src/provider/bedrock.rs` (the request that opens a connection ahead of a dictation), `crates/dito-core/src/local_api/` (the loopback service and its token), `crates/dito-platform/src/system/keychain.rs` (`KeychainSecrets`), `crates/dito-platform/src/insert/cursor_context.rs` (what a dictation reads around the cursor), `may_read_surrounding` in `crates/dito-platform/src/insert/terminals.rs` (the fields never read as reference), `Config::uses_surrounding_text` in `crates/dito-core/src/config/settings.rs` (whether the text model in use may get that text), `crates/dito-core/src/trace.rs` (the debug log target), `crates/dito-app/src/logbook.rs` (the in-memory buffer, the switch and the panic line), `crates/dito-core/src/store/` (what History keeps), `crates/dito-core/src/meeting_notes/` and `crates/dito-app/src/services/meeting_notes.rs` (the notes and their model source), `crates/dito-core/src/wordbook_learn.rs` and `crates/dito-platform/src/insert/post_edit.rs` (wordbook suggestions from corrections), `crates/dito-core/src/updater/client.rs` (the update check and its cache), `crates/dito-core/src/contributors.rs` and `crates/dito-app/src/settings/about/contributors.rs` (the contributor snapshot and its avatars).
