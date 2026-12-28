use std::borrow::Cow;

use gpui_kit::assets::Assets as KitAssets;
use gpui_kit::{AssetSource, Result, SharedString};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "assets"]
#[include = "icons/**"]
#[include = "fonts/Outfit-*"]
struct Embedded;

// The CJK families are most of the kit's size. Each is embedded on its own, so a program that never names one does not
// contain it, also when cargo builds it together with a program that does.
#[derive(RustEmbed)]
#[folder = "assets/fonts"]
#[include = "MPLUS1p-*"]
struct MPlus1p;

#[derive(RustEmbed)]
#[folder = "assets/fonts"]
#[include = "IBMPlexSansSC-*"]
struct PlexSansSc;

/// The files behind [`crate::Ic`], then gpui-kit's own. A host with files of its own looks them up first and passes
/// every other path on.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match Embedded::get(path) {
            Some(file) => Ok(Some(file.data)),
            None => KitAssets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths: Vec<SharedString> =
            Embedded::iter().filter(|p| p.starts_with(path)).map(|p| SharedString::from(p.to_string())).collect();
        paths.extend(KitAssets.list(path)?);
        Ok(paths)
    }
}

pub type FontFile = Cow<'static, [u8]>;

pub(super) fn outfit() -> Vec<FontFile> {
    font_files::<Embedded>()
}

/// The family "M PLUS 1p", for Japanese.
pub fn mplus_1p() -> Vec<FontFile> {
    font_files::<MPlus1p>()
}

/// The family "IBM Plex Sans SC", for Simplified Chinese.
pub fn plex_sans_sc() -> Vec<FontFile> {
    font_files::<PlexSansSc>()
}

fn font_files<E: RustEmbed>() -> Vec<FontFile> {
    E::iter().filter(|p| p.ends_with(".ttf")).filter_map(|p| E::get(&p)).map(|file| file.data).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GPUI draws nothing for a missing icon and another face for a missing font, both without an error.
    #[test]
    fn the_kit_serves_its_icons_and_fonts() {
        for icon in [crate::Ic::Check, crate::Ic::Cable, crate::Ic::Bot, crate::Ic::ArrowThin] {
            assert!(Assets.load(icon.path()).is_ok_and(|file| file.is_some()), "{icon:?}");
        }
        assert_eq!([outfit().len(), mplus_1p().len(), plex_sans_sc().len()], [4, 3, 3]);
    }
}
