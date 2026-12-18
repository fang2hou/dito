# ADR-0005: Reliable insertion beats simple insertion

- **Status**: accepted
- **Date**: 2026-11-05

## Context

Typing into other apps is the product's core promise and its least controllable part: focus moves after clicks, Chromium and Electron drop fast synthetic keys, editors rewrite text, GPU-rendered editors expose no accessibility text, and clipboard managers race the paste. A single type or paste call failed in all of these.

## Decision

Delivery is a verified, bounded flow: try the configured method, check the cursor until it reaches the end of the text or stops moving (`CaretWatch`), look once more before acting on a shortfall, continue only what is missing, switch method once if nothing landed, and fall back to the clipboard last. Never retry text that already landed; treat unverifiable targets as success; restore the clipboard from a full snapshot only if nothing else wrote to it. The policy lives in `dito-core::insert`, the macOS mechanics in `dito-platform::insert`. Resolve focus through both the system and the focused application. Web editors may expose the editable ancestor of the focused node. Require focus evidence before selecting a descendant, and verify or retry against the same accessibility element. Delivery accepts a deliverable element immediately when recording already observed the same identity, using the two reads as settle evidence. A key-window-only target still spends the 300 ms focus budget before acceptance; Chromium and lazy-tree waits retain their existing budgets.

The retry invariant (`look_outcome` and `reconcile` in `dito-core::insert`): a continuation or a method switch starts only from a second look, taken right before the retry, whose caret settled short of the end, whose focus and caret were never lost, whose content confirms the part that landed (the attempted text up to the caret ends the field's text before it; for nothing landed, a readable field that did not change), and whose caret is not behind the first look's. Every other combination (a caret still moving, unreadable, lost, behind where the insert started or behind the first look, focus that moved, or progress seen without settling) is unverified and ends the delivery as inserted. A visible partial insert is acceptable; a duplication is not.

Dito's own windows use the app-side sink because their editors are not foreign accessibility targets. In `design:onboarding`, the focused Try It editor accepts the result through its ordinary selection replacement API, preserving undo history and existing text outside the selection. The sink claims the request before changing the editor and reports insertion only after that synchronous edit. Only this delivery completes the onboarding trial; clipboard fallback, unrelated history and manual typing do not. Tools and Settings retain their focused-field paste route.

## Alternatives Considered

### One type or paste call

- Pros: Simple
- Cons: Every failure listed above
- Why not chosen: Rejected

### Retry the whole text

- Pros: Simple
- Cons: Duplicates what landed
- Why not chosen: Rejected

## Consequences

Delivery is the most complex part of the app and should stay that way; new target quirks are handled inside the flow, not by bypassing it.

## Pitfalls

Moves that look reasonable but go against this decision:

- Simplifying delivery to one call, or retrying the full text after a partial insert.
- Treating an unverifiable result as a failure.
- Reading a caret that did not move as proof that nothing landed. Terminals such as Ghostty report the selection at 0 whatever is typed, so a field that changed under an unmoved caret is unverifiable, not failed. Searching the field for the text is no substitute: scrollback matches old text, and short text gives too little evidence.
- Verifying xterm.js terminals (Orca, VS Code, Hyper) by caret or content. Their focused element is a hidden textarea that is emptied as keys are forwarded, so nothing ever changes: the attempt reads as refuted, the second method runs on top of the first and the text is reported as only copied. The proxy is recognized by its `xterm-helper` DOM class or its "Terminal input" label and counts as unverifiable.
- Comparing a field's content sooner than 500 ms after reading it. Ghostty serves its accessibility text from a cache for that long.
- Reading a caret that is still moving, or any look short of the retry invariant, as a partial insert. Chromium and Electron serve accessibility from a cache the renderer updates later, so after a long insert the caret trails text that has already landed; continuing from it types the tail twice. Wait until the caret settles, with a budget that grows with the typed chunks up to three seconds, and never let a lost or unsettled look start a retry, not even one that saw progress.
- Putting the text on the key-up as well as the key-down. Chromium, AppKit and terminals insert only on the key-down, so the key-up string only adds a way to insert a chunk twice.
- Restoring the clipboard on a timer, as text only, or over someone else's write.
- Sending keys from the shared event source (a held right ⌘ turns them into shortcuts) or sending chunks faster than every 10 ms.
- Dropping the path for apps without accessibility text (Zed and other GPU-rendered editors).

## Review Triggers

A new class of target app fails, or macOS offers a supported text insertion API.

## Code

`crates/dito-core/src/insert.rs` (`Flow`, `CaretWatch`, `look_outcome`, `reconcile`), `crates/dito-platform/src/insert/deliver.rs` (`deliver_text`).
