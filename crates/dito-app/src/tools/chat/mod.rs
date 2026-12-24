//! The chat tool: conversations with the chat model in use (`design:tools/chat`). The page owns its conversation, the
//! reply being written and every transient control; the store keeps conversations (ADR-0013, ADR-0015).

mod composer;
mod files;
pub(crate) mod generation;
mod highlight;
pub(crate) mod markdown;
pub(crate) mod markdown_view;
mod messages;
mod picker;
#[cfg(feature = "screenshots")]
mod pose;
mod sidebar;
mod switch;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dito_core::chat::{self, FileError};
use dito_core::config::Source;
use dito_core::i18n::{Lang, Tr, fmt};
use dito_core::store::{Attachment, Author, ChatMessageRow, ChatSummary, MessageState, NewChatMessage};
use dito_core::transcription::{ActiveRecording, MeetingContext, SpeakerNames};
use gpui_kit::prelude::*;
use gpui_kit::*;

use self::generation::{Finished, Generation};
use self::markdown::Document;
use self::switch::{Phase, Switch};
use crate::app_shell::{RAIL_COLLAPSE, RAIL_EXPAND};
use crate::services::{self, ModelFacts};
use crate::settings::{self, Ctx};
use crate::state::AppState;
use crate::timefmt::{date_time, now};
use crate::ui::{self, InputEvent, TextareaState};

const PAGE_PAD_X: f32 = 28.;
const TOOLBAR_TOP: f32 = 36.;
const TOOLBAR_H: f32 = 36.;
const VIEWPORT_TOP_GAP: f32 = 20.;
const COMPOSER_BOTTOM: f32 = 28.;
const SIDEBAR_W: f32 = 224.;
/// The reply is redrawn this often while it streams: text arrives faster than the eye follows, and every redraw runs
/// the page.
const STREAM_FRAME: Duration = Duration::from_millis(33);
const BOTTOM_SLACK: f32 = 4.;
const DRAWER_MS: u64 = 180;

/// What the Chat page asks of the window around it.
#[derive(Clone)]
pub(crate) enum ChatEvent {
    /// The user wants the recording page back, with the meeting being recorded open.
    ReturnToRecording,
}

/// A conversation the meeting notes hand over, and the reply still being written for it.
#[derive(Clone)]
pub(crate) struct Handoff {
    pub chat_id: i64,
    pub meeting_id: i64,
    pub generation: Rc<RefCell<Option<Generation>>>,
}

pub(crate) struct ChatPage {
    st: Arc<AppState>,
    motion: ui::MotionScope,
    active: bool,
    sessions: Vec<ChatSummary>,
    /// `None` is a new chat, which is saved once its first message is sent.
    current: Option<i64>,
    /// The unsaved new chat exists, shown or not.
    draft_open: bool,
    rows: Vec<ChatMessageRow>,
    docs: Docs,
    composer: Entity<TextareaState>,
    composer_lang: Lang,
    pending: Vec<Attachment>,
    /// Meetings attached while they were being recorded. They stay with the conversation after a send and are read
    /// again on the next one, so each message carries what was said up to then. Another chat does not inherit them.
    linked: Vec<i64>,
    /// The meeting a session is writing now: it gives the way back, and the live dot of an attached meeting.
    recording: Option<ActiveRecording>,
    _recording_watch: Task<()>,
    notice: Option<String>,
    generation: Option<Generation>,
    /// Redraws the page while a reply streams; it ends with the reply or with the view.
    ticker: Option<Task<()>>,
    scroll: ScrollHandle,
    compact: bool,
    drawer: bool,
    menu: Option<sidebar::RowMenu>,
    /// The menu a press outside just closed, so the press on its own button does not open it again.
    menu_closed: Option<(i64, Instant)>,
    rename: Option<sidebar::Rename>,
    picker: Option<picker::Picker>,
    text_menu: Option<TextMenu>,
    thinking_menu: bool,
    /// When a press outside closed the thinking menu, so the press on its own pill does not open it again.
    thinking_closed: Option<Instant>,
    switching: Option<Switching>,
    /// Esc closes the picker, the menu, the rename field and the drawer, from anywhere in the window.
    _escape: Subscription,
}

/// The menu a secondary click opens over selected conversation text. It keeps the text, because the press on its row
/// may end the selection before the click arrives.
struct TextMenu {
    at: Point<Pixels>,
    text: String,
}

