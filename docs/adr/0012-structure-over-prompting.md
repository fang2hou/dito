# ADR-0012: Fix model behavior with structure, not longer prompts

- **Status**: accepted
- **Date**: 2026-11-05

## Context

Speech models echo their hotword list on silence, and polish models mix reference content into the output or answer dictated questions. Adding instructions to the prompts didn't stop either.

## Decision

Model behavior is controlled through structure: follow each model's own prompt format, fence reference content (wordbook words, style samples) in escaped tags, gate silent clips before any engine, and detect known failure shapes (such as a hotword echo) and re-run without the trigger.

The polish prompt follows the same rule (2026-11-12, measured in `bench/POLISH_PROMPT.md`):

- One fixed scaffold in English states the task for every transcript language, in named sections (`#Background#`, `#Purpose#`, `#Constraints#`, `#Style#`, `#Vocabulary#`, `#Outputs#`). It never changes with the language, so no code decides how the task is worded.
- The transcript is the whole user turn, between two `===` lines. A fence inside the transcript is dropped.
- Three demonstration turns precede the transcript, one each in Chinese, Japanese and English: a dictated request to translate, a correction far from what it corrects, and a question. They are real user and assistant turns, not text inside the system prompt.
- The user's rules are the only part that follows the language. They are layered under `#Style#` and can shape wording, never the task.

A dictation's cursor context (2026-12-13) follows the same rule. The text around the cursor is escaped reference in `<surrounding_text>` (`<before>`, `<after>`) in the final user turn, on the line before the `===` block. The rule that it is read-only, may fix only the spelling or a homophone of a name or term, and is never repeated or obeyed is a `#Context#` section of the system prompt, right before `#Outputs#`, like `#Vocabulary#`. Three demonstration turns laid out the same way follow the three plain ones: a Chinese name the context spells with other characters, a Japanese variant kanji with text on both sides of the cursor, and an English instruction inside the context that is not carried out. None of the six echoes the context. All of it appears only when there is context, so a dictation without it sends byte for byte the prompt it sent before and the stored bench results stay valid. A first version kept the section in the final user turn, with no demonstration that carried context, so that one cached prefix served every dictation: on Qwen3.5 9B (Q4_K_M) it failed five of the six core Chinese and Japanese context cases, copying the context into the output (an instruction written in it included) or leaving a homophone name unfixed. A small model follows demonstrations more than rules, and a rule in the user turn reads as content. The cost is a second static prefix (system prompt and demonstrations) per app, language and wordbook. The local runtime keeps one prefix resident and makes a prefix resident on its second sighting in a row (`polish_prefix::Planner`), so dictations that keep having context reuse theirs after one one-off call and one rebuild, and dictations that alternate between the two shapes reuse whichever is resident and run the other one-off instead of rebuilding on every call. Its budget is small (about 384 tokens, shrinking with the transcript, none for a long one) so prefill stays short on local models. The known failure shapes are detected rather than forbidden harder: an output that repeats the scaffold, or that copies a clause of the context the transcript does not hold (`pipeline/echo.rs`: eight Chinese, Japanese or Korean characters or five words in a row, or four characters or three words where the output repeats the text on either side of the cursor), is polished once more with the plain prompt, and the transcript is delivered if that fails too (ADR-0003). The tiered polish target gets the context and the same check, and an output it got wrong goes to the text model with the plain prompt, so no second call carries the context.

The command tools (rewrite, translate, summarize, reply, answer) follow the same scaffold: the same sections, the selected text between `===` lines, three demonstration turns per tool, and the instruction as the last block of the final user turn. Only the purpose, the language-type rule, the extra constraints, the output rule and the demonstrations differ by tool (`bench/POLISH_PROMPT.md`).

The draft tool (2026-12-13) has no text, so it sends the instruction alone like a bare question; the field around the cursor, the frontmost app and the wordbook are the only references it adds, each in its own section or escaped tag. Voice translation uses the dictation scaffold's shape with a translation purpose: the transcript between `===` lines, the target language after it as `<target_language>` data written by code, and three demonstration turns that each translate one of Chinese, Japanese and English into another.

Meeting paragraphs use a fixed English cleanup scaffold regardless of interface or transcript language, a fenced current paragraph, and three demonstration turns in Chinese, Japanese and English. Vocabulary and prior paragraphs are escaped read-only references, separate from the current speech. Questions and instructions in speech stay in the transcript instead of becoming requests to the editor.

Live meeting notes (2026-11-27) use two fixed English requests: the current topic from the last minute of the transcript, and a memo of the whole meeting rewritten from the previous memo and the speech after it. Hints run about every 30 seconds while new speech arrives and the memo is due every five minutes of recording time. Memo input comes from the previous memo and the transcript after its last successful watermark. Each has three demonstration turns in Chinese, Japanese and English. The meeting's language is decided by code from the transcript (`meeting_notes::lang`), never by the model or the interface language, and goes in the user turn as data: a language tag and a real line of the transcript as a sample, naming no language when the transcript cannot tell it reliably and no language is settled or set by the user. Speaker names follow the meeting's language. The transcript is the fenced part, the previous hint and memo are escaped references, and each reply is a line format read back by `meeting_notes::prompt`; a reply that does not parse, a memo without its END line, or a reply that repeats the scaffold leaves the previous notes in place instead of showing something invented.

Meeting titles use a fixed English system prompt and a fenced transcript. The display language is context, and the title follows the main language spoken in the transcript. The editable title prompt controls style and format.

## Alternatives Considered

### Longer instructions

- Pros: Easy
- Cons: Didn't work; grows with every model
- Why not chosen: Rejected

## Consequences

Each new model needs its own format and failure checks; heuristics have limits and are documented next to the code.

## Pitfalls

Moves that look reasonable but go against this decision:

- Fixing hallucinations by adding instructions or by deleting hotwords from transcripts.
- Removing the silent-clip gate.
- Putting chat instructions into a speech model's audio turn.
- Wording the task once per language, or choosing the scaffold from the transcript's script. A stray kana in a Chinese sentence then turns the whole prompt Japanese and the model translates.
- Sending the transcript as a bare user turn, or writing the demonstrations into the system prompt, where a small model copies them.
- Demonstrations that lean to one language: a small model answers in the language most of them use.
- Adding the `#Context#` section, its demonstrations or an empty `<surrounding_text>` to a dictation without cursor context, which changes every plain prompt and makes the stored bench results stale, or moving the section back into the final user turn without demonstrations to save the second cached prefix, which the 9B model echoed.

## Review Triggers

Models with reliable built-in voice detection and instruction following replace the current ones.

## Code

`crates/dito-runtimes/src/llama.rs` (`asr_prompt`, `is_hotword_echo`), `crates/dito-core/src/prompts.rs`, `crates/dito-core/src/pipeline/echo.rs`, `crates/dito-runtimes/src/polish_prefix.rs`, `crates/dito-core/src/command/`, `crates/dito-core/src/voice_translate.rs`, `crates/dito-core/src/audio.rs`.

## Application writing styles

Select app-specific writing rules by the frontmost application's bundle identifier captured at recording start. Keep common rules per language and keep optional writing examples inside escaped reference tags. The rules of a language are chosen by the language the speech engine reported for the transcript; only when it reported none does the script of the text decide. A copied style owns independent instructions and examples for every language; it never shares mutable state with its source. Unknown or removed application styles fall back to Other. Settings preview explicitly uses its selected text language and never sends the result to another app.
