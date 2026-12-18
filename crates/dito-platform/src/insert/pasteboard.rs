use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSData, NSString};

use super::insert_error::InsertError;
use super::keyboard::{self, Posted};

/// Every item's every type as raw bytes: a plain text snapshot would silently drop everything else the user had copied
/// (images, file references, rich text).
type PasteboardItems = Vec<Vec<(String, Vec<u8>)>>;

/// `None` when the pasteboard is unreadable, in which case no restore happens and the dictated text simply stays on
/// the clipboard.
fn snapshot_pasteboard() -> Option<PasteboardItems> {
    let pb = NSPasteboard::generalPasteboard();
    let items = pb.pasteboardItems()?;
    let mut out = Vec::with_capacity(items.len());
    for item in items.iter() {
        let mut types = Vec::new();
        for ty in item.types().iter() {
            // A type whose data cannot be read (a promise the owner no longer keeps) is left out rather than written
            // back empty.
            if let Some(data) = item.dataForType(&ty) {
                types.push((ty.to_string(), data.to_vec()));
            }
        }
        out.push(types);
    }
    Some(out)
}

fn restore_pasteboard(items: &PasteboardItems) -> bool {
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    let new_items: Vec<Retained<NSPasteboardItem>> = items
        .iter()
        .map(|types| {
            let item = NSPasteboardItem::new();
            for (ty, bytes) in types {
                let data = NSData::with_bytes(bytes);
                let ty = NSString::from_str(ty);
                item.setData_forType(&data, &ty);
            }
            item
        })
        .collect();
    let writing: Vec<&ProtocolObject<dyn NSPasteboardWriting>> =
        new_items.iter().map(|item| ProtocolObject::from_ref(&**item)).collect();
    pb.writeObjects(&NSArray::from_slice(&writing))
}

/// Text written over the clipboard for a paste, with what it replaced. The restore puts every type back, unless the
/// user (or a clipboard manager) has written to the clipboard since: their content then wins and the text stays.
#[derive(Debug)]
pub struct ClipboardSwap {
    prev: Option<PasteboardItems>,
    count_after_write: isize,
}

impl ClipboardSwap {
    pub fn begin(text: &str) -> Result<Self, InsertError> {
        let prev = snapshot_pasteboard();
        copy_to_clipboard(text)?;
        Ok(Self { prev, count_after_write: NSPasteboard::generalPasteboard().changeCount() })
    }

    pub fn restore(&self) {
        let Some(prev) = &self.prev else {
            dito_core::trace_log!("insert: the clipboard could not be read before the paste; nothing to restore");
            return;
        };
        if NSPasteboard::generalPasteboard().changeCount() != self.count_after_write {
            tracing::info!("insert: clipboard changed since the paste; keeping the newer content");
            return;
        }
        let restored = restore_pasteboard(prev);
        dito_core::trace_log!(items = prev.len(), restored, "insert: clipboard restore finished");
    }
}

/// `pasted_at` plus the floor keeps the restore from racing the target app's asynchronous pasteboard read.
#[derive(Debug)]
pub(super) struct PasteGuard {
    pasted_at: Instant,
    swap: ClipboardSwap,
}

impl PasteGuard {
    fn remaining(&self, floor: Duration) -> Duration {
        floor.saturating_sub(self.pasted_at.elapsed())
    }

    pub(super) fn restore_after(self, floor: Duration) {
        let wait = self.remaining(floor);
        // The restore thread logs inside the run's span, like the rest of its delivery.
        let span = tracing::Span::current();
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            span.in_scope(|| self.swap.restore());
        });
    }

    /// Used before overwriting the clipboard with the fallback copy, which a pending background restore would clobber
    /// right after.
    pub(super) fn restore_blocking(self, floor: Duration) {
        std::thread::sleep(self.remaining(floor));
        self.swap.restore();
    }
}

