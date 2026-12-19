use std::sync::{Mutex, MutexGuard};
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

/// Dito's own clipboard writes on the insertion path (paste, its restore, the fallback copy, the selection copy's
/// restore, and History's copy through [`copy_to_clipboard`]), numbered in order. Each write and a restore's check and
/// write happen together under [`WRITES`], so an older restore can never land over a newer one of these writes. The
/// lock is never held across a read of another app's pasteboard data, which a slow provider can stall, or a sleep.
#[derive(Debug, Default)]
struct Writes {
    latest: u64,
}

impl Writes {
    fn record(&mut self) -> u64 {
        self.latest += 1;
        self.latest
    }

    /// Whether the write numbered `write` is still what the clipboard holds: no Dito write after it, and no other app's
    /// (the pasteboard's change count is still the one right after it).
    fn owns(&self, write: u64, count_after_write: isize, count_now: isize) -> bool {
        write == self.latest && count_after_write == count_now
    }
}

static WRITES: Mutex<Writes> = Mutex::new(Writes { latest: 0 });

fn lock(writes: &Mutex<Writes>) -> MutexGuard<'_, Writes> {
    writes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The pasteboard operations the write ordering depends on; tests drive them with a stub.
trait Board {
    fn change_count(&self) -> isize;
    /// May wait on another app that provides its data on demand.
    fn snapshot(&self) -> Option<PasteboardItems>;
    fn plain_text(&self) -> Option<String>;
    fn write_text(&self, text: &str) -> Result<(), InsertError>;
    fn restore(&self, items: &PasteboardItems) -> bool;
}

struct System;

impl Board for System {
    fn change_count(&self) -> isize {
        NSPasteboard::generalPasteboard().changeCount()
    }

    fn snapshot(&self) -> Option<PasteboardItems> {
        snapshot_pasteboard()
    }

    fn plain_text(&self) -> Option<String> {
        NSPasteboard::generalPasteboard().stringForType(&NSString::from_str(PLAIN_TEXT)).map(|text| text.to_string())
    }

    fn write_text(&self, text: &str) -> Result<(), InsertError> {
        write_text(&NSPasteboard::generalPasteboard(), text)
    }

    fn restore(&self, items: &PasteboardItems) -> bool {
        restore_pasteboard(items)
    }
}

/// Text written over the clipboard for a paste, with what it replaced. The restore puts every type back, unless the
/// user (or a clipboard manager) has written to the clipboard since: their content then wins and the text stays.
#[derive(Debug)]
pub struct ClipboardSwap {
    prev: Option<PasteboardItems>,
    write: u64,
    count_after_write: isize,
}

impl ClipboardSwap {
    pub fn begin(text: &str) -> Result<Self, InsertError> {
        Self::begin_on(&System, &WRITES, text)
    }

    /// The old clipboard is read before taking the lock. Anything written to the clipboard meanwhile is newer than
    /// that read and is left alone: the paste then fails before it writes or sends anything.
    fn begin_on(board: &impl Board, writes: &Mutex<Writes>, text: &str) -> Result<Self, InsertError> {
        let (write_before, count_before) = (lock(writes).latest, board.change_count());
        let prev = board.snapshot();
        let mut writes = lock(writes);
        if writes.latest != write_before || board.change_count() != count_before {
            return Err(InsertError::ClipboardChanged);
        }
        board.write_text(text)?;
        Ok(Self { prev, write: writes.record(), count_after_write: board.change_count() })
    }

    pub fn restore(&self) {
        self.restore_on(&System, &WRITES);
    }

    fn restore_on(&self, board: &impl Board, writes: &Mutex<Writes>) {
        let Some(prev) = &self.prev else {
            dito_core::trace_log!("insert: the clipboard could not be read before the paste; nothing to restore");
            return;
        };
        let mut writes = lock(writes);
        if !writes.owns(self.write, self.count_after_write, board.change_count()) {
            tracing::info!("insert: clipboard changed since the paste; keeping the newer content");
            return;
        }
        let restored = board.restore(prev);
        writes.record();
        dito_core::trace_log!(items = prev.len(), restored, "insert: clipboard restore finished");
    }

