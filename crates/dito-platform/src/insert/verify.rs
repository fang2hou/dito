use std::time::{Duration, Instant};

use dito_core::insert::{CaretWatch, Outcome, StepKind, VERIFY_POLL_MS, Verdict, Watch, look_outcome};

use super::ax::AxElement;
use super::focus::{FocusTarget, read_focus};

const VERIFY_POLL: Duration = Duration::from_millis(VERIFY_POLL_MS);
/// How long a field may take to show new text. Terminals serve their accessibility text from a
/// cache (Ghostty keeps it for 500 ms after a read), so an earlier look still shows the old text.
const CONTENT_SETTLE: Duration = Duration::from_millis(600);
const CONTENT_TAIL_UNITS: usize = 2048;

/// What a field held at one moment: its length and the end of its text. Enough to tell that
/// something changed without copying a whole document or terminal scrollback.
pub(super) struct ContentMark {
    length: usize,
    tail: Option<String>,
    read_at: Instant,
}

impl ContentMark {
    pub(super) fn read(element: &AxElement) -> Option<Self> {
        let length = element.count("AXNumberOfCharacters")?;
        let tail_length = length.min(CONTENT_TAIL_UNITS);
        let tail = element.text_for_range(length - tail_length, tail_length);
        Some(Self { length, tail, read_at: Instant::now() })
    }

    fn differs_from(&self, earlier: &Self) -> bool {
        self.length != earlier.length || self.tail != earlier.tail
    }
}

/// Polls until the field differs from `mark`, giving up once the mark is old enough that a fresh
/// read must have shown the insert.
fn content_changed_since(element: &AxElement, mark: &ContentMark, polls: &mut usize) -> bool {
    let deadline = mark.read_at + CONTENT_SETTLE;
    loop {
        let settled = Instant::now() >= deadline;
        *polls += 1;
        if ContentMark::read(element).is_some_and(|now| now.differs_from(mark)) {
            return true;
        }
        if settled {
            return false;
        }
        std::thread::sleep(VERIFY_POLL);
    }
}

/// Returns the verdict and the last selection location seen (the next baseline). Only a caret that settled short with
/// the landed part confirmed in the field refutes ([`look_outcome`]); anything else is `Unknown`.
///
/// Editors rewrite text as it arrives (smart quotes, `...` to `…`, markdown spacing), so the cursor can move by fewer
/// units than posted even though everything landed. When the cursor verdict is a refute, the field's content gets a
/// second look before declaring failure.
///
/// Terminals (Ghostty and friends) report a selection that stays at 0 whatever is typed. A cursor
/// that did not move is therefore no proof that nothing landed: when the field changed since
/// `content` was read, the cursor cannot be trusted and the result is unverifiable, not a failure.
pub(super) fn verify(
    target: &FocusTarget,
    kind: StepKind,
    expected: usize,
    before: Option<usize>,
    content: Option<&ContentMark>,
    text: &str,
) -> (Outcome, Option<usize>) {
    let started = Instant::now();
    let mut polls = 0;
    let result = verify_counting(target, kind, expected, before, content, text, &mut polls);
    let verify_ms = started.elapsed().as_millis() as u64;
    dito_core::trace_log!(
        expected,
        base = ?before,
        caret = ?result.1,
        polls,
        verify_ms,
        outcome = ?result.0,
        "insert: verification finished"
    );
    if matches!(result.0, Outcome::Refuted { .. }) {
        tracing::warn!(
            "insert: caret settled short; base {before:?}, caret {:?}, expected {expected} units, {polls} polls, \
             verify_ms {verify_ms}",
            result.1
        );
    }
    result
}

/// [`verify`], counting every read of the cursor or the content in `polls`.
fn verify_counting(
    target: &FocusTarget,
    kind: StepKind,
    expected: usize,
    before: Option<usize>,
    content: Option<&ContentMark>,
    text: &str,
    polls: &mut usize,
) -> (Outcome, Option<usize>) {
    // Without a baseline the delta can never be observed, so the verdict is Unknown whatever
    // happens (key-window targets, secure fields); the poll loop would only add latency.
    let Some(base) = before else { return (Outcome::Unknown, None) };
    if is_xterm_input(&target.element) {
        tracing::info!("insert: the focus is a terminal's input proxy, which never shows what arrives; not verifiable");
        return (Outcome::Unknown, None);
    }
    let mut watch = CaretWatch::new(base, expected, kind);
    let deadline = Instant::now() + watch.deadline();
    loop {
        std::thread::sleep(VERIFY_POLL);
        *polls += 1;
        let cur = match read_focus() {
            Some(focused) if target.same_identity(&focused) => focused.cursor,
            Some(_) => {
                tracing::warn!("insert: focus left the field during verification; not retrying");
                return (Outcome::Unknown, watch.last());
            }
            None => None,
        };
        match watch.observe(cur) {
            Watch::Keep if Instant::now() >= deadline => {
                watch.expire();
                break;
            }
            Watch::Keep => {}
            Watch::Confirmed => return (Outcome::Confirmed, watch.last()),
            Watch::Settled => break,
        }
    }
    let last = watch.last();
    let verdict = watch.verdict();
    let Verdict::Short { inserted } = verdict else {
        if !matches!(verdict, Verdict::Confirmed) {
            tracing::warn!(
                "insert: caret {verdict:?} at the end of the look (base {base}, caret {last:?}); not retrying"
            );
        }
        return (look_outcome(verdict, false), last);
    };
    let caret = base + inserted;
    let confirmed = if inserted == 0 {
        let changed = content.is_some_and(|mark| content_changed_since(&target.element, mark, polls));
        if changed {
            tracing::info!(
                "insert: the field changed but its cursor never moves; the cursor cannot verify this target"
            );
        }
        !changed
    } else {
        let before_caret = text_before(&target.element, caret, expected);
        if landed_by_content(before_caret.as_deref(), text) {
            tracing::info!("insert: cursor disagrees but the text is before the caret; counting it as confirmed");
            return (Outcome::Confirmed, last);
        }
        let landed: Vec<u16> = text.encode_utf16().take(inserted).collect();
        let confirmed = landed_by_content(before_caret.as_deref(), &String::from_utf16_lossy(&landed));
        if !confirmed {
            tracing::warn!(
                "insert: caret settled {inserted} units in, but the field does not show that part before it; \
                 not retrying"
            );
        }
        confirmed
    };
    (look_outcome(verdict, confirmed), last)
}

