//! Release notes Markdown in the compact reply typography of `design:settings/updater/release-notes`: paragraphs,
//! three heading sizes, lists, bold, italic, inline code and links. HTML is dropped.

use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd, TextMergeStream};

use crate::{Palette, Script, selectable_runs};

const BODY_SIZE: f32 = 12.5;
const BODY_LINE: f32 = 19.;
const BLOCK_GAP: f32 = 8.;
const ITEM_GAP: f32 = 4.;
const BULLET: f32 = 5.;
const BULLET_GAP: f32 = 10.;
const ORDINAL_W: f32 = 18.;
const ORDINAL_GAP: f32 = 6.;
const CODE_FONT: &str = "Menlo";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoteStyle {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteSpan {
    pub text: String,
    pub style: NoteStyle,
    /// Set only for a URL the caller allows; any other link is plain text.
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteBlock {
    Paragraph(Vec<NoteSpan>),
    Heading { level: u8, spans: Vec<NoteSpan> },
    List { start: Option<u64>, items: Vec<Vec<NoteBlock>> },
}

/// Parses `src` into blocks. `allow_link` decides which URLs become links, explicit or bare; the rest stay text.
pub fn parse_markdown_notes(src: &str, allow_link: &dyn Fn(&str) -> bool) -> Vec<NoteBlock> {
    let mut b = Builder {
        stack: vec![Frame::Blocks(Vec::new())],
        bold: 0,
        italic: 0,
        link: None,
        in_code_block: false,
        allow_link,
    };
    // The parser splits text at every byte that might open emphasis or a link; merged, a bare URL stays one piece.
    for event in TextMergeStream::new(Parser::new_ext(src, Options::empty())) {
        match event {
            Event::Start(tag) => b.start(tag),
            Event::End(end) => b.end(end),
            Event::Text(text) => b.push_text(&text, b.in_code_block),
            Event::Code(text) => b.push_text(&text, true),
            Event::SoftBreak | Event::HardBreak => b.push_text("\n", b.in_code_block),
            Event::Rule => b.flush_implicit(),
            _ => {}
        }
    }
    b.flush_implicit();
    match b.stack.into_iter().next() {
        Some(Frame::Blocks(blocks)) => blocks,
        _ => Vec::new(),
    }
}

enum Frame {
    Blocks(Vec<NoteBlock>),
    Spans(Vec<NoteSpan>),
    Items { start: Option<u64>, items: Vec<Vec<NoteBlock>> },
}

struct LinkFrame {
    dest: String,
    allowed: bool,
}

struct Builder<'a> {
    stack: Vec<Frame>,
    bold: u8,
    italic: u8,
    link: Option<LinkFrame>,
    in_code_block: bool,
    allow_link: &'a dyn Fn(&str) -> bool,
}

impl Builder<'_> {
    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => self.stack.push(Frame::Spans(Vec::new())),
            Tag::Heading { .. } => {
                self.flush_implicit();
                self.stack.push(Frame::Spans(Vec::new()));
            }
            Tag::CodeBlock(_) => {
                self.flush_implicit();
                self.in_code_block = true;
                self.stack.push(Frame::Spans(Vec::new()));
            }
            Tag::BlockQuote(_) | Tag::HtmlBlock => self.flush_implicit(),
            Tag::List(start) => {
                self.flush_implicit();
                self.stack.push(Frame::Items { start, items: Vec::new() });
            }
            Tag::Item => self.stack.push(Frame::Blocks(Vec::new())),
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Link { dest_url, .. } => {
                let allowed = (self.allow_link)(&dest_url);
                self.link = Some(LinkFrame { dest: dest_url.into_string(), allowed });
            }
            _ => {}
        }
    }

    fn end(&mut self, end: TagEnd) {
        match end {
            TagEnd::Paragraph => self.close_paragraph(),
            TagEnd::Heading(level) => {
                let spans = self.pop_spans();
                self.push_block(NoteBlock::Heading { level: heading_level(level), spans });
            }
            TagEnd::CodeBlock => {
                self.in_code_block = false;
                self.close_paragraph();
            }
            TagEnd::BlockQuote(_) => self.flush_implicit(),
            TagEnd::List(_) => {
                if let Some(Frame::Items { start, items }) = self.stack.pop()
                    && !items.is_empty()
                {
                    self.push_block(NoteBlock::List { start, items });
                }
            }
            TagEnd::Item => {
                self.flush_implicit();
                let blocks = match self.stack.pop() {
                    Some(Frame::Blocks(blocks)) => blocks,
                    _ => Vec::new(),
                };
                if let Some(Frame::Items { items, .. }) = self.stack.last_mut()
                    && !blocks.is_empty()
                {
                    items.push(blocks);
                }
            }
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Link => self.link = None,
            _ => {}
        }
    }

    fn push_text(&mut self, text: &str, code: bool) {
        if matches!(self.stack.last(), Some(Frame::Blocks(_))) {
            // Tight list items carry their words without a paragraph around them.
            self.stack.push(Frame::Spans(Vec::new()));
        }
        let style = NoteStyle { bold: self.bold > 0, italic: self.italic > 0, code };
        let Some(Frame::Spans(spans)) = self.stack.last_mut() else { return };
        if let Some(link) = &self.link {
            if !link.allowed {
                merge(spans, text, style, None);
            } else if text == link.dest {
                merge(spans, &link_label(text), style, Some(&link.dest));
            } else {
                merge(spans, text, style, Some(&link.dest));
            }
            return;
        }
        if code {
            merge(spans, text, style, None);
            return;
        }
        let mut at = 0;
        for range in bare_urls(text) {
            merge(spans, &text[at..range.start], style, None);
            let url = &text[range.clone()];
            if (self.allow_link)(url) {
                merge(spans, &link_label(url), style, Some(url));
            } else {
                merge(spans, url, style, None);
            }
            at = range.end;
        }
        merge(spans, &text[at..], style, None);
    }

    /// Closes the implicit paragraph of a tight list item that a block-level event interrupts.
    fn flush_implicit(&mut self) {
        if matches!(self.stack.last(), Some(Frame::Spans(_)))
            && matches!(self.stack.iter().rev().nth(1), Some(Frame::Blocks(_)))
        {
            self.close_paragraph();
        }
    }

    fn close_paragraph(&mut self) {
        let spans = self.pop_spans();
        self.push_block(NoteBlock::Paragraph(spans));
    }

    fn pop_spans(&mut self) -> Vec<NoteSpan> {
        match self.stack.pop() {
            Some(Frame::Spans(spans)) => trimmed(spans),
            Some(other) => {
                self.stack.push(other);
                Vec::new()
            }
            None => Vec::new(),
        }
    }

    fn push_block(&mut self, block: NoteBlock) {
        let empty = match &block {
            NoteBlock::Paragraph(spans) | NoteBlock::Heading { spans, .. } => spans.is_empty(),
            NoteBlock::List { items, .. } => items.is_empty(),
        };
        if let (false, Some(Frame::Blocks(blocks))) = (empty, self.stack.last_mut()) {
            blocks.push(block);
        }
    }
}

