//! The app's own pictures and glyphs, with the UI kit's icons as fallback.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};
use rust_embed::RustEmbed;
use tray_icon::Icon;

use crate::ui::Assets as KitAssets;

#[derive(RustEmbed)]
#[folder = "assets"]
struct Embedded;

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(f) = Embedded::get(path) {
            return Ok(Some(f.data));
        }
        KitAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut out: Vec<SharedString> =
            Embedded::iter().filter(|p| p.starts_with(path)).map(|p| SharedString::from(p.to_string())).collect();
        out.extend(KitAssets.list(path)?);
        Ok(out)
    }
}

pub use crate::ui::Ic;

/// The automatic-language indicator is a label symbol, not an action icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudIc {
    Auto,
}

impl HudIc {
    pub fn path(self) -> &'static str {
        match self {
            Self::Auto => "icons/hud/auto.svg",
        }
    }
}

const TRAY_GLYPH_SIZE: usize = 44;
/// Center column and height of each waveform bar.
const TRAY_GLYPH_BARS: [(usize, usize); 5] = [(8, 10), (14, 22), (20, 30), (26, 20), (32, 12)];
const TRAY_GLYPH_BAR_HALF_WIDTH: usize = 2;
const TRAY_GLYPH_ROUNDING: usize = 2;

/// What the menu bar item shows, each a template image (black with alpha), so macOS tints it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayGlyph {
    Waveform,
    Recording,
    Paused,
}

impl TrayGlyph {
    pub fn icon(self) -> Icon {
        match self {
            Self::Waveform => waveform(),
            Self::Recording => recording_glyph(),
            Self::Paused => paused_glyph(),
        }
    }
}

fn waveform() -> Icon {
    let size = TRAY_GLYPH_SIZE;
    let mut rgba = vec![0u8; size * size * 4];
    for (center, bar_h) in TRAY_GLYPH_BARS {
        let (x0, x1) = (center - TRAY_GLYPH_BAR_HALF_WIDTH, center + TRAY_GLYPH_BAR_HALF_WIDTH);
        let (y0, y1) = ((size - bar_h) / 2, (size + bar_h) / 2);
        for y in y0..y1 {
            let inset = bar_end_inset(y, y0, y1);
            for x in x0..x1 {
                if inset > 1 && (x == x0 || x == x1 - 1) {
                    continue;
                }
                let offset = (y * size + x) * 4;
                rgba[offset..offset + 4].copy_from_slice(&[0, 0, 0, 255]);
            }
        }
    }
    Icon::from_rgba(rgba, size as u32, size as u32).expect("tray icon")
}

const MARK_CENTER: f32 = TRAY_GLYPH_SIZE as f32 / 2.;
const MARK_RING_RADIUS: f32 = 16.;
const MARK_RING_STROKE: f32 = 3.;
const MARK_DOT_RADIUS: f32 = 7.;
/// Half the size of each pause bar, and how far its center lies from the middle.
const MARK_BAR_HALF: (f32, f32) = (2., 6.);
const MARK_BAR_OFFSET: f32 = 4.;
const MARK_BAR_ROUNDING: f32 = 1.;

fn recording_glyph() -> Icon {
    ring_with(|x, y| x.hypot(y) - MARK_DOT_RADIUS)
}

fn paused_glyph() -> Icon {
    ring_with(|x, y| {
        let dx = (x.abs() - MARK_BAR_OFFSET).abs() - (MARK_BAR_HALF.0 - MARK_BAR_ROUNDING);
        let dy = y.abs() - (MARK_BAR_HALF.1 - MARK_BAR_ROUNDING);
        dx.max(0.).hypot(dy.max(0.)) + dx.max(dy).min(0.) - MARK_BAR_ROUNDING
    })
}

/// `inner` is the signed distance from a point, measured from the middle, to the shape inside the ring.
fn ring_with(inner: impl Fn(f32, f32) -> f32) -> Icon {
    let size = TRAY_GLYPH_SIZE;
    let mut rgba = vec![0u8; size * size * 4];
    for (i, pixel) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = ((i % size) as f32 + 0.5 - MARK_CENTER, (i / size) as f32 + 0.5 - MARK_CENTER);
        let ring = (x.hypot(y) - (MARK_RING_RADIUS - MARK_RING_STROKE / 2.)).abs() - MARK_RING_STROKE / 2.;
        pixel[3] = ((0.5 - ring.min(inner(x, y))).clamp(0., 1.) * 255.).round() as u8;
    }
    Icon::from_rgba(rgba, size as u32, size as u32).expect("tray icon")
}

/// How far into the rounded cap row `y` lies: zero in the straight part of the bar.
fn bar_end_inset(y: usize, top: usize, bottom: usize) -> usize {
    if y < top + TRAY_GLYPH_ROUNDING {
        top + TRAY_GLYPH_ROUNDING - y
    } else if y + TRAY_GLYPH_ROUNDING >= bottom {
        y + TRAY_GLYPH_ROUNDING + 1 - bottom
    } else {
        0
    }
}