struct Switching {
    anim: Switch,
    /// What the outgoing phase still shows.
    old_rows: Vec<ChatMessageRow>,
    old_docs: Docs,
}

/// What the rows show, in the form a frame clones instead of working out again: each reply parsed and prepared, each
/// of the user's messages as a string GPUI shares.
#[derive(Default)]
struct Docs {
    replies: HashMap<i64, Rc<Document>>,
    asked: HashMap<i64, SharedString>,
}

impl Docs {
    fn add(&mut self, row: &ChatMessageRow) {
        match row.author {
            Author::User => {
                self.asked.insert(row.id, SharedString::from(&row.content));
            }
            Author::Assistant => {
                self.replies.insert(row.id, Rc::new(reply_document(row.id, &row.content)));
            }
        }
    }
}

fn reply_document(id: i64, text: &str) -> Document {
    Document::of(ElementId::from(("chat-reply", id as usize)), text)
}

impl ChatPage {
    pub(crate) fn new(st: Arc<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let lang = st.cfg.get().general.lang();
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(lang.tr(Tr::ChatPlaceholder))
                .submit_on_enter(true)
                .auto_grow(1, 6)
        });
        cx.subscribe_in(&composer, window, |page: &mut Self, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { shift: false, .. } => page.send(window, cx),
            _ => {}
        })
        .detach();
        let owner = window.window_handle();
        let weak = cx.entity().downgrade();
        let escape = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() == owner && event.keystroke.key == "escape" {
                let _ = weak.update(cx, |page, cx| page.dismiss_overlays(cx));
            }
        });
        let mut status = st.transcription.subscribe();
        let recording = ActiveRecording::of(&status.borrow());
        let recording_watch = cx.spawn(async move |this, cx| {
            while status.changed().await.is_ok() {
                let next = ActiveRecording::of(&status.borrow_and_update());
                let alive = this.update(cx, |page, cx| {
                    if page.recording != next {
                        page.recording = next;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let mut page = Self {
            st,
            motion: ui::MotionScope::new(),
            active: false,
            sessions: Vec::new(),
            current: None,
            draft_open: true,
            rows: Vec::new(),
            docs: Docs::default(),
            composer,
            composer_lang: lang,
            pending: Vec::new(),
            linked: Vec::new(),
            recording,
            _recording_watch: recording_watch,
            notice: None,
            generation: None,
            ticker: None,
            scroll: ScrollHandle::new(),
            compact: false,
            drawer: false,
            menu: None,
            menu_closed: None,
            rename: None,
            picker: None,
            text_menu: None,
            thinking_menu: false,
            thinking_closed: None,
            switching: None,
            _escape: escape,
        };
        page.reload_sessions();
        page
    }

    /// The page became the visible one, or stopped being it. A reply keeps streaming while the page is hidden.
    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        let was = self.active;
        self.active = active;
        if active != was {
            if active {
                crate::services::chat_opened(&self.st);
            } else {
                crate::services::chat_left(&self.st);
            }
        }
        if active {
            if !was {
                self.reload_sessions();
                self.reload_messages(cx);
            }
        } else {
            self.menu = None;
            self.picker = None;
            self.rename = None;
            self.drawer = false;
        }
        cx.notify();
    }

    pub(crate) fn reset_motion(&mut self) {
        self.motion.reset();
        self.switching = None;
        self.drawer = false;
        self.menu = None;
        self.picker = None;
    }

    fn reload_sessions(&mut self) {
        self.sessions = self.st.store.list_chats().unwrap_or_else(|e| {
            tracing::warn!("could not list chats: {e}");
            Vec::new()
        });
    }

    fn dismiss_overlays(&mut self, cx: &mut Context<Self>) {
        let open = self.picker.is_some()
            || self.menu.is_some()
            || self.rename.is_some()
            || self.text_menu.is_some()
            || self.thinking_menu
            || self.drawer;
        if open {
            self.picker = None;
            self.text_menu = None;
            self.thinking_menu = false;
            self.menu = None;
            self.rename = None;
            self.drawer = false;
            cx.notify();
        }
    }

    fn generating(&self) -> bool {
        self.generation.is_some()
    }

    fn model_facts(&self) -> ModelFacts {
        services::chat_model_facts(&self.st)
    }

    /// The choice saved for this model, else the effort its cloud configuration names, else the model's default.
    fn thinking_choice(&self, facts: &ModelFacts) -> Option<&'static str> {
        services::chat_thinking_choice(&self.st, facts)
    }

    fn toggle_thinking_menu(&mut self, cx: &mut Context<Self>) {
        let just_closed = self.thinking_closed.take().is_some_and(|at| at.elapsed() < Duration::from_millis(200));
        self.thinking_menu = !self.thinking_menu && !just_closed;
        cx.notify();
    }

    fn close_thinking_menu(&mut self, cx: &mut Context<Self>) {
        if self.thinking_menu {
            self.thinking_menu = false;
            self.thinking_closed = Some(Instant::now());
            cx.notify();
        }
    }

    fn set_thinking(&mut self, choice: &'static str, cx: &mut Context<Self>) {
        let key = self.model_facts().key;
        crate::services::save_config(&self.st, move |cfg| {
            cfg.chat.thinking.insert(key, choice.to_owned());
        });
        self.thinking_menu = false;
        cx.notify();
    }

    fn model_label(&self) -> String {
        services::chat_model_label(&self.st)
    }

    fn open_model_settings(&self, cx: &mut Context<Self>) {
        settings::open_text_model(self.st.clone(), cx);
    }

    fn fail(&mut self, key: Tr, cx: &mut Context<Self>) {
        self.notice = Some(self.st.cfg.get().general.lang().tr(key).to_owned());
        cx.notify();
    }

    fn lang(&self) -> Lang {
        self.st.cfg.get().general.lang()
    }

    fn date_label(&self) -> impl Fn(i64) -> String + Copy {
        let off = dito_platform::local_utc_offset_secs();
        move |ts| date_time(ts, off)
    }

    fn at_bottom(&self) -> bool {
        let max = f32::from(self.scroll.max_offset().y);
        max <= 0. || f32::from(self.scroll.offset().y) <= -max + BOTTOM_SLACK
    }

    fn replace_messages(&mut self, chat: Option<i64>) {
        self.current = chat;
        self.draft_open |= chat.is_none();
        self.rows.clear();
        self.docs = Docs::default();
        let Some(id) = chat else { return };
        match self.read_messages(id) {
            Some(rows) => self.show_messages(rows),
            None => self.current = None,
        }
    }

    fn read_messages(&self, id: i64) -> Option<Vec<ChatMessageRow>> {
        let chat = self.st.store.get_chat(id).unwrap_or_else(|e| {
            tracing::warn!("could not read chat {id}: {e}");
            None
        });
        chat.map(|chat| chat.messages)
    }

    fn show_messages(&mut self, rows: Vec<ChatMessageRow>) {
        self.docs = Docs::default();
        for row in &rows {
            self.docs.add(row);
        }
        self.rows = rows;
    }

    /// Reads the chat on screen again: the meeting notes may have gone on with it while another page was shown.
    fn reload_messages(&mut self, cx: &mut Context<Self>) {
        let Some(rows) = self.current.and_then(|id| self.read_messages(id)) else { return };
        if rows.len() != self.rows.len() {
            self.scroll.scroll_to_bottom();
        }
        self.show_messages(rows);
        if let Some(generation) = &mut self.generation {
            generation.rewind();
            self.poll_generation(cx);
        }
    }

    /// Shows another chat, or a new one, with the switching motion.
    fn switch_to(&mut self, chat: Option<i64>, cx: &mut Context<Self>) {
        self.drawer = false;
        self.menu = None;
        self.rename = None;
        if self.current == chat && (chat.is_some() || self.rows.is_empty()) {
            cx.notify();
            return;
        }
        self.generation = None;
        self.ticker = None;
        unlink_sent(&self.rows, &mut self.pending, &mut self.linked);
        let reduced = ui::Motion::system().is_reduced();
        let now_at = Instant::now();
        let (old_rows, old_docs, from) = match self.switching.take() {
            Some(sw) => {
                let elapsed = sw.anim.elapsed_ms(now_at);
                let poses = sw.anim.poses(elapsed);
                match poses {
                    Some(poses) if poses.phase == Phase::Out => {
                        let from = poses.turns.iter().map(|t| t.opacity).collect();
                        (sw.old_rows, sw.old_docs, from)
                    }
                    Some(poses) => {
                        let from = poses.turns.iter().map(|t| t.opacity).collect();
                        (std::mem::take(&mut self.rows), std::mem::take(&mut self.docs), from)
                    }
                    None => self.snapshot(),
                }
            }
            None => self.snapshot(),
        };
        self.replace_messages(chat);
        let incoming = switch::turns(&self.rows).len();
        self.switching = Some(Switching { anim: Switch::new(now_at, from, incoming, reduced), old_rows, old_docs });
        self.scroll.scroll_to_bottom();
        self.reload_sessions();
        cx.notify();
    }

    /// The turns on screen, taken to fade out: the last few, at full opacity.
    fn snapshot(&mut self) -> (Vec<ChatMessageRow>, Docs, Vec<f32>) {
        let turns = switch::turns(&self.rows).len().min(switch::MAX_TURNS);
        (std::mem::take(&mut self.rows), std::mem::take(&mut self.docs), vec![1.; turns])
    }

    fn new_chat(&mut self, cx: &mut Context<Self>) {
        self.switch_to(None, cx);
    }

    fn open_chat(&mut self, id: i64, cx: &mut Context<Self>) {
        self.switch_to(Some(id), cx);
    }

    fn delete_chat(&mut self, id: i64, cx: &mut Context<Self>) {
        if self.generation.as_ref().is_some_and(|g| g.chat_id == id) {
            self.generation = None;
            self.ticker = None;
        }
        if let Err(e) = self.st.store.delete_chat(id) {
            tracing::warn!("could not delete chat {id}: {e}");
            self.fail(Tr::ChatSaveFailed, cx);
            return;
        }
        self.menu = None;
        if self.current == Some(id) {
            self.switch_to(None, cx);
        }
        self.reload_sessions();
        cx.notify();
    }

    fn rename_chat(&mut self, id: i64, title: &str, cx: &mut Context<Self>) {
        let title = title.trim();
        if !title.is_empty()
            && let Err(e) = self.st.store.rename_chat(id, title)
        {
            tracing::warn!("could not rename chat {id}: {e}");
            self.fail(Tr::ChatSaveFailed, cx);
        }
        self.rename = None;
        self.reload_sessions();
        cx.notify();
    }

    fn can_send(&self, cx: &App) -> bool {
        !self.generating() && says_something(&self.composer.read(cx).value(), &self.pending, &self.linked)
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send(cx) {
            return;
        }
        let text = self.composer.read(cx).value().to_string();
        // A meeting that stays linked says what was said up to this message.
        self.refresh_linked();
        let attachments = self.pending.clone();
        let ts = now();
        let chat_id = match self.current {
            Some(id) => id,
            None => {
                let title = chat::title_from(&text, &attachments).unwrap_or_default();
                match self.st.store.create_chat(&title, ts) {
                    Ok(id) => {
                        self.current = Some(id);
                        self.draft_open = false;
                        id
                    }
                    Err(e) => {
                        tracing::warn!("could not create a chat: {e}");
                        self.fail(Tr::ChatSaveFailed, cx);
                        return;
                    }
                }
            }
        };
        let message = NewChatMessage {
            author: Author::User,
            content: text.trim(),
            state: MessageState::Done,
            attachments: &attachments,
            model: None,
            ts,
        };
        match self.st.store.add_chat_message(chat_id, &message) {
            Ok(id) => self.push_row(ChatMessageRow {
                id,
                author: Author::User,
                content: text.trim().to_owned(),
                state: MessageState::Done,
                error: None,
                attachments,
                model: None,
                ts,
            }),
            Err(e) => {
                tracing::warn!("could not save a chat message: {e}");
                self.fail(Tr::ChatSaveFailed, cx);
                return;
            }
        }
        let linked = &self.linked;
        self.pending.retain(|a| is_linked(linked, a));
        self.composer.update(cx, |state, cx| state.set_value("", window, cx));
        self.reload_sessions();
        self.begin_reply(chat_id, cx);
    }

    fn push_row(&mut self, row: ChatMessageRow) {
        self.docs.add(&row);
        self.rows.push(row);
    }

    /// Adds the reply's row and starts the request for the conversation as it stands.
    fn begin_reply(&mut self, chat_id: i64, cx: &mut Context<Self>) {
        match generation::begin(&self.st, chat_id, &self.rows) {
            Ok((row, generation)) => {
                self.push_row(row);
                self.generation = Some(generation);
                self.scroll.scroll_to_bottom();
                self.watch_generation(cx);
                cx.notify();
            }
            Err(e) => {
                tracing::warn!("could not save a chat reply: {e}");
                self.fail(Tr::ChatSaveFailed, cx);
            }
        }
    }

    fn watch_generation(&mut self, cx: &mut Context<Self>) {
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(STREAM_FRAME).await;
                let keep = this.update(cx, |page, cx| page.poll_generation(cx));
                if !keep.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    /// `true` while the reply is still being written.
    fn poll_generation(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(generation) = &mut self.generation else { return false };
        let id = generation.message_id;
        if let Some(text) = generation.grown() {
            if let Some(doc) = self.docs.replies.get_mut(&id) {
                Rc::make_mut(doc).update(&text);
            }
            if let Some(row) = self.rows.iter_mut().find(|r| r.id == id) {
                row.content = text;
            }
        }
        let finished = generation.finished();
        if let Some(Finished { content, state, error }) = finished {
            if let Some(row) = self.rows.iter_mut().find(|r| r.id == id) {
                row.content.clone_from(&content);
                row.state = state;
                row.error = error;
            }
            self.docs.replies.insert(id, Rc::new(reply_document(id, &content)));
            self.generation = None;
            self.reload_sessions();
            cx.notify();
            return false;
        }
        cx.notify();
        true
    }

    fn stop(&mut self) {
        if let Some(generation) = &self.generation {
            generation.stop();
        }
    }

    /// Replaces the last reply, kept after a stop or a failure, with a new one.
    fn retry(&mut self, cx: &mut Context<Self>) {
        if self.generating() {
            return;
        }
        let Some(chat_id) = self.current else { return };
        let Some(last) = self.rows.last() else { return };
        if last.author != Author::Assistant || !matches!(last.state, MessageState::Stopped | MessageState::Failed) {
            return;
        }
        if let Err(e) = self.st.store.delete_chat_message(last.id) {
            tracing::warn!("could not remove a chat reply: {e}");
            self.fail(Tr::ChatSaveFailed, cx);
            return;
        }
        let id = last.id;
        self.rows.pop();
        self.docs.replies.remove(&id);
        self.begin_reply(chat_id, cx);
    }

    fn add_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: None });
        let max_bytes = self.model_facts().limits.file_bytes;
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = result.await else { return };
            for path in paths {
                let read = cx.background_executor().spawn(async move { chat::read_text_file(&path, max_bytes) }).await;
                let done = this.update(cx, |page, cx| page.attach_file(read, cx));
                if done.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn attach_file(&mut self, read: Result<Attachment, FileError>, cx: &mut Context<Self>) {
        match read {
            Ok(file) => {
                self.pending.push(file);
                self.notice = None;
                cx.notify();
            }
            Err(FileError::TooLarge) => {
                let lang = self.lang();
                let limit = files::size_label(self.model_facts().limits.file_bytes);
                self.notice = Some(fmt::chat_file_too_large(lang, &limit));
                cx.notify();
            }
            Err(FileError::NotText) => self.fail(Tr::ChatFileNotText, cx),
            Err(FileError::Unreadable) => self.fail(Tr::ChatFileUnreadable, cx),
        }
    }

    fn remove_pending(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.pending.len() {
            if let Attachment::Meeting { transcript_id, .. } = self.pending.remove(index) {
                self.linked.retain(|id| *id != transcript_id);
            }
            cx.notify();
        }
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let meetings = self.st.store.list_transcripts().unwrap_or_else(|e| {
            tracing::warn!("could not list transcripts: {e}");
            Vec::new()
        });
        let attached = self
            .pending
            .iter()
            .filter_map(|a| match a {
                Attachment::Meeting { transcript_id, .. } => Some(*transcript_id),
                Attachment::File { .. } => None,
            })
            .collect();
        self.picker = Some(picker::Picker::new(meetings, attached, self.lang(), window, cx));
        cx.notify();
    }

    /// Meetings already attached stay as they are; the unticked are dropped and the newly ticked are read now.
    fn confirm_picker(&mut self, cx: &mut Context<Self>) {
        let Some(picker) = self.picker.take() else { return };
        self.pending.retain(|a| match a {
            Attachment::Meeting { transcript_id, .. } => picker.selected.contains(transcript_id),
            Attachment::File { .. } => true,
        });
        self.linked.retain(|id| picker.selected.contains(id));
        let kept: Vec<i64> = self
            .pending
            .iter()
            .filter_map(|a| match a {
                Attachment::Meeting { transcript_id, .. } => Some(*transcript_id),
                Attachment::File { .. } => None,
            })
            .collect();
        let mut failed = false;
        for id in picker.selected.iter().filter(|id| !kept.contains(id)) {
            match self.meeting_attachment(*id) {
                Some(meeting) => {
                    self.pending.push(meeting);
                    if self.recording.is_some_and(|r| r.id == *id) {
                        self.linked.push(*id);
                    }
                }
                None => failed = true,
            }
        }
        if failed {
            self.fail(Tr::ChatMeetingUnreadable, cx);
        }
        cx.notify();
    }

    /// The meeting as it reads now: for the one being recorded, the closed paragraphs and the words still being
    /// heard, each with its time so an answer can say when something was said.
    fn meeting_attachment(&self, id: i64) -> Option<Attachment> {
        let status = self.st.transcription.status();
        let context = MeetingContext::read(&self.st.store, &status, id).ok().flatten()?;
        let lang = self.lang();
        let names = SpeakerNames { me: lang.tr(Tr::TranscriptionMe), others: lang.tr(Tr::TranscriptionOthers) };
        let text = if context.live {
            context.text(names, true, dito_platform::local_utc_offset_secs())
        } else {
            context.text(names, false, 0)
        };
        let title =
            if context.title.is_empty() { self.date_label()(context.started_ts) } else { context.title.clone() };
        Some(Attachment::Meeting {
            transcript_id: id,
            title,
            started_ts: context.started_ts,
            duration_ms: context.duration_ms,
            text,
        })
    }

    /// Reads every linked meeting again.
    fn refresh_linked(&mut self) {
        let fresh: Vec<Attachment> = self.linked.iter().filter_map(|id| self.meeting_attachment(*id)).collect();
        for latest in fresh {
            let Attachment::Meeting { transcript_id, .. } = &latest else { continue };
            if let Some(slot) = self
                .pending
                .iter_mut()
                .find(|a| matches!(a, Attachment::Meeting { transcript_id: id, .. } if id == transcript_id))
            {
                *slot = latest;
            }
        }
    }

    /// Continues a conversation the meeting notes started: the same chat, the meeting still linked for follow-ups, and
    /// the reply that is being written carried over.
    pub(crate) fn continue_conversation(&mut self, handoff: Handoff, cx: &mut Context<Self>) {
        self.switch_to(Some(handoff.chat_id), cx);
        let attached = self
            .pending
            .iter()
            .any(|a| matches!(a, Attachment::Meeting { transcript_id, .. } if *transcript_id == handoff.meeting_id));
        if !attached && let Some(meeting) = self.meeting_attachment(handoff.meeting_id) {
            self.pending.push(meeting);
        }
        if !self.linked.contains(&handoff.meeting_id) {
            self.linked.push(handoff.meeting_id);
        }
        if let Some(mut generation) = handoff.generation.borrow_mut().take() {
            generation.rewind();
            self.generation = Some(generation);
            self.watch_generation(cx);
        }
        cx.notify();
    }

    /// The window's width decides it, as the sidebar's rail does; the same hysteresis keeps a drag across the edge
    /// from flickering.
    fn follow_width(&mut self, window: &Window) {
        let width = f32::from(window.viewport_size().width);
        let compact = if self.compact { width < RAIL_EXPAND } else { width < RAIL_COLLAPSE };
        if compact != self.compact {
            self.compact = compact;
            self.drawer = false;
        }
    }
}

impl EventEmitter<ChatEvent> for ChatPage {}

impl Render for ChatPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ui::render_with_scope(self.motion.handle(), || self.view(window, cx))
    }
}

