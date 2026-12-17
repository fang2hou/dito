// design:settings/about

use std::rc::Rc;

use dito_core::i18n::Tr;
use gpui_kit::*;

use crate::settings::Ctx;
use crate::ui;

const REPOSITORY: &str = "fang2hou/dito";
const REPOSITORY_URL: &str = "https://github.com/fang2hou/dito";
const LICENSE_URL: &str = "https://github.com/fang2hou/dito/blob/main/LICENSE";

pub(super) fn open_source_group(c: &Ctx) -> Div {
    let p = &c.p;
    ui::group(
        p,
        c.t(Tr::AboutOpenSource),
        vec![
            ui::row_described(
                p,
                c.t(Tr::AboutLicense),
                c.t(Tr::AboutLicenseSummary),
                link("about-license", c, Tr::AboutViewLicense, LICENSE_URL),
                false,
            ),
            ui::row_described(
                p,
                c.t(Tr::AboutSourceCode),
                REPOSITORY,
                link("about-source", c, Tr::AboutOpenGithub, REPOSITORY_URL),
                true,
            ),
        ],
    )
}

fn link(id: &'static str, c: &Ctx, label: Tr, url: &'static str) -> Stateful<Div> {
    ui::text_link(id, &c.p, c.t(label), Rc::new(move |_, cx| cx.open_url(url)))
}