fn merge(spans: &mut Vec<NoteSpan>, text: &str, style: NoteStyle, link: Option<&str>) {
    if text.is_empty() {
        return;
    }
    match spans.last_mut() {
        Some(last) if last.style == style && last.link.as_deref() == link => last.text.push_str(text),
        _ => spans.push(NoteSpan { text: text.to_owned(), style, link: link.map(str::to_owned) }),
    }
}

/// Drops the line breaks and spaces that dropped HTML or a code fence leave at either end.
fn trimmed(mut spans: Vec<NoteSpan>) -> Vec<NoteSpan> {
    if let Some(first) = spans.first_mut() {
        first.text = first.text.trim_start_matches(['\n', ' ']).to_owned();
    }
    if let Some(last) = spans.last_mut() {
        last.text = last.text.trim_end_matches(['\n', ' ']).to_owned();
    }
    spans.retain(|span| !span.text.is_empty());
    spans
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        _ => 3,
    }
}

/// Byte ranges of the bare `https://` URLs in `text`. A URL ends at whitespace or the first non-ASCII character, and
/// sentence punctuation or an unmatched closing parenthesis or bracket at its end stays outside.
fn bare_urls(text: &str) -> Vec<Range<usize>> {
    const SCHEME: &str = "https://";
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find(SCHEME) {
        let start = from + offset;
        let glued = text[..start].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric());
        let len = text[start..]
            .find(|c: char| c.is_whitespace() || !c.is_ascii() || matches!(c, '<' | '>' | '"' | '`'))
            .unwrap_or(text.len() - start);
        let mut url = &text[start..start + len];
        loop {
            let trimmed = url.trim_end_matches(['.', ',', ':', ';', '!', '?', '\'', '*', '_']);
            let trimmed = [('(', ')'), ('[', ']')]
                .into_iter()
                .find_map(|(open, close)| {
                    let inner = trimmed.strip_suffix(close)?;
                    (trimmed.matches(open).count() < trimmed.matches(close).count()).then_some(inner)
                })
                .unwrap_or(trimmed);
            if trimmed.len() == url.len() {
                break;
            }
            url = trimmed;
        }
        if !glued && url.len() > SCHEME.len() {
            found.push(start..start + url.len());
        }
        from = start + len.max(SCHEME.len());
    }
    found
}

