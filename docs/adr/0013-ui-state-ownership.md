# ADR-0013: UI state belongs to its view and never blocks rendering

- **Status**: accepted
- **Date**: 2026-11-05

## Context

Global animation maps replayed old animations and leaked; synchronous queries in render froze the settings window. Both came from state with no clear owner.

## Decision

Each window, page and onboarding step owns its motion state (`MotionScope`, reached through weak handles and reset when the view leaves). Data for pages loads in the background into snapshots with request tickets; stale results are dropped and failures keep the last data. Nothing slow runs in render. A polling loop owned by one view is held as a `Task` in that view, so it ends with the view or when the view replaces it.

Five values kept per process or per thread are the only allowed exceptions to "no global or thread-local UI state". All of them live in `dito-ui`, and `dito_ui::init` sets up the ones a host supplies:

- The ambient `MotionScope` handle (`AMBIENT` in `scope.rs`) is thread-local, installed by `with_motion_scope` only for the duration of one render call and restored by a drop guard even on unwind, so it never outlives the render or leaks into another view's scope.
- Reduce Motion is a read-only process-wide function source (`motion.rs`), installed once by `init` and read only when a view renders; no view owns or caches a second copy.
- The typefaces (`UiFonts` in `typography.rs`) are one thread-local value for the whole app. The app's `set_ui_language` applies them at the start of a window's render so they follow the UI language; no view holds a different language, so there is no per-view state to confuse.
- The text system that measures labels (`TEXT_SYSTEM` and its budget `MEASURED` in `typography.rs`) is a thread-local cache. Dropping it costs only a new measurement.
- The frosted wordmark backdrops (`BACKDROPS` in `glass.rs`) are a thread-local cache with one image per window, which ends with its window.

Each window owns one shared hover-tooltip layer. Trigger leases belong to their element trees and retain weak handles to their view scopes. Rapid handoffs reuse the visible bubble, retargeting position and width from their current values and velocities. Text stays single-line, centered, and softly clipped at both horizontal edges. Scope resets, scroll, Escape, and removing a trigger dismiss stale tips. Transition frames request redraws only while moving or waiting to dismiss.

The tooltip layer retains only its last selected anchor through the exit fade, even when its trigger unmounts. That anchor can paint the outgoing bubble but cannot request a tooltip in a later frame. Scroll and Escape suppress a still-hovered trigger until it is left, and fade from the current opacity rather than discarding the visual. HUD hover disclosures likewise stay mounted through exit and keep their settled layout anchor; the non-activating panel's pointer poll owns the combined capsule, gap and Stop hover zone.

The dictation controller owns a rolling in-memory timing estimate. The HUD owns the displayed progress curve and retargets it from its current position and velocity when results arrive. Text delivery happens immediately, while the HUD waits for its final fill before showing the outcome.

The recording page owns the panel of the meeting notes: its slide, which meeting it shows, and the question field. The notes themselves belong to `MeetingNotes` in the app state, because writing them outlives the panel: it holds one run (a task and its handle) per meeting. While a meeting records, a run lives only as long as the panel is open, so closing it or leaving the transcript ends the work and cancels a request in flight; after the meeting it goes on without the panel until it is done or the transcript is deleted (2026-12-25). The page follows the run's published view through a watch channel and redraws on news; nothing slow runs in render, and the Chat page and the recording page never hold each other: a way back or a handed-over conversation goes through the Tools window as an event (2026-11-27).

## Alternatives Considered

### Global registries and inline queries

- Pros: Less code
- Cons: Replays, leaks and frozen UI
- Why not chosen: Replaced

## Consequences

New views follow the same pattern: own your state, load in the background, apply only current results.

A scope can name the view that draws all of its controls (`ScopeHandle::owned_by`). A hover change under it then notifies that view instead of refreshing the window. The settings shell and the History page name theirs, and the shell embeds the History page as a cached view, so a frame that only the sidebar asked for reuses the page instead of building it again. A cached page is drawn again only when it is notified, when its bounds or the text style it inherits change, or when the window refreshes (a click, a focus change, a resize). Everything it shows must therefore reach it as a notification: the History page's config observer covers the language and the appearance, its list snapshot and scroll handler cover data and scrolling, and its own hover, focus and animation frames notify it. While an assistive client is connected the page is drawn every frame, because a reused frame does not report the page's accessibility nodes. The window's tooltip layer counts an anchor as live only in a frame that rebuilt it, so while a tooltip of a cached page shows, every frame that reuses the page is followed by a full refresh.

The inline Cloud ASR editor keeps one draft per configuration, by configuration id, never by position: an editor entity with the request JSON and its native undo history, the key as typed, the validation state and the connection-test result. A draft starts the first time its configuration is shown, survives selecting, reordering and opening or closing documentation, and is dropped when the configuration is deleted. A revision-guarded 200 ms validation task per draft saves only valid drafts, into that draft's own configuration and never changing the selection; invalid edits retain the last valid saved configuration. Connection-test results are accepted only for the same draft revision and preferred language. The settings shell presents the editor-owned help overlay as the sole dialog. Its header and footer stay fixed while only the four-card documentation body scrolls.

The Prompt page owns grouped history per editor, language and application. Committed input updates drafts, idle tasks are revision guarded, and IME marked text is excluded. Toolbar and native editing actions use the same grouped history. Draft autosave waits for 3 s idle or an actual editor exit. An untouched editor cannot flush another editor's active draft. Autosave failures retain drafts and expose a retryable unsaved state; scoped resets require confirmation and remain undoable.

The Chat page owns the conversation on screen, its pending attachments and the reply being written. A reply runs as a runtime task that writes into a shared buffer and stores its own outcome, so it is saved even if the window goes away. The page reads the buffer on a 33 ms timer held by the view, which bounds redraws and Markdown parsing however fast an engine streams, and the timer ends with the reply or the view. Leaving a chat, deleting it or closing the window stops the reply, and it keeps the words it had as stopped. Sessions and messages load synchronously from the store in handlers, never in render.

## Pitfalls

Moves that look reasonable but go against this decision:

- Adding global or thread-local UI state.
- Calling the store or the network from render.
- Showing an empty list when a load fails.
- Showing state in a cached page that can change without notifying it (a global, another view's state).

## Review Triggers

GPUI provides element-owned animation state or async data primitives.

## Code

`crates/dito-ui/src/{scope,motion,typography,glass,init}.rs`, `crates/dito-app/src/settings/query_state.rs`, `crates/dito-app/src/settings/page_query.rs`, `crates/dito-app/src/services/`.
