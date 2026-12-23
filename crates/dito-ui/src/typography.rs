use std::cell::{Cell, RefCell};
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::Palette;

pub fn is_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c,
            '\u{1100}'..='\u{11ff}'
                | '\u{3000}'..='\u{9fff}'
                | '\u{ac00}'..='\u{d7af}'
                | '\u{ff00}'..='\u{ffef}'
        )
    })
}

fn is_cyrillic(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\u{0400}'..='\u{052f}'))
}

/// The typeface family of each script, for one UI language. The default needs no font file besides the kit's Outfit: the
/// others ship with macOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiFonts {
    pub latin: &'static str,
    pub cyrillic: &'static str,
    pub hangul: &'static str,
    /// Kana and Han characters, whose shapes depend on the UI language.
    pub cjk: &'static str,
    pub mono: &'static str,
    /// For a window and its text fields, whose text can be in any script.
    pub primary: &'static str,
}

impl UiFonts {
    const SYSTEM: Self = Self {
        latin: "Outfit",
        cyrillic: "Helvetica Neue",
        hangul: "Apple SD Gothic Neo",
        cjk: "Hiragino Sans",
        mono: "Menlo",
        primary: "Hiragino Sans",
    };
}

impl Default for UiFonts {
    fn default() -> Self {
        Self::SYSTEM
    }
}

thread_local! {
    static UI_FONTS: Cell<UiFonts> = const { Cell::new(UiFonts::SYSTEM) };
}

/// Call it when the UI language changes, before the window that follows it renders.
pub fn set_ui_fonts(fonts: UiFonts) {
    UI_FONTS.set(fonts);
}

pub fn ui_fonts() -> UiFonts {
    UI_FONTS.get()
}

/// What a text's characters say about its typeface. Text that is drawn every frame keeps this instead of scanning
/// itself again; the family is still looked up per frame, because the CJK one follows the UI language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Script {
    Latin,
    Cyrillic,
    Hangul,
    Cjk,
}

impl Script {
    pub fn of(s: &str) -> Self {
        if is_cjk(s) {
            if s.chars().any(|c| matches!(c, '\u{ac00}'..='\u{d7af}' | '\u{1100}'..='\u{11ff}')) {
                return Self::Hangul;
            }
            return Self::Cjk;
        }
        if is_cyrillic(s) {
            return Self::Cyrillic;
        }
        Self::Latin
    }

    pub fn family(self) -> &'static str {
        let fonts = ui_fonts();
        match self {
            Self::Hangul => fonts.hangul,
            Self::Cjk => fonts.cjk,
            Self::Cyrillic => fonts.cyrillic,
            Self::Latin => fonts.latin,
        }
    }
}

pub fn family_for(s: &str) -> &'static str {
    Script::of(s).family()
}

pub fn text(s: impl Into<SharedString>, size: f32, weight: FontWeight, color: Hsla) -> Div {
    let s: SharedString = s.into();
    div().font_family(family_for(&s)).text_size(px(size)).font_weight(weight).text_color(color).child(s)
}

/// Bytes of text the private text system measures before it is replaced, each call counting `MEASURE_COST` more.
/// GPUI empties a layout cache only when its window finishes a frame, and this one has no window, so it would keep
/// every text, size and wrap width it has ever measured. A layout holds 24 bytes per glyph, which keeps the cache
/// within a few megabytes, while a screen that measures the same labels every frame reshapes them every few seconds.
const MEASURE_BUDGET: usize = 256 * 1024;
const MEASURE_COST: usize = 64;

thread_local! {
    static TEXT_SYSTEM: RefCell<Option<WindowTextSystem>> = const { RefCell::new(None) };
    static MEASURED: Cell<usize> = const { Cell::new(0) };
}