/// What a link whose text is its own URL shows: `#N` for a GitHub pull request, `from...to` for a compare view, and
/// the URL itself otherwise.
fn link_label(url: &str) -> String {
    pull_request_label(url).or_else(|| compare_label(url)).unwrap_or_else(|| url.to_owned())
}

/// The path of a `https://github.com/<owner>/<repo>/<kind>/...` URL after `<kind>/`, without query or fragment.
fn github_path<'a>(url: &'a str, kind: &str) -> Option<&'a str> {
    let path = url.strip_prefix("https://github.com/")?;
    let path = path.split(['?', '#']).next()?;
    let mut parts = path.splitn(4, '/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    (!owner.is_empty() && !repo.is_empty() && parts.next()? == kind).then_some(())?;
    parts.next().map(|rest| rest.trim_end_matches('/')).filter(|rest| !rest.is_empty())
}

fn pull_request_label(url: &str) -> Option<String> {
    let rest = github_path(url, "pull")?;
    let number = rest.split('/').next()?;
    (!number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())).then(|| format!("#{number}"))
}

fn compare_label(url: &str) -> Option<String> {
    let range = github_path(url, "compare")?;
    let (from, to) = range.split_once("...")?;
    (!from.is_empty() && !to.is_empty()).then(|| range.to_owned())
}

/// Opens a clicked link; the caller decides how, after its own checks.
pub type OpenLink = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// The notes as elements on a `p.sub` surface. `id` must be unique in the window; each text element extends it.
pub fn markdown_notes(id: impl Into<ElementId>, blocks: &[NoteBlock], p: &Palette, open: OpenLink) -> Div {
    let mut next = 0;
    column(&id.into(), &mut next, blocks, p, &open)
}

fn column(id: &ElementId, next: &mut usize, blocks: &[NoteBlock], p: &Palette, open: &OpenLink) -> Div {
    let mut column = div().w_full().flex().flex_col();
    let mut prev: Option<&NoteBlock> = None;
    for block in blocks {
        let gap = prev.map_or(0., |prev| gap_between(prev, block));
        column = column.child(div().w_full().pt(px(gap)).child(block_view(id, next, block, p, open)));
        prev = Some(block);
    }
    column
}

struct HeadingMetrics {
    size: f32,
    line: f32,
    top: f32,
    bottom: f32,
}

fn heading_metrics(level: u8) -> HeadingMetrics {
    match level {
        1 => HeadingMetrics { size: 13.5, line: 20., top: 8., bottom: 6. },
        2 => HeadingMetrics { size: 13., line: 20., top: 8., bottom: 6. },
        _ => HeadingMetrics { size: 12.5, line: BODY_LINE, top: 6., bottom: 4. },
    }
}

