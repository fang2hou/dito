//! Reads back, through Accessibility only, the text Dito inserted once the user had a moment to correct it, for
//! `dito_core::wordbook_learn`. Nothing here is wired into dictation yet: the suggestions it feeds wait for their
//! screen in the design (ADR-0001).
//!
//! The anchor keeps no text of the field: only where the inserted span started and a hash of the few characters on
//! each side of it. Reading back finds those hashes again near where they were and returns what lies between them,
//! or nothing when the focus moved, the element changed, secure input came on, or the hashes no longer line up. It
//! never copies, never touches the clipboard, and never reads a password field, a terminal or a terminal's input.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;

use objc2_app_kit::NSRunningApplication;

use super::ax::AxElement;
use super::focus::{is_trusted, own_pid, read_focus};
use super::verify::is_xterm_input;
use crate::with_autorelease_pool;

/// Characters hashed on each side of the inserted span.
const CONTEXT_CHARS: usize = 16;
/// How far, in characters, the span may have moved by typing before it.
const SEARCH_SLACK: usize = 256;
/// How many characters an edit may add to the span beyond doubling it.
const MAX_GROWTH: usize = 64;
/// A field longer than this is a document, not a place a dictation is fixed in, and is never read.
const MAX_FIELD_UTF16: usize = 200_000;
const SECURE_TEXT_FIELD: &str = "AXSecureTextField";

/// Apps whose text is a shell's, which nothing learns from: Terminal, iTerm2, Ghostty, WezTerm, kitty, Alacritty,
/// Warp, Wave, Termius, Hyper, Tabby, Herdr and Rex. The xterm.js input of an editor's terminal is refused by its
/// element instead.
const TERMINAL_BUNDLE_IDS: &[&str] = &[
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "com.github.wez.wezterm",
    "net.kovidgoyal.kitty",
    "org.alacritty",
    "io.alacritty",
    "dev.warp.Warp",
    "dev.warp.Warp-Stable",
    "dev.warp.Warp-Preview",
    "dev.commandline.waveterm",
    "com.termius-dmg.mac",
    "com.termius.mac",
    "co.zeit.hyper",
    "org.tabby",
    "dev.herdr.app",
    "com.superlogical.rex",
];

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    safe fn IsSecureEventInputEnabled() -> u8;
}

/// Whether the app is a terminal emulator, whose text is never read for learning.
pub fn is_terminal_app(bundle_id: &str) -> bool {
    TERMINAL_BUNDLE_IDS.iter().any(|id| id.eq_ignore_ascii_case(bundle_id))
}

/// Where a dictation was inserted, to read it back after the user edits it. Holds no text of the field.
#[derive(Debug)]
pub struct InsertAnchor {
    pid: i32,
    bundle_id: String,
    element: AxElement,
    marks: SpanMarks,
}

impl InsertAnchor {
    pub fn pid(&self) -> i32 {
        self.pid
    }

    pub fn bundle_id(&self) -> &str {
        &self.bundle_id
    }
}

/// Marks the span just inserted, which must end at the caret of the focused field. `None` without Accessibility,
/// with secure input on, in a password field, a terminal or Dito itself, or when the text before the caret is not
/// `inserted` (the app rewrote it as it arrived).
pub fn capture_insert_anchor(inserted: &str) -> Option<InsertAnchor> {
    with_autorelease_pool(|| capture(inserted))
}

/// The text now where the anchored span was, as the user left it. `None` when the field cannot be read the same way
/// as at capture, or the span cannot be found again for sure.
pub fn read_edited_span(anchor: &InsertAnchor) -> Option<String> {
    with_autorelease_pool(|| read_span(anchor))
}

fn capture(inserted: &str) -> Option<InsertAnchor> {
    if inserted.is_empty() || !is_trusted() || secure_input_active() {
        return None;
    }
    let target = read_focus()?;
    if !target.editable || target.pid == own_pid() {
        return None;
    }
    let bundle_id = bundle_id_of(target.pid)?;
    if is_terminal_app(&bundle_id) || !is_readable(&target.element) {
        return None;
    }
    let (caret, selected) = target.element.selection()?.range()?;
    if selected != 0 {
        return None;
    }
    let value = read_value(&target.element)?;
    let marks = SpanMarks::capture(&value, caret, inserted)?;
    Some(InsertAnchor { pid: target.pid, bundle_id, element: target.element, marks })
}

fn read_span(anchor: &InsertAnchor) -> Option<String> {
    if !is_trusted() || secure_input_active() {
        return None;
    }
    let focused = read_focus()?;
    if focused.pid != anchor.pid || focused.element != anchor.element {
        return None;
    }
    if bundle_id_of(anchor.pid).as_deref() != Some(anchor.bundle_id.as_str()) || !is_readable(&anchor.element) {
        return None;
    }
    let value = read_value(&anchor.element)?;
    let span = anchor.marks.locate(&value)?;
    Some(value[span].to_owned())
}