impl ChatPage {
    fn view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        self.follow_width(window);
        let c = Ctx::new(&self.st, cx);
        let p = c.p;
        if self.composer_lang != c.lang {
            self.composer_lang = c.lang;
            let placeholder = c.t(Tr::ChatPlaceholder);
            self.composer.update(cx, |state, cx| state.set_placeholder(placeholder, window, cx));
        }
        if self.generating() && self.at_bottom() {
            self.scroll.scroll_to_bottom();
        }
        if self.switching.as_ref().is_some_and(|s| s.anim.poses(s.anim.elapsed_ms(Instant::now())).is_none()) {
            self.switching = None;
        }
        if self.switching.is_some() {
            // A chat opens at its latest turn: the layout that swaps the rows in must still be asked for the bottom.
            self.scroll.scroll_to_bottom();
            window.request_animation_frame();
        }
        let main = self.main_column(&c, window, cx);
        let mut root = div()
            .size_full()
            .relative()
            .flex()
            .bg(p.bg)
            // The message field usually holds the focus, and its own Copy would answer first with nothing to copy.
            .capture_action(cx.listener(|_, _: &gpui_kit::base::input::Copy, window, cx| {
                if copy_selection(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(main);
        if !self.compact {
            root = root.child(sidebar::panel(self, &c, cx, false));
        }
        root.children(sidebar::drawer(self, &c, window, cx)).children(self.text_menu_view(&c, cx))
    }

    fn open_text_menu(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let text = selected_text(window, cx);
        if text.is_empty() {
            return;
        }
        self.text_menu = Some(TextMenu { at: ev.position, text });
        cx.notify();
    }

    fn text_menu_view(&self, c: &Ctx, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let menu = self.text_menu.as_ref()?;
        let p = c.p;
        let close = ui::cbk(cx, |page, _, cx| {
            page.text_menu = None;
            cx.notify();
        });
        let copy = ui::menu_row(ElementId::from("chat-text-menu-copy"), &p)
            .on_click(ui::click_cb(ui::cbk(cx, |page, _, cx| {
                if let Some(menu) = page.text_menu.take() {
                    cx.write_to_clipboard(ClipboardItem::new_string(menu.text));
                }
                cx.notify();
            })))
            .child(ui::text(c.t(Tr::HudCopy), 13., FontWeight::NORMAL, p.text).line_height(relative(1.)));
        let panel = ui::menu_panel(ElementId::from("chat-text-menu"), &p, close).w(px(160.)).child(copy);
        Some(deferred(anchored().position(menu.at).snap_to_window_with_margin(px(8.)).child(panel)).with_priority(2))
    }

    fn main_column(&mut self, c: &Ctx, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = c.p;
        let toolbar = self.toolbar(c, cx);
        let body = messages::viewport(self, c, cx);
        let banner = self.notice.clone().map(|message| {
            ui::dismissible_banner(
                &p,
                "chat-notice-close",
                message,
                c.t(Tr::HudClose),
                ui::cbk(cx, |page, _, cx| {
                    page.notice = None;
                    cx.notify();
                }),
            )
        });
        div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .relative()
            .flex()
            .flex_col()
            .px(px(PAGE_PAD_X))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::open_text_menu))
            .child(ui::drag_area("chat-drag").absolute().top_0().left_0().right_0().h(px(TOOLBAR_TOP)))
            .child(div().h(px(TOOLBAR_TOP)).flex_none())
            .child(toolbar)
            .child(div().h(px(VIEWPORT_TOP_GAP)).flex_none())
            .child(body)
            .children(banner.map(|b| div().w_full().pb(px(12.)).child(b)))
            .child(composer::view(self, c, window, cx))
            .child(div().h(px(COMPOSER_BOTTOM)).flex_none())
    }

    fn toolbar(&self, c: &Ctx, cx: &mut Context<Self>) -> Div {
        let p = c.p;
        let mut bar = div()
            .h(px(TOOLBAR_H))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(12.))
            .child(ui::page_title(&p, c.t(Tr::NavChat)).line_height(px(TOOLBAR_H)).flex_1().min_w(px(0.)))
            .children(self.return_button(c, cx))
            .child(self.model_button(c, cx));
        if self.compact {
            bar = bar.child(sidebar::history_button(c, cx));
        }
        bar
    }