fn gap_between(prev: &NoteBlock, next: &NoteBlock) -> f32 {
    match (prev, next) {
        (NoteBlock::Heading { level, .. }, _) => heading_metrics(*level).bottom,
        (_, NoteBlock::Heading { level, .. }) => heading_metrics(*level).top,
        _ => BLOCK_GAP,
    }
}

fn block_view(id: &ElementId, next: &mut usize, block: &NoteBlock, p: &Palette, open: &OpenLink) -> AnyElement {
    match block {
        NoteBlock::Paragraph(spans) => {
            inline(id, next, spans, p, open, BODY_SIZE, BODY_LINE, FontWeight::NORMAL).into_any_element()
        }
        NoteBlock::Heading { level, spans } => {
            let m = heading_metrics(*level);
            inline(id, next, spans, p, open, m.size, m.line, FontWeight::BOLD).into_any_element()
        }
        NoteBlock::List { start, items } => list(id, next, *start, items, p, open).into_any_element(),
    }
}

fn list(
    id: &ElementId,
    next: &mut usize,
    start: Option<u64>,
    items: &[Vec<NoteBlock>],
    p: &Palette,
    open: &OpenLink,
) -> Div {
    let mut rows = div().w_full().flex().flex_col().gap(px(ITEM_GAP));
    for (i, item) in items.iter().enumerate() {
        let (marker, gap) = match start {
            Some(first) => (
                div()
                    .min_w(px(ORDINAL_W))
                    .flex_none()
                    .font_family(Script::Latin.family())
                    .text_size(px(BODY_SIZE))
                    .line_height(px(BODY_LINE))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.accent_text)
                    .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
                    .child(format!("{}.", first + i as u64)),
                ORDINAL_GAP,
            ),
            None => (
                div()
                    .w(px(BULLET))
                    .pt(px((BODY_LINE - BULLET) / 2.))
                    .flex_none()
                    .child(div().size(px(BULLET)).rounded_full().bg(p.accent)),
                BULLET_GAP,
            ),
        };
        rows = rows.child(
            div()
                .w_full()
                .flex()
                .items_start()
                .gap(px(gap))
                .child(marker)
                .child(div().flex_1().min_w(px(0.)).child(column(id, next, item, p, open))),
        );
    }
    rows
}

/// Only Helvetica Neue, the Cyrillic face, has a true italic; the bundled faces fall back to their upright style.
fn has_italic(script: Script) -> bool {
    script == Script::Cyrillic
}

#[allow(clippy::too_many_arguments)]
fn inline(
    id: &ElementId,
    next: &mut usize,
    spans: &[NoteSpan],
    p: &Palette,
    open: &OpenLink,
    size: f32,
    line: f32,
    weight: FontWeight,
) -> Div {
    let element_id = ElementId::from((id.clone(), SharedString::from(format!("t{next}"))));
    *next += 1;
    let mut text = String::new();
    let mut runs = Vec::new();
    let mut ranges = Vec::new();
    let mut urls = Vec::new();
    for span in spans {
        let start = text.len();
        text.push_str(&span.text);
        let script = Script::of(&span.text);
        let mut face = font(if span.style.code { CODE_FONT } else { script.family() });
        face.weight = if span.style.bold { FontWeight::BOLD } else { weight };
        if span.style.italic && !span.style.code && has_italic(script) {
            face.style = FontStyle::Italic;
        }
        let color = if span.link.is_some() { p.accent_text } else { p.text };
        runs.push(TextRun {
            len: span.text.len(),
            font: face,
            color,
            background_color: span.style.code.then_some(p.border),
            underline: span.link.is_some().then_some(UnderlineStyle {
                thickness: px(1.),
                color: Some(color),
                wavy: false,
            }),
            strikethrough: None,
        });
        if let Some(url) = &span.link {
            ranges.push(start..text.len());
            urls.push(url.clone());
        }
    }
    let base = div().w_full().text_size(px(size)).line_height(px(line)).text_color(p.text);
    if ranges.is_empty() {
        return base.child(selectable_runs(p, element_id, text, runs));
    }
    let open = open.clone();
    base.child(
        InteractiveText::new(element_id, StyledText::new(text).with_runs(runs))
            .on_click(ranges, move |ix, window, cx| open(&urls[ix], window, cx)),
    )
}