    /// Leaves `text` on the clipboard for good: the paste's own write stays where nothing came after it, since an app
    /// may still be reading it for a Cmd+V already sent, and `text` is written again otherwise.
    fn keep(self, text: &str) -> Result<(), InsertError> {
        let mut writes = lock(&WRITES);
        if writes.owns(self.write, self.count_after_write, System.change_count()) {
            return Ok(());
        }
        System.write_text(text)?;
        writes.record();
        Ok(())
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

    /// The fallback after a paste that was not confirmed: the paste's restore is dropped and `text` stays on the
    /// clipboard.
    pub(super) fn keep(self, text: &str) -> Result<(), InsertError> {
        self.swap.keep(text)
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
    read_after_copy_on(&System, &WRITES, copy, wait)
}

/// A Dito write while the app copies (History's copy button) makes the capture worthless: the text read may be that
/// write, and restoring would undo it. The capture is then dropped and nothing is restored.
fn read_after_copy_on(
    board: &impl Board,
    writes: &Mutex<Writes>,
    copy: impl FnOnce() -> bool,
    wait: Duration,
) -> Copied {
    let write_before = lock(writes).latest;
    let Some(prev) = board.snapshot() else {
        tracing::warn!("selection: the clipboard cannot be read; not copying the selection over it");
        return Copied::NotStarted;
    };
    if lock(writes).latest != write_before {
        tracing::info!("selection: Dito wrote to the clipboard while it was read; not copying over that write");
        return Copied::Nothing;
    }
    let before = board.change_count();
    if !copy() {
        return Copied::NotStarted;
    }
    let deadline = Instant::now() + wait;
    while board.change_count() == before {
        if Instant::now() >= deadline {
            return Copied::Nothing;
        }
        std::thread::sleep(CHANGE_POLL);
    }
    let mut settled = board.change_count();
    for _ in 0..SETTLE_TRIES {
        std::thread::sleep(SETTLE_POLL);
        let now = board.change_count();
        if now == settled {
            break;
        }
        settled = now;
    }
    let text = board.plain_text();
    let copied = classify(&board.snapshot().unwrap_or_default(), text);
    let mut writes = lock(writes);
    if writes.latest != write_before {
        tracing::info!(
            "selection: Dito wrote to the clipboard while copying; dropping the copy and keeping that write"
        );
        return Copied::Nothing;
    }
    if board.change_count() == settled {
        board.restore(&prev);
        writes.record();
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
    copy_on(&System, &WRITES, text)
}

fn copy_on(board: &impl Board, writes: &Mutex<Writes>, text: &str) -> Result<(), InsertError> {
    let mut writes = lock(writes);
    board.write_text(text)?;
    writes.record();
    Ok(())
}

fn write_text(pasteboard: &NSPasteboard, text: &str) -> Result<(), InsertError> {
    pasteboard.clearContents();
    let string = NSString::from_str(text);
    let writing: [&ProtocolObject<dyn NSPasteboardWriting>; 1] = [ProtocolObject::from_ref(&*string)];
    if pasteboard.writeObjects(&NSArray::from_slice(&writing)) { Ok(()) } else { Err(InsertError::Clipboard) }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::sync::Mutex;
    use std::time::Duration;

    use super::{
        Board, ClipboardSwap, Copied, InsertError, PLAIN_TEXT, PasteboardItems, Writes, classify, copy_on,
        marks_empty_selection, read_after_copy_on,
    };

    type DuringRead<'a> = Box<dyn FnOnce(&Stub<'a>) + 'a>;

    /// A pasteboard holding plain text. Every read of its data checks that `WRITES` is free, as a slow provider must
    /// never stall a Dito write; `during_read` runs inside the first read, like a write landing while a provider is slow.
    struct Stub<'a> {
        writes: &'a Mutex<Writes>,
        count: Cell<isize>,
        text: RefCell<String>,
        restores: Cell<usize>,
        during_read: RefCell<Option<DuringRead<'a>>>,
    }

    impl<'a> Stub<'a> {
        fn new(writes: &'a Mutex<Writes>, text: &str) -> Self {
            Self {
                writes,
                count: Cell::new(1),
                text: RefCell::new(text.into()),
                restores: Cell::new(0),
                during_read: RefCell::new(None),
            }
        }

        /// Another app (or the copied app) writing `text`.
        fn app_writes(&self, text: &str) {
            self.count.set(self.count.get() + 1);
            *self.text.borrow_mut() = text.into();
        }
    }

    impl Board for Stub<'_> {
        fn change_count(&self) -> isize {
            self.count.get()
        }

        fn snapshot(&self) -> Option<PasteboardItems> {
            assert!(self.writes.try_lock().is_ok(), "WRITES held across a pasteboard data read");
            if let Some(hook) = self.during_read.borrow_mut().take() {
                hook(self);
            }
            Some(vec![vec![(PLAIN_TEXT.into(), self.text.borrow().as_bytes().to_vec())]])
        }

        fn plain_text(&self) -> Option<String> {
            Some(self.text.borrow().clone())
        }

        fn write_text(&self, text: &str) -> Result<(), InsertError> {
            self.app_writes(text);
            Ok(())
        }

        fn restore(&self, items: &PasteboardItems) -> bool {
            self.restores.set(self.restores.get() + 1);
            self.app_writes(std::str::from_utf8(&items[0][0].1).unwrap());
            true
        }
    }