    /// The way back to the recording, in every conversation while a session records or is paused
    /// (`design:tools/chat`, 23.05.5). It leaves the attachments and the recording as they are.
    fn return_button(&self, c: &Ctx, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let recording = self.recording.filter(|r| r.can_return())?;
        let p = c.p;
        let id = ElementId::from("chat-return-to-recording");
        let label = c.t(Tr::ChatReturnToRecording);
        let dot = if recording.phase == dito_core::transcription::RecordingPhase::Paused { p.muted } else { p.danger };
        Some(
            div()
                .id(id.clone())
                .relative()
                .h(px(36.))
                .px(px(12.))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .rounded_full()
                .bg(p.input_bg)
                .border_1()
                .border_color(p.border_strong)
                .cursor_pointer()
                .role(Role::Button)
                .aria_label(label.clone())
                .on_hover(ui::hover_tracker(id.clone()))
                .on_click(ui::click_cb(ui::cbk(cx, |_, _, cx| cx.emit(ChatEvent::ReturnToRecording))))
                .child(ui::hover_fill(&id, None, p.seg))
                .child(div().size(px(7.)).flex_none().rounded_full().bg(dot))
                .child(ui::text(label, 13., FontWeight::MEDIUM, p.text).line_height(px(20.))),
        )
    }