/// When no Cmd+V went out, the previous clipboard is restored before returning the error. Otherwise the guard restores
/// it, and `Posted` says whether the key-up went out too; the key-down alone may already have pasted.
pub(super) fn begin_paste(text: &str) -> Result<(PasteGuard, Posted), InsertError> {
    let swap = ClipboardSwap::begin(text)?;
    let posted = keyboard::post_paste();
    if posted == Posted::Nothing {
        tracing::warn!("insert: could not send Cmd+V; restoring the clipboard");
        swap.restore();
        return Err(InsertError::PasteKeystroke);
    }
    Ok((PasteGuard { pasted_at: Instant::now(), swap }, posted))
}

const PLAIN_TEXT: &str = "public.utf8-plain-text";
const FILE_TYPES: [&str; 2] = ["public.file-url", "NSFilenamesPboardType"];
/// Settle polls after the first change: apps write their types one after the other.
const SETTLE_POLL: Duration = Duration::from_millis(12);
const SETTLE_TRIES: usize = 5;
const CHANGE_POLL: Duration = Duration::from_millis(8);

/// What an app's Copy command left on the pasteboard.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Copied {
    /// The copy could not be started, or the clipboard could not be read first; nothing was touched.
    NotStarted,
    /// The copy did not change the pasteboard, or what it wrote has no text.
    Nothing,
    Text(String),
    /// Editors copy the current line when nothing is selected, and say so in metadata of their own.
    CurrentLine,
    /// Files, not text, were copied (Finder).
    Files,
}

/// Runs `copy` (which must make the app copy its selection), reads the plain text it put on the pasteboard and puts the
/// previous contents back, all types, unless something else has written to the pasteboard since. `wait` bounds how long
/// the pasteboard may take to change; no change means the app had nothing to copy. `copy` returns `false` when it could
/// not be started, in which case the pasteboard has not been touched.
pub(super) fn read_after_copy(copy: impl FnOnce() -> bool, wait: Duration) -> Copied {
    let Some(prev) = snapshot_pasteboard() else {
        tracing::warn!("selection: the clipboard cannot be read; not copying the selection over it");
        return Copied::NotStarted;
    };
    let pb = NSPasteboard::generalPasteboard();
    let before = pb.changeCount();
    if !copy() {
        return Copied::NotStarted;
    }
    let deadline = Instant::now() + wait;
    while pb.changeCount() == before {
        if Instant::now() >= deadline {
            return Copied::Nothing;
        }
        std::thread::sleep(CHANGE_POLL);
    }
    let mut settled = pb.changeCount();
    for _ in 0..SETTLE_TRIES {
        std::thread::sleep(SETTLE_POLL);
        let now = pb.changeCount();
        if now == settled {
            break;
        }
        settled = now;
    }
    let text = pb.stringForType(&NSString::from_str(PLAIN_TEXT)).map(|text| text.to_string());
    let copied = classify(&snapshot_pasteboard().unwrap_or_default(), text);
    if pb.changeCount() == settled {
        restore_pasteboard(&prev);
    } else {
        tracing::info!("selection: clipboard changed while copying; keeping the newer content");
    }
    copied
}

fn classify(items: &PasteboardItems, text: Option<String>) -> Copied {
    let types = || items.iter().flatten();
    if types().any(|(ty, _)| FILE_TYPES.contains(&ty.as_str())) {
        return Copied::Files;
    }
    if types().any(|(ty, bytes)| ty != PLAIN_TEXT && marks_empty_selection(bytes)) {
        return Copied::CurrentLine;
    }
    match text {
        Some(text) if !text.is_empty() => Copied::Text(text),
        _ => Copied::Nothing,
    }
}