#[cfg(test)]
mod tests {
    use super::{NoteBlock, NoteSpan, NoteStyle, bare_urls, link_label, parse_markdown_notes};

    fn https(url: &str) -> bool {
        url.starts_with("https://") && url.len() > "https://".len()
    }

    fn parse(src: &str) -> Vec<NoteBlock> {
        parse_markdown_notes(src, &https)
    }

    fn plain(text: &str) -> NoteSpan {
        NoteSpan { text: text.into(), style: NoteStyle::default(), link: None }
    }

    fn link(text: &str, url: &str) -> NoteSpan {
        NoteSpan { text: text.into(), style: NoteStyle::default(), link: Some(url.into()) }
    }

    const PR: &str = "https://github.com/fang2hou/dito/pull/242";
    const COMPARE: &str = "https://github.com/fang2hou/dito/compare/v1.0.0-alpha.243...v1.0.0-alpha.244";

    #[test]
    fn github_links_shorten_and_others_keep_their_url() {
        assert_eq!(link_label(PR), "#242");
        assert_eq!(link_label(&format!("{PR}/files#diff")), "#242");
        assert_eq!(link_label(COMPARE), "v1.0.0-alpha.243...v1.0.0-alpha.244");
        for kept in [
            "https://github.com/fang2hou/dito/pull/abc",
            "https://github.com/fang2hou/dito/compare/main",
            "https://github.com/fang2hou/dito/compare/...",
            "https://github.com/fang2hou/dito/compare/v1.0...",
            "https://github.com/fang2hou/dito/compare/...v1.0",
            "https://github.com/fang2hou/dito/releases/tag/v1.0.0",
            "https://example.com/fang2hou/dito/pull/1",
            "https://github.com//dito/pull/1",
        ] {
            assert_eq!(link_label(kept), kept);
        }
    }

    #[test]
    fn bare_urls_stop_before_trailing_punctuation() {
        let found = |text: &str| bare_urls(text).into_iter().map(|r| text[r].to_owned()).collect::<Vec<_>>();
        assert_eq!(found("see https://a.example/x."), ["https://a.example/x"]);
        assert_eq!(found("(https://a.example/x)"), ["https://a.example/x"]);
        assert_eq!(found("https://a.example/wiki/A_(b)"), ["https://a.example/wiki/A_(b)"]);
        assert_eq!(found("https://a.example/x、次"), ["https://a.example/x"]);
        assert_eq!(found("a https://x.example b https://y.example"), ["https://x.example", "https://y.example"]);
        assert!(found("xhttps://a.example").is_empty());
        assert!(found("https:// alone").is_empty());
        assert!(found("http://a.example").is_empty());
    }

    #[test]
    fn a_github_release_body_parses_into_blocks() {
        let body = format!(
            "<!-- Release notes generated -->\n## What's Changed\n### Updater\n* fix(updater): follow the offer by @fang2hou in {PR}\n* Render **bold**, *italic* and `dito-updater`\n\n1. Verify\n2. Swap\n\n**Full Changelog**: {COMPARE}"
        );
        let blocks = parse(&body);
        let bold = NoteStyle { bold: true, ..NoteStyle::default() };
        let italic = NoteStyle { italic: true, ..NoteStyle::default() };
        let code = NoteStyle { code: true, ..NoteStyle::default() };
        assert_eq!(
            blocks,
            [
                NoteBlock::Heading { level: 2, spans: vec![plain("What's Changed")] },
                NoteBlock::Heading { level: 3, spans: vec![plain("Updater")] },
                NoteBlock::List {
                    start: None,
                    items: vec![
                        vec![NoteBlock::Paragraph(vec![
                            plain("fix(updater): follow the offer by @fang2hou in "),
                            link("#242", PR),
                        ])],
                        vec![NoteBlock::Paragraph(vec![
                            plain("Render "),
                            NoteSpan { text: "bold".into(), style: bold, link: None },
                            plain(", "),
                            NoteSpan { text: "italic".into(), style: italic, link: None },
                            plain(" and "),
                            NoteSpan { text: "dito-updater".into(), style: code, link: None },
                        ])],
                    ],
                },
                NoteBlock::List {
                    start: Some(1),
                    items: vec![
                        vec![NoteBlock::Paragraph(vec![plain("Verify")])],
                        vec![NoteBlock::Paragraph(vec![plain("Swap")])],
                    ],
                },
                NoteBlock::Paragraph(vec![
                    NoteSpan { text: "Full Changelog".into(), style: bold, link: None },
                    plain(": "),
                    link("v1.0.0-alpha.243...v1.0.0-alpha.244", COMPARE),
                ]),
            ]
        );
    }