    /// The chat model and where it runs: it opens Settings at its card, and there is no dropdown.
    fn model_button(&self, c: &Ctx, cx: &mut Context<Self>) -> impl IntoElement {
        let p = c.p;
        let id = ElementId::from("chat-model-button");
        let cfg = self.st.cfg.get();
        let local = cfg.chat_engine().source == Source::Local;
        let source = c.t(if local { Tr::ModelsLocal } else { Tr::ModelsProvider });
        div()
            .id(id.clone())
            .relative()
            .h(px(36.))
            .px(px(12.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(12.))
            .cursor_pointer()
            .on_hover(ui::hover_tracker(id.clone()))
            .on_click(ui::click_cb(ui::cbk(cx, |page, _, cx| page.open_model_settings(cx))))
            .child(ui::hover_fill(&id, Some(12.), p.seg))
            .child(ui::text(self.model_label(), 13., FontWeight::MEDIUM, p.text).line_height(px(18.)))
            .child(ui::source_label(&p, local, source))
    }
}

fn is_linked(linked: &[i64], attachment: &Attachment) -> bool {
    matches!(attachment, Attachment::Meeting { transcript_id, .. } if linked.contains(transcript_id))
}

/// Whether a message would carry anything new. A linked meeting comes along with a message and is none by itself.
fn says_something(text: &str, pending: &[Attachment], linked: &[i64]) -> bool {
    !text.trim().is_empty() || pending.iter().any(|a| !is_linked(linked, a))
}

/// Takes the linked meetings that a message in `rows` carries out of the composer. What was never sent stays.
fn unlink_sent(rows: &[ChatMessageRow], pending: &mut Vec<Attachment>, linked: &mut Vec<i64>) {
    let (sent, unsent): (Vec<i64>, Vec<i64>) =
        linked.iter().partition(|id| rows.iter().flat_map(|row| &row.attachments).any(|a| is_linked(&[**id], a)));
    pending.retain(|a| !is_linked(&sent, a));
    *linked = unsent;
}

fn selected_text(window: &mut Window, cx: &mut App) -> String {
    gpui_kit::base::TextSelection::selected_text(window, cx).trim().to_owned()
}

fn copy_selection(window: &mut Window, cx: &mut App) -> bool {
    let text = selected_text(window, cx);
    if text.is_empty() {
        return false;
    }
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    true
}

#[cfg(test)]
mod tests {
    use dito_core::store::{Attachment, Author, ChatMessageRow, MessageState};

