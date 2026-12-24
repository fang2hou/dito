# ADR-0003: Never lose what the user said

- **Status**: accepted
- **Date**: 2026-11-05

## Context

A dictation is effort the user can't repeat exactly. Every failure mode (polish errors, no text field, time limits, cancelled recordings) is a chance to throw it away.

## Decision

Once speech is transcribed, it reaches the user one way or another.

- A polish failure inserts the transcript and records the error in History. The HUD and the History row say that the text is the original; the row gives a known reason in the user's language and never the provider's own words, which can quote the dictation or carry a key.
- A polish attempt that fails safely before a response, cannot use a local engine, or returns objectively broken scaffold output is retried once with the same transcript and prompt. The retry stays inside the pipeline before delivery, and if it also fails, the original transcript and final error are delivered exactly as for a single failure.
- A meeting utterance whose recognition fails, for any reason but silence, runs once more with the same samples, in its place in the order. The second recognition ends after 60 seconds, not counting the load of its model, which later speech waits for as well, and after an utterance failed twice the following ones get one attempt each until one succeeds, so an outage never holds up later speech for long. Meeting paragraphs share the retry and the output check of dictation polish; the retry uses the model the paragraph already has and never loads one (2026-12-23).
- With nowhere to type, the text goes to the clipboard and the HUD says Copied.
- The 5-minute limit finishes and processes the recording; it never discards it.
- Every result is kept in History with its audio; cancelled recordings that contain speech are kept as Cancelled; errors keep the clip so Retry can run it again.
- Only silent or very short clips are dropped. A clip under 120 ms is short. A clip is silent when its whole-clip RMS stays under 0.003 and its peak under 0.01, unless it holds a whisper: a peak of at least 0.0025 and at least 100 ms of contiguous 20 ms frames whose level, measured around each frame's mean, reaches 0.0012 and 3.5 times the clip's noise floor (the 20th percentile level of its frames that are not digital zeros; a clip of digital zeros only has no floor and stays silent). Steady fan or room hiss never rises above its own floor and a key click lasts a frame or two, so both stay silent (`AudioClip::is_effectively_silent`).
- A Bluetooth microphone in its call profile buffers the link, so a finished recording on one waits for 150 ms more audio, at most 200 ms, before its stream closes; a cancelled or abandoned recording (`Recorder::abort`) and every wired microphone stop at once. The exact digital zeros such a link opens with are trimmed to a 20 ms lead-in, never more than 1.5 s, and a recording of zeros only is kept whole (`crates/dito-audio/src/capture.rs`). The clip records the trimmed sample count (`AudioClip::lead_trimmed`), so an offset counted in the live recording buffer maps onto the trimmed clip (`AudioClip::live_to_trimmed_offset`) without losing speech.
- A microphone that goes away while the user speaks does not end the recording. The recorder opens the chosen one or, without it, the one automatic picking starts with (it does not compare how loud the others are again), goes on into the same buffer and shows the name of the new one; the words so far are kept, and only the moment in between is missing. While none opens, the level stays at 0 and the recorder keeps trying until the recording ends; the words so far are processed either way.
- A microphone that is open but delivers nothing counts as gone too: no audio callbacks for 1 s, or only samples that are exactly zero for 2 s, and 2 s for either before its first sound. This is read from the raw samples and never from their level, so a quiet voice does not trigger it. Exact zeros count only for the Mac's own microphone and an Apple Bluetooth headset. Any other one may have a mute switch that Core Audio does not report, and a virtual device is silent when nothing plays: the dictation stays with them rather than record the user with another microphone, in the first comparison of automatic picking too, so a broken USB microphone that sends only zeros is not replaced. A mute that Core Audio reports, or an input volume of 0, is respected on every microphone.
- A headset might send exact zeros in a pause, so one that still calls back is never closed for its zeros alone. The next microphone is opened beside it, and takes over with all it heard only if it still sounds 300 ms after its first sound while the first stayed at zero; if the first sounds again, or no other one does, the first goes on. Exactly one of them feeds the recording at a time, so no word is lost or doubled at the change. A microphone that is silent or refuses to open is skipped until none is left, and the new one is named only once it delivers sound (2026-12-24).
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

`crates/dito-core/src/pipeline.rs` (`run`), `crates/dito-core/src/controller/` (`MAX_RECORDING_DURATION` and the actor in `actor.rs`, the recognition while recording in `stream.rs`), `crates/dito-core/src/store/`, `crates/dito-core/src/audio.rs` (the silence gate), `crates/dito-core/src/transcription/recognizer.rs` (the meeting retry), `crates/dito-audio/src/capture.rs` (the Bluetooth tail and lead-in, the replaced microphone), `crates/dito-audio/src/delivery.rs` (when a microphone counts as dead), `crates/dito-audio/src/capture/keeper.rs` (the change to another one).
