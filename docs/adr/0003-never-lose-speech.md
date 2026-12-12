# ADR-0003: Never lose what the user said

- **Status**: accepted
- **Date**: 2026-11-05

## Context

A dictation is effort the user can't repeat exactly. Every failure mode (polish errors, no text field, time limits, cancelled recordings) is a chance to throw it away.

## Decision

Once speech is transcribed, it reaches the user one way or another.

- A polish failure inserts the transcript and records the error in History.
- A polish attempt that fails safely before a response, cannot use a local engine, or returns objectively broken scaffold output is retried once with the same transcript and prompt. The retry stays inside the pipeline before delivery, and if it also fails, the original transcript and final error are delivered exactly as for a single failure.
- With tiered polish, a failing second text model hands the dictation to the text model, which polishes as above; a stop ends the run without asking the text model.
- With nowhere to type, the text goes to the clipboard and the HUD says Copied.
- The 5-minute limit finishes and processes the recording; it never discards it.
- Every result is kept in History with its audio; cancelled recordings that contain speech are kept as Cancelled; errors keep the clip so Retry can run it again.
- Only silent or very short clips are dropped.
- A dictation recognized span by span while the user speaks is cut only at pauses, or at the quietest moment of a long stretch without one, and every span is the raw recording between two cuts: never the voice detector's copy of the speech, which leaves out whispered and quiet words. The spans and the tail after them hold every sample once, and the tail goes to the engine however quiet it is. A span or tail the engine fails on sends the whole clip through recognition after all, and History and Retry always keep the whole clip.

## Alternatives Considered

### Fail the whole dictation on any error

- Pros: Simpler states
- Cons: Throws away good transcripts
- Why not chosen: Rejected

## Consequences

History and audio grow without a retention policy; storage management is a future product decision, not a reason to drop data silently.

## Pitfalls

Moves that look reasonable but go against this decision:

- Turning polish errors into pipeline failures.
- Discarding a recording at the time limit or on a delivery problem.
- Deleting audio automatically without a user-visible setting.
- Recognizing the samples a voice detector returns instead of the raw recording, or delivering spans recognized early when one of them failed.

## Review Triggers

Storage use becomes a problem for users; a retention setting is designed.

## Code

`crates/dito-core/src/pipeline.rs` (`run`), `crates/dito-core/src/voice_translate.rs` (`run`, which returns the transcript when the translation fails), `crates/dito-core/src/controller/` (`MAX_RECORDING_DURATION` and the actor in `actor.rs`, the recognition while recording in `stream.rs`), `crates/dito-core/src/store/`.