    use super::{says_something, unlink_sent};

    fn meeting(transcript_id: i64) -> Attachment {
        Attachment::Meeting {
            transcript_id,
            title: String::new(),
            started_ts: 0,
            duration_ms: None,
            text: String::new(),
        }
    }

    fn file() -> Attachment {
        Attachment::File { name: "a.md".into(), bytes: 1, text: "a".into() }
    }

    fn sent(attachments: Vec<Attachment>) -> ChatMessageRow {
        ChatMessageRow {
            id: 1,
            author: Author::User,
            content: String::new(),
            state: MessageState::Done,
            error: None,
            attachments,
            model: None,
            ts: 0,
        }
    }

    #[test]
    fn leaving_a_chat_drops_its_linked_meeting_and_keeps_what_was_never_sent() {
        let mut pending = vec![meeting(1), file(), meeting(2), meeting(3)];
        let mut linked = vec![1, 2];
        unlink_sent(&[sent(vec![meeting(1), meeting(3)])], &mut pending, &mut linked);
        assert_eq!(pending, [file(), meeting(2), meeting(3)], "3 was attached again and is not linked");
        assert_eq!(linked, [2]);
    }

    #[test]
    fn a_linked_meeting_alone_is_nothing_to_send() {
        assert!(!says_something(" \n", &[], &[]));
        assert!(!says_something("", &[meeting(1)], &[1]));
        assert!(says_something("", &[meeting(1)], &[]));
        assert!(says_something("", &[meeting(1), file()], &[1]));
        assert!(says_something("hi", &[meeting(1)], &[1]));
    }
}
