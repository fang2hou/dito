use dito_core::i18n::Lang;

use super::{Options, UiFonts};

pub fn startup_options() -> Options {
    Options {
        fonts: fonts_for(Lang::default()),
        font_files: [super::mplus_1p(), super::plex_sans_sc()].concat(),
        reduce_motion: dito_platform::system::reduce_motion,
    }
}

fn fonts_for(lang: Lang) -> UiFonts {
    UiFonts { cjk: lang.cjk_typeface(), primary: lang.primary_typeface(), ..UiFonts::default() }
}

pub fn set_ui_language(lang: Lang) {
    super::set_ui_fonts(fonts_for(lang));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_typefaces_match_the_design() {
        let cases = [
            (Lang::En, "Outfit", "Helvetica Neue", "Apple SD Gothic Neo", "M PLUS 1p", "M PLUS 1p"),
            (Lang::Ja, "Outfit", "Helvetica Neue", "Apple SD Gothic Neo", "M PLUS 1p", "M PLUS 1p"),
            (Lang::Zh, "Outfit", "Helvetica Neue", "Apple SD Gothic Neo", "IBM Plex Sans SC", "IBM Plex Sans SC"),
            (Lang::ZhHant, "Outfit", "Helvetica Neue", "Apple SD Gothic Neo", "PingFang TC", "PingFang TC"),
            (Lang::Ko, "Outfit", "Helvetica Neue", "Apple SD Gothic Neo", "M PLUS 1p", "Apple SD Gothic Neo"),
            (Lang::Mn, "Outfit", "Helvetica Neue", "Apple SD Gothic Neo", "M PLUS 1p", "Helvetica Neue"),
            (Lang::Fr, "Outfit", "Helvetica Neue", "Apple SD Gothic Neo", "M PLUS 1p", "M PLUS 1p"),
        ];

        for (lang, latin, cyrillic, hangul, cjk, primary) in cases {
            set_ui_language(lang);
            assert_eq!(crate::ui::family_for("Latin"), latin, "{lang:?}");
            assert_eq!(crate::ui::family_for("\u{041a}\u{0438}\u{0440}"), cyrillic, "{lang:?}");
            assert_eq!(crate::ui::family_for("\u{d55c}\u{ae00}"), hangul, "{lang:?}");
            assert_eq!(crate::ui::family_for("\u{6f22}\u{5b57}"), cjk, "{lang:?}");
            assert_eq!(crate::ui::ui_fonts().primary, primary, "{lang:?}");
        }
    }
}