fn secure_input_active() -> bool {
    IsSecureEventInputEnabled() != 0
}

fn bundle_id_of(pid: i32) -> Option<String> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    app.bundleIdentifier().map(|id| id.to_string()).filter(|id| !id.is_empty())
}

fn is_readable(element: &AxElement) -> bool {
    let secure = |name: &str| element.string(name).as_deref() == Some(SECURE_TEXT_FIELD);
    !secure("AXSubrole") && !secure("AXRole") && !is_xterm_input(element)
}

fn read_value(element: &AxElement) -> Option<String> {
    if element.count("AXNumberOfCharacters").is_some_and(|units| units > MAX_FIELD_UTF16) {
        return None;
    }
    element.string("AXValue").filter(|value| value.encode_utf16().count() <= MAX_FIELD_UTF16)
}

/// The inserted span by its start and length in characters and the hashes of the characters around it. A window
/// shorter than `CONTEXT_CHARS` means the span touched that end of the field: it still reaches to that end, so text
/// typed there joins it, within the growth bound.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SpanMarks {
    start: usize,
    len: usize,
    before: Window,
    after: Window,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Window {
    hash: u64,
    chars: usize,
}

impl Window {
    fn of(chars: &[char]) -> Self {
        let mut hasher = DefaultHasher::new();
        chars.hash(&mut hasher);
        Self { hash: hasher.finish(), chars: chars.len() }
    }

    fn reaches_edge(self) -> bool {
        self.chars < CONTEXT_CHARS
    }

    fn ends_at(self, chars: &[char], at: usize) -> bool {
        let fits = if self.reaches_edge() { at == self.chars } else { at >= self.chars };
        fits && Self::of(&chars[at - self.chars..at]) == self
    }

    fn starts_at(self, chars: &[char], at: usize) -> bool {
        let fits = if self.reaches_edge() { at + self.chars == chars.len() } else { at + self.chars <= chars.len() };
        fits && Self::of(&chars[at..at + self.chars]) == self
    }
}

impl SpanMarks {
    /// `caret` is the UTF-16 offset Accessibility reports, right after the inserted text.
    fn capture(value: &str, caret: usize, inserted: &str) -> Option<Self> {
        let chars: Vec<char> = value.chars().collect();
        let end = char_index_at_utf16(value, caret)?;
        let len = inserted.chars().count();
        let start = end.checked_sub(len)?;
        if len == 0 || !chars[start..end].iter().copied().eq(inserted.chars()) {
            return None;
        }
        let before = Window::of(&chars[start.saturating_sub(CONTEXT_CHARS)..start]);
        let after = Window::of(&chars[end..(end + CONTEXT_CHARS).min(chars.len())]);
        Some(Self { start, len, before, after })
    }

    /// The byte range in `value` between the two context windows, found nearest to where the span was. Two
    /// placements equally near are ambiguous and give `None`.
    fn locate(&self, value: &str) -> Option<Range<usize>> {
        let chars: Vec<char> = value.chars().collect();
        let lowest = self.start.saturating_sub(SEARCH_SLACK);
        let highest = (self.start + SEARCH_SLACK).min(chars.len());
        let start = nearest((lowest..=highest).filter(|&at| self.before.ends_at(&chars, at)), self.start)?;
        let longest = (start + self.len * 2 + MAX_GROWTH).min(chars.len());
        let end = nearest((start..=longest).filter(|&at| self.after.starts_at(&chars, at)), start + self.len)?;
        Some(byte_offset(value, start)..byte_offset(value, end))
    }
}

fn nearest(positions: impl Iterator<Item = usize>, target: usize) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    let mut tied = false;
    for at in positions {
        let distance = at.abs_diff(target);
        match best {
            Some((_, known)) if distance > known => {}
            Some((_, known)) if distance == known => tied = true,
            _ => {
                best = Some((at, distance));
                tied = false;
            }
        }
    }
    best.filter(|_| !tied).map(|(at, _)| at)
}

/// The character index at a UTF-16 offset; `None` inside a surrogate pair or past the end.
fn char_index_at_utf16(text: &str, offset: usize) -> Option<usize> {
    let mut units = 0;
    for (index, c) in text.chars().enumerate() {
        if units == offset {
            return Some(index);
        }
        if units > offset {
            return None;
        }
        units += c.len_utf16();
    }
    (units == offset).then(|| text.chars().count())
}