/// Called before a measurement borrows the text system, so no layout from the dropped cache is in use.
fn spend_measure_budget(s: &str) {
    let cost = s.len() + MEASURE_COST;
    let measured = MEASURED.get() + cost;
    if measured <= MEASURE_BUDGET {
        MEASURED.set(measured);
        return;
    }
    MEASURED.set(cost);
    TEXT_SYSTEM.with(|t| {
        if let Some(ts) = t.borrow_mut().as_mut() {
            *ts = WindowTextSystem::new(Arc::clone(ts));
        }
    });
}

pub(super) fn init_text_system(cx: &App) {
    TEXT_SYSTEM.with(|t| *t.borrow_mut() = Some(WindowTextSystem::new(cx.text_system().clone())));
}

/// Measured as the renderer will lay the text out.
pub fn text_width(s: &str, size: f32, weight: FontWeight) -> f32 {
    spend_measure_budget(s);
    TEXT_SYSTEM.with(|t| match t.borrow().as_ref() {
        Some(ts) => {
            let mut f = font(family_for(s));
            f.weight = weight;
            let run = TextRun {
                len: s.len(),
                font: f,
                color: hsla(0., 0., 0., 1.),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            f32::from(ts.shape_line(SharedString::from(s.to_string()), px(size), &[run], None).width)
        }
        None => s.chars().count() as f32 * size,
    })
}

/// How far below the top of a `line_height` box the renderer puts the baseline of `s`. Boxes centered on each other
/// do not line up text in different faces or sizes; offsetting each by the difference of these does.
///
/// Computed here rather than with `TextSystem::baseline_offset`: GPUI reports a font's descent as a negative number
/// but lays text out with its magnitude, so that helper adds the descent where the renderer subtracts it and lands too low
/// by `size * |descent|`.
pub fn baseline_in_line(s: &str, size: f32, weight: FontWeight, line_height: f32) -> f32 {
    TEXT_SYSTEM.with(|t| match t.borrow().as_ref() {
        Some(ts) => {
            let mut f = font(family_for(s));
            f.weight = weight;
            let id = ts.resolve_font(&f);
            let ascent = f32::from(ts.ascent(id, px(size)));
            let descent = f32::from(ts.descent(id, px(size))).abs();
            (line_height - ascent - descent) / 2. + ascent
        }
        None => (line_height - size) / 2. + size * 0.8,
    })
}

/// For windows that fit their text, where the height follows the line count.
pub fn text_lines(s: &str, family: impl Into<SharedString>, size: f32, weight: FontWeight, width: f32) -> usize {
    spend_measure_budget(s);
    TEXT_SYSTEM.with(|t| match t.borrow().as_ref() {
        Some(ts) => {
            let mut f = font(family);
            f.weight = weight;
            let run = TextRun {
                len: s.len(),
                font: f,
                color: hsla(0., 0., 0., 1.),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            ts.shape_text(SharedString::from(s.to_string()), px(size), &[run], Some(px(width)), None)
                .map_or(1, |lines| lines.iter().map(|line| line.wrap_boundaries.len() + 1).sum())
        }
        None => 1,
    })
}

/// One line as tall as its type: for labels a control centers itself.
pub fn label(s: &str, size: f32, weight: FontWeight, color: Hsla) -> Div {
    text(s.to_string(), size, weight, color).line_height(relative(1.))
}

/// Only the wordmark is letter-spaced (`design/README.md`, tracking). GPUI has no letter-spacing: every glyph is its
/// own flex item followed by `tracking` em.
pub fn tracked(s: &str, size: f32, weight: FontWeight, color: Hsla, tracking: f32) -> Div {
    let mut row = div().flex().items_end();
    for ch in s.chars() {
        // The last glyph is spaced too, like CSS/Figma letter-spacing: whatever follows keeps the same rhythm.
        row = row.child(text(ch.to_string(), size, weight, color).line_height(relative(1.1)).mr(px(size * tracking)));
    }
    row
}

pub fn muted12(p: &Palette, s: impl Into<SharedString>) -> Div {
    text(s, 12., FontWeight::NORMAL, p.muted)
}