/// The metadata an editor attaches to a copy it made without a selection: Zed writes `"is_entire_line":true` in a JSON
/// type of its own, and VS Code and its forks write `"isFromEmptySelection":true` in `vscode-editor-data`. Looked for
/// in the data of any other type that is a JSON object or an array of objects, because those types carry dynamic names
/// the system derives itself, and copied code (HTML, RTF) may spell the same words.
fn marks_empty_selection(bytes: &[u8]) -> bool {
    const MARKS: [&[u8]; 2] = [b"\"is_entire_line\":true", b"\"isFromEmptySelection\":true"];
    // Metadata is a few hundred bytes; a large payload is content, not metadata.
    if bytes.len() > 16 * 1024 {
        return false;
    }
    let compact: Vec<u8> = bytes.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
    if !(compact.starts_with(b"{\"") || compact.starts_with(b"[{\"")) {
        return false;
    }
    MARKS.iter().any(|mark| compact.windows(mark.len()).any(|window| window == *mark))
}

/// Also used by the history UI for its copy action.
pub fn copy_to_clipboard(text: &str) -> Result<(), InsertError> {
    write_text(&NSPasteboard::generalPasteboard(), text)
}

fn write_text(pasteboard: &NSPasteboard, text: &str) -> Result<(), InsertError> {
    pasteboard.clearContents();
    let string = NSString::from_str(text);
    let writing: [&ProtocolObject<dyn NSPasteboardWriting>; 1] = [ProtocolObject::from_ref(&*string)];
    if pasteboard.writeObjects(&NSArray::from_slice(&writing)) { Ok(()) } else { Err(InsertError::Clipboard) }
}

#[cfg(test)]
mod tests {
    use super::{Copied, PLAIN_TEXT, PasteboardItems, classify, marks_empty_selection};

    fn item(types: &[(&str, &str)]) -> PasteboardItems {
        vec![types.iter().map(|(ty, data)| (ty.to_string(), data.as_bytes().to_vec())).collect()]
    }

    const ZED_LINE: &str = r#"[{"len":28,"is_entire_line":true,"first_line_indent":0,"file_path":"/a.txt","line_range":{"start":1,"end":2}}]"#;
    const ZED_SELECTION: &str = r#"[{"len":4,"is_entire_line":false,"first_line_indent":0}]"#;
    const VSCODE_LINE: &str = r#"{"version":1,"isFromEmptySelection":true,"multicursorText":null,"mode":"plaintext"}"#;

    #[test]
    fn a_line_copied_without_a_selection_is_recognised_in_zed_and_vs_code() {
        for (name, meta) in [("dyn.zed", ZED_LINE), ("dyn.vscode", VSCODE_LINE)] {
            let items = item(&[(PLAIN_TEXT, "a line\n"), (name, meta)]);
            assert_eq!(classify(&items, Some("a line\n".into())), Copied::CurrentLine, "{name}");
        }
    }

    #[test]
    fn a_whole_line_that_was_selected_is_text() {
        let items = item(&[(PLAIN_TEXT, "a line\n"), ("dyn.zed", ZED_SELECTION)]);
        assert_eq!(classify(&items, Some("a line\n".into())), Copied::Text("a line\n".into()));
    }

    #[test]
    fn copied_code_that_spells_the_metadata_is_text() {
        let html = format!("<pre>{ZED_LINE}</pre>");
        let items = item(&[(PLAIN_TEXT, ZED_LINE), ("public.html", &html)]);
        assert_eq!(classify(&items, Some(ZED_LINE.into())), Copied::Text(ZED_LINE.into()));
        assert!(!marks_empty_selection(html.as_bytes()));
    }

    #[test]
    fn files_and_empty_copies_are_not_a_selection() {
        let files = item(&[(PLAIN_TEXT, "notes.txt"), ("public.file-url", "file:///notes.txt")]);
        assert_eq!(classify(&files, Some("notes.txt".into())), Copied::Files);
        assert_eq!(classify(&item(&[("public.png", "x")]), None), Copied::Nothing);
        assert_eq!(classify(&item(&[(PLAIN_TEXT, "")]), Some(String::new())), Copied::Nothing);
    }
}