fn byte_offset(text: &str, char_index: usize) -> usize {
    text.char_indices().nth(char_index).map_or(text.len(), |(byte, _)| byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = "Notes for the weekly sync with the design team: ";
    const AFTER: &str = " Please check the draft before Friday and reply in the thread.";

    fn field(span: &str) -> String {
        format!("{BEFORE}{span}{AFTER}")
    }

    fn marks(value: &str, inserted: &str) -> SpanMarks {
        let caret = value.find(inserted).map(|at| value[..at + inserted.len()].encode_utf16().count()).unwrap();
        SpanMarks::capture(value, caret, inserted).unwrap()
    }

    fn located(marks: &SpanMarks, value: &str) -> Option<String> {
        marks.locate(value).map(|range| value[range].to_owned())
    }

    #[test]
    fn an_untouched_span_reads_back_as_inserted() {
        let inserted = "ディトで入力しました。";
        let marks = marks(&field(inserted), inserted);
        assert_eq!(located(&marks, &field(inserted)).as_deref(), Some(inserted));
    }

    #[test]
    fn a_fix_inside_the_span_is_read_back() {
        let inserted = "ディトで入力しました。";
        let marks = marks(&field(inserted), inserted);
        let edited = "Ditoで入力しました。";
        assert_eq!(located(&marks, &field(edited)).as_deref(), Some(edited));
    }

    #[test]
    fn a_span_moved_by_typing_before_or_after_it_is_found() {
        let inserted = "we use qwen for this";
        let marks = marks(&field(inserted), inserted);
        let shifted = format!("Agenda.\n{BEFORE}we use Qwen for this{AFTER} Thanks!");
        assert_eq!(located(&marks, &shifted).as_deref(), Some("we use Qwen for this"));
    }

    #[test]
    fn a_span_whose_context_changed_is_not_found() {
        let inserted = "we use qwen for this";
        let marks = marks(&field(inserted), inserted);
        let rewritten = format!("Completely different notes: we use Qwen for this{AFTER}");
        assert_eq!(located(&marks, &rewritten), None);
        assert_eq!(located(&marks, &format!("{BEFORE}we use Qwen for this. Something else now.")), None);
    }

    #[test]
    fn a_span_at_an_edge_of_the_field_reaches_to_that_edge() {
        let inserted = "Ditoを使う";
        let marks = marks(&format!("{BEFORE}{inserted}"), inserted);
        assert_eq!(located(&marks, &format!("{BEFORE}ディトを使う")).as_deref(), Some("ディトを使う"));
        assert_eq!(located(&marks, &format!("{BEFORE}ディトを使う。")).as_deref(), Some("ディトを使う。"));
        assert_eq!(located(&marks, "Other notes: ディトを使う"), None);
    }

    #[test]
    fn a_span_grown_past_its_limit_is_not_found() {
        let inserted = "ok";
        let marks = marks(&field(inserted), inserted);
        assert_eq!(located(&marks, &field(&"x".repeat(200))), None);
    }

    #[test]
    fn emoji_and_utf16_offsets_line_up() {
        let value = format!("{BEFORE}🎉 ディト 👍{AFTER}");
        let marks = marks(&value, "🎉 ディト 👍");
        assert_eq!(located(&marks, &format!("{BEFORE}🎉 Dito 👍{AFTER}")).as_deref(), Some("🎉 Dito 👍"));
        assert_eq!(char_index_at_utf16("a🎉b", 3), Some(2));
        assert_eq!(char_index_at_utf16("a🎉b", 2), None, "inside the surrogate pair");
        assert_eq!(char_index_at_utf16("a🎉b", 4), Some(3));
        assert_eq!(char_index_at_utf16("a🎉b", 5), None);
    }

    #[test]
    fn a_span_the_app_rewrote_on_arrival_is_not_anchored() {
        let value = field("\u{201c}quoted\u{201d}");
        let caret = value.encode_utf16().count() - AFTER.encode_utf16().count();
        assert_eq!(SpanMarks::capture(&value, caret, "\"quoted\""), None);
    }

    #[test]
    fn two_equally_near_placements_are_ambiguous() {
        assert_eq!(nearest([3, 7].into_iter(), 5), None);
        assert_eq!(nearest([3, 6].into_iter(), 5), Some(6));
        assert_eq!(nearest(std::iter::empty(), 5), None);
    }

    #[test]
    fn terminals_are_never_read() {
        for id in [
            "dev.herdr.app",
            "com.superlogical.rex",
            "com.apple.Terminal",
            "com.mitchellh.ghostty",
            "COM.GOOGLECODE.ITERM2",
        ] {
            assert!(is_terminal_app(id), "{id}");
        }
        assert!(!is_terminal_app("com.tinyspeck.slackmacgap"));
        assert!(!is_terminal_app("com.apple.TextEdit"));
    }
}