    #[test]
    fn a_paste_reads_the_old_clipboard_outside_the_lock_and_restores_it() {
        let writes = Mutex::new(Writes::default());
        let board = Stub::new(&writes, "user's");
        let swap = ClipboardSwap::begin_on(&board, &writes, "dictated").unwrap();
        assert_eq!(*board.text.borrow(), "dictated");
        swap.restore_on(&board, &writes);
        assert_eq!(*board.text.borrow(), "user's");
    }

    #[test]
    fn a_write_during_the_paste_snapshot_cancels_the_paste_before_it_writes() {
        let writes = Mutex::new(Writes::default());
        let board = Stub::new(&writes, "user's");
        *board.during_read.borrow_mut() = Some(Box::new(|b: &Stub| copy_on(b, b.writes, "history").unwrap()));
        let swap = ClipboardSwap::begin_on(&board, &writes, "dictated");
        assert!(matches!(swap, Err(InsertError::ClipboardChanged)), "{swap:?}");
        assert_eq!(*board.text.borrow(), "history", "the newer write is never overwritten");
    }

    #[test]
    fn a_selection_copy_returns_the_selection_and_restores_the_clipboard() {
        let writes = Mutex::new(Writes::default());
        let board = Stub::new(&writes, "user's");
        let copied = read_after_copy_on(
            &board,
            &writes,
            || {
                board.app_writes("selected");
                true
            },
            Duration::from_millis(50),
        );
        assert_eq!(copied, Copied::Text("selected".into()));
        assert_eq!(*board.text.borrow(), "user's");
    }

    #[test]
    fn a_dito_write_during_the_selection_snapshot_sends_no_copy() {
        let writes = Mutex::new(Writes::default());
        let board = Stub::new(&writes, "user's");
        *board.during_read.borrow_mut() = Some(Box::new(|b: &Stub| copy_on(b, b.writes, "history").unwrap()));
        let copy_sent = Cell::new(false);
        let copied = read_after_copy_on(
            &board,
            &writes,
            || {
                copy_sent.set(true);
                true
            },
            Duration::from_millis(50),
        );
        assert_eq!(copied, Copied::Nothing);
        assert!(!copy_sent.get(), "the app's Copy must not run over the newer write");
        assert_eq!(*board.text.borrow(), "history");
    }

    #[test]
    fn a_dito_write_during_a_selection_copy_drops_the_capture_and_keeps_the_write() {
        let writes = Mutex::new(Writes::default());
        let board = Stub::new(&writes, "user's");
        let copied = read_after_copy_on(
            &board,
            &writes,
            || {
                board.app_writes("selected");
                copy_on(&board, &writes, "history").unwrap();
                true
            },
            Duration::from_millis(50),
        );
        assert_eq!(copied, Copied::Nothing, "the text read may be Dito's write, not the selection");
        assert_eq!(board.restores.get(), 0);
        assert_eq!(*board.text.borrow(), "history");
    }

    fn item(types: &[(&str, &str)]) -> PasteboardItems {
        vec![types.iter().map(|(ty, data)| (ty.to_string(), data.as_bytes().to_vec())).collect()]
    }

    const ZED_LINE: &str = r#"[{"len":28,"is_entire_line":true,"first_line_indent":0,"file_path":"/a.txt","line_range":{"start":1,"end":2}}]"#;
    const ZED_SELECTION: &str = r#"[{"len":4,"is_entire_line":false,"first_line_indent":0}]"#;
    const VSCODE_LINE: &str = r#"{"version":1,"isFromEmptySelection":true,"multicursorText":null,"mode":"plaintext"}"#;

    #[test]
    fn a_paste_owns_the_clipboard_until_anyone_writes_after_it() {
        let mut writes = Writes::default();
        let paste = writes.record();
        assert!(writes.owns(paste, 7, 7), "nothing written since: the fallback leaves the text in place");
        assert!(!writes.owns(paste, 7, 8), "another app wrote: neither restore nor keep it");
        let fallback = writes.record();
        assert!(!writes.owns(paste, 7, 7), "an older paste's restore never lands over a newer Dito write");
        assert!(writes.owns(fallback, 9, 9));
    }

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