    #[test]
    fn only_allowed_links_are_clickable() {
        assert_eq!(
            parse("[docs](http://a.example) and [site](https://a.example) and <https://b.example>"),
            [NoteBlock::Paragraph(vec![
                plain("docs and "),
                link("site", "https://a.example"),
                plain(" and "),
                link("https://b.example", "https://b.example"),
            ])]
        );
        assert_eq!(parse("[pr](javascript:alert(1))"), [NoteBlock::Paragraph(vec![plain("pr")])]);
        assert_eq!(
            parse("`https://a.example`")[0],
            NoteBlock::Paragraph(vec![NoteSpan {
                text: "https://a.example".into(),
                style: NoteStyle { code: true, ..NoteStyle::default() },
                link: None,
            }])
        );
    }

    #[test]
    fn urls_with_markdown_punctuation_stay_whole() {
        for url in [
            "https://a.example/wiki/A_(b)",
            "https://example.com/~user/notes",
            "https://example.com/api?ids[0]=1",
            "https://a.example/x?a=1&amp;b=2",
        ] {
            let shown = url.replace("&amp;", "&");
            assert_eq!(parse(url), [NoteBlock::Paragraph(vec![link(&shown, &shown)])], "{url}");
        }
        let pr = "https://github.com/org/_repo/pull/42";
        assert_eq!(parse(pr), [NoteBlock::Paragraph(vec![link("#42", pr)])]);
        assert_eq!(parse(&format!("[{pr}]({pr})")), [NoteBlock::Paragraph(vec![link("#42", pr)])]);
        assert_eq!(
            parse("[https://a.example/x]"),
            [NoteBlock::Paragraph(vec![plain("["), link("https://a.example/x", "https://a.example/x"), plain("]"),])]
        );
    }

    #[test]
    fn nested_emphasis_keeps_its_style_to_the_outer_end() {
        let italic = NoteStyle { italic: true, ..NoteStyle::default() };
        let bold = NoteStyle { bold: true, ..NoteStyle::default() };
        let span = |text: &str, style| NoteSpan { text: text.into(), style, link: None };
        assert_eq!(
            parse("*outer _inner_ tail* end"),
            [NoteBlock::Paragraph(vec![span("outer inner tail", italic), plain(" end"),])]
        );
        assert_eq!(parse("**outer __inner__ tail**"), [NoteBlock::Paragraph(vec![span("outer inner tail", bold)])]);
        assert_eq!(parse("~~gone~~"), [NoteBlock::Paragraph(vec![plain("~~gone~~")])], "no strikethrough");
    }

    #[test]
    fn soft_and_hard_breaks_become_line_breaks() {
        assert_eq!(parse("one\ntwo  \nthree\\\nfour"), [NoteBlock::Paragraph(vec![plain("one\ntwo\nthree\nfour")])]);
    }

    #[test]
    fn html_is_dropped_and_nested_lists_stay_nested() {
        assert_eq!(
            parse("<details>\n<summary>x</summary>\n</details>\n\nText <b>bold</b>"),
            [NoteBlock::Paragraph(vec![plain("Text bold")])]
        );
        let nested = parse("- outer\n  - inner");
        let NoteBlock::List { items, .. } = &nested[0] else { panic!("{nested:?}") };
        assert_eq!(items[0][0], NoteBlock::Paragraph(vec![plain("outer")]));
        assert!(matches!(items[0][1], NoteBlock::List { start: None, .. }));
        assert!(parse("").is_empty());
    }
}
