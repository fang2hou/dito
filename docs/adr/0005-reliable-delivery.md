# ADR-0005: Reliable insertion beats simple insertion

- **Status**: accepted
- **Date**: 2026-11-05

## Context

Typing into other apps is the product's core promise and its least controllable part: focus moves after clicks, Chromium and Electron drop fast synthetic keys, editors rewrite text, GPU-rendered editors expose no accessibility text, and clipboard managers race the paste. A single type or paste call failed in all of these.

## Decision

Delivery is a verified, bounded flow: try the configured method, watch the cursor until it reaches the end of the text (`CaretWatch`), and type or paste the text at most once. Once any key event or paste has gone out, nothing is dispatched again, neither a suffix nor the whole text, and the method never switches: an insert that is not confirmed (focus or caret lost, a caret short of the end or behind the start, a field that does not show the text, a timeout, or a dispatch that failed partway) keeps whatever is in the field, and the full text goes to the clipboard with the clipboard notice. After a paste, the paste's own clipboard write is what stays (a Cmd+V already sent may still read it) and its restore is dropped; the insertion path's clipboard writes (the paste, its restore, the fallback copy, the selection copy's restore) and History's copy are ordered under one lock, never held while another app's pasteboard data is read, so an older restore never lands over a newer one of them, a paste whose clipboard read was overtaken by a newer write fails before it writes (so the other method types the text), and a selection copy that a Dito write overtook is dropped, before the app's Copy when it can be. Other Tools and Settings copies write through GPUI and are seen only as clipboard changes. The other method is tried only when the first failed before dispatching anything. Typing goes on only while the app that was in front before the target was looked for stays in front: a change while the target is being read, before the first key event or between two leaves the text on the clipboard, and the other method is not tried. Treat targets that can never be verified as success (no caret, the xterm.js input proxy, and a terminal whose caret never moves over a field that really changed), never a dispatch that failed partway; the same unmoved caret in any other app is not confirmed. Replacing a command's selection through `AXSelectedText` is a separate route: it types or pastes only when the element still reads back the old selection, since Chromium accepts that write and ignores it; restore the clipboard from a full snapshot only if nothing else wrote to it. The policy lives in `dito-core::insert`, the macOS mechanics in `dito-platform::insert`. Resolve focus through both the system and the focused application. Web editors may expose the editable ancestor of the focused node. Require focus evidence before selecting a descendant, and verify against the same accessibility element. Delivery accepts a deliverable element immediately when recording already observed the same identity, using the two reads as settle evidence. A key-window-only target still spends the 300 ms focus budget before acceptance; Chromium and lazy-tree waits retain their existing budgets.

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

### Continue only the missing suffix after a partial insert

- Pros: Completes the text without the user's help
- Cons: Needs to know exactly what landed. Chromium and Electron serve the caret and value from a cache that trails the renderer, so every rule for "this much landed" had a path that typed text twice (PR #252 went through four review rounds of such paths)
- Why not chosen: A visible partial insert with the text on the clipboard is recoverable; a duplication in someone else's document is not

## Consequences

Delivery is the most complex part of the app and should stay that way; new target quirks are handled inside the flow, not by bypassing it.

## Pitfalls

Moves that look reasonable but go against this decision:

- Simplifying delivery to one call, or dispatching the text again in any form (a suffix, the whole text, the other method) after something was dispatched.
- Treating an unverifiable result as a failure.
- Reading a caret that did not move as proof that nothing landed. Terminals such as Ghostty report the selection at 0 whatever is typed, so in a terminal a field that really changed under an unmoved caret is unverifiable, not failed. Outside terminals the same reading is a stale caret over a possibly partial insert, so it is not confirmed; a tail that could not be read is no change. Searching the field for the text is no substitute: scrollback matches old text, and short text gives too little evidence.
- Verifying xterm.js terminals (Orca, VS Code, Hyper) by caret or content. Their focused element is a hidden textarea that is emptied as keys are forwarded, so nothing ever changes: the attempt would read as not confirmed and the text be reported as only copied. The proxy is recognized by its `xterm-helper` DOM class or its "Terminal input" label and counts as unverifiable.
- Comparing a field's content sooner than 500 ms after reading it. Ghostty serves its accessibility text from a cache for that long.
- Reading a caret short of the end as a measure of what landed. Chromium and Electron serve accessibility from a cache the renderer updates later, so after a long insert the caret trails text that has already landed. It can only say "not confirmed yet": wait for it within a budget that grows with the typed chunks up to three seconds, then fall back to the clipboard.
- Putting the text on the key-up as well as the key-down. Chromium, AppKit and terminals insert only on the key-down, so the key-up string only adds a way to insert a chunk twice.
- Restoring the clipboard on a timer, as text only, over someone else's write or a newer Dito write, holding the write lock while another app's pasteboard data is read, or while a Cmd+V that was sent may still read it.
- Sending keys from the shared event source (a held right ⌘ turns them into shortcuts) or sending chunks faster than every 10 ms.
- Dropping the path for apps without accessibility text (Zed and other GPU-rendered editors).

## Review Triggers

A new class of target app fails, or macOS offers a supported text insertion API.

## Code

`crates/dito-core/src/insert.rs` (`Flow`, `CaretWatch`), `crates/dito-platform/src/insert/deliver.rs` (`deliver_text`).