/// Up to twice the attempted length (plus a little) of the field's text ending at `caret`.
fn text_before(element: &AxElement, caret: usize, expected: usize) -> Option<String> {
    let length = expected.saturating_mul(2).saturating_add(8).min(caret);
    element.text_for_range(caret - length, length).or_else(|| {
        let value = element.string("AXValue")?;
        prefix_at_utf16(&value, caret).map(str::to_owned)
    })
}

/// xterm.js (Orca, VS Code, Hyper and other Electron terminals) takes keys and pastes in a hidden textarea that it
/// empties as it forwards them to the shell, so its caret and content stay as they were whatever lands.
pub(super) fn is_xterm_input(element: &AxElement) -> bool {
    let classes = element.strings("AXDOMClassList");
    let label = element.string("AXDescription").or_else(|| element.string("AXTitle"));
    is_xterm_input_proxy(&classes, label.as_deref())
}

fn is_xterm_input_proxy(classes: &[String], label: Option<&str>) -> bool {
    classes.iter().any(|class| class.starts_with("xterm-helper"))
        || label.is_some_and(|label| label.eq_ignore_ascii_case("Terminal input"))
}

fn prefix_at_utf16(value: &str, caret: usize) -> Option<&str> {
    let mut offset = 0;
    for (index, ch) in value.char_indices() {
        if offset >= caret {
            return (offset == caret).then(|| &value[..index]);
        }
        offset += ch.len_utf16();
    }
    (offset == caret).then_some(value)
}

/// Comparison fold for content verification: editors rewrite punctuation and whitespace as text
/// arrives, so only the word characters (letters, digits, CJK) carry reliable evidence.
fn fold_content(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Proof the insertion landed even when the cursor moved less than expected. Short texts carry too little evidence and
/// stay with the cursor verdict.
fn landed_by_content(value: Option<&str>, text: &str) -> bool {
    let Some(value) = value else { return false };
    let needle = fold_content(text);
    needle.chars().count() >= 4 && fold_content(value).ends_with(&needle)
}

#[cfg(test)]
mod tests {
    use super::{is_xterm_input_proxy, landed_by_content, prefix_at_utf16};

    #[test]
    fn the_xterm_input_proxy_is_recognized_by_class_or_label() {
        let helper = ["xterm-helper-textarea".to_string()];
        assert!(is_xterm_input_proxy(&helper, None));
        assert!(is_xterm_input_proxy(&[], Some("Terminal input")));
        assert!(!is_xterm_input_proxy(&["notes".to_string()], Some("Message")));
        assert!(!is_xterm_input_proxy(&[], None));
    }

    #[test]
    fn verification_uses_the_caret_in_the_middle_of_the_field() {
        let value = "🙂你好 世界 untouched suffix";
        assert!(landed_by_content(prefix_at_utf16(value, 7), "你好世界"));
        assert!(prefix_at_utf16(value, 1).is_none());
    }

    #[test]
    fn content_check_accepts_rewritten_punctuation() {
        // Feishu-style rewrites: smart quotes, ellipsis collapse, spacing around CJK.
        let value = "他说“你好”…世界, 你好 世界abc";
        assert!(landed_by_content(Some(value), "他说\"你好\"...世界, 你好 世界abc"));
        assert!(landed_by_content(Some(value), "你好 世界abc"));
    }

    #[test]
    fn content_check_rejects_missing_tail_absent_value_and_short_text() {
        assert!(!landed_by_content(Some("他说你好世界"), "你好世界再见"));
        assert!(!landed_by_content(None, "你好世界很长"));
        assert!(!landed_by_content(Some("嗯abc"), "嗯?"));
        assert!(!landed_by_content(Some("abc"), "abc"));
    }
}
