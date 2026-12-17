// design:settings/about/contributors

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use dito_core::contributors::{AvatarFormat, Contributor, avatar_http_client, fetch_avatar, parse_contributors};
use dito_core::i18n::Tr;
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::page::AboutPage;
use crate::settings::Ctx;
use crate::theme::Palette;
use crate::ui;

const CONTRIBUTORS_URL: &str = "https://github.com/fang2hou/dito/graphs/contributors";
const AVATAR: f32 = 32.;

static CONTRIBUTORS: LazyLock<Vec<Contributor>> = LazyLock::new(|| {
    parse_contributors(include_str!("../../../assets/contributors/contributors.json")).unwrap_or_else(|e| {
        tracing::warn!("bundled contributors.json does not parse: {e}");
        Vec::new()
    })
});

/// Avatars fetched for this page, by login; a login without one shows its initials.
#[derive(Default)]
pub(super) struct Avatars {
    requested: bool,
    loaded: HashMap<String, Arc<Image>>,
}

impl AboutPage {
    /// Runs on the first render, so the avatar host is asked only once the About page is shown.
    pub(super) fn request_avatars(&mut self, cx: &mut Context<Self>) {
        if self.avatars.requested {
            return;
        }
        self.avatars.requested = true;
        let client = match avatar_http_client() {
            Ok(client) => client,
            Err(e) => {
                tracing::debug!("contributor avatars skipped: {e}");
                return;
            }
        };
        for contributor in CONTRIBUTORS.iter() {
            let Some(url) = contributor.allowed_avatar_url() else {
                continue;
            };
            let login = contributor.login.clone();
            let url = url.to_owned();
            let client = client.clone();
            let fetch = self.st.rt.spawn(async move { fetch_avatar(&client, &url).await });
            cx.spawn(async move |this, cx| {
                let image = match fetch.await {
                    Ok(Ok((format, bytes))) => Arc::new(Image::from_bytes(image_format(format), bytes)),
                    Ok(Err(e)) => {
                        tracing::debug!("avatar of {login} unavailable: {e}");
                        return;
                    }
                    Err(_) => return,
                };
                let _ = this.update(cx, |this, cx| {
                    this.avatars.loaded.insert(login, image);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub(super) fn contributors_group(&self, c: &Ctx) -> Div {
        let p = &c.p;
        let header_text = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .min_w(px(0.))
            .child(ui::text(c.t(Tr::AboutContributors), 13., FontWeight::BOLD, p.muted).line_height(px(21.)))
            .child(ui::text(c.t(Tr::AboutContributorsHint), 12., FontWeight::NORMAL, p.muted).line_height(px(18.)));
        let view_all = ui::text_link(
            "about-contributors-all",
            p,
            c.t(Tr::AboutViewAll),
            Rc::new(|_, cx| cx.open_url(CONTRIBUTORS_URL)),
        );
        let header =
            div().w_full().flex().items_end().justify_between().gap(px(16.)).child(header_text).child(view_all);

        let cards = CONTRIBUTORS
            .iter()
            .enumerate()
            .map(|(i, contributor)| contributor_card(i, p, contributor, self.avatars.loaded.get(&contributor.login)));
        let row = div().w_full().flex().flex_wrap().items_center().gap(px(10.)).children(cards);

        div().w_full().flex().flex_col().gap(px(10.)).child(header).child(row)
    }
}

fn contributor_card(i: usize, p: &Palette, contributor: &Contributor, avatar: Option<&Arc<Image>>) -> Stateful<Div> {
    let name = contributor.display_name().to_owned();
    let url = contributor.profile_url();
    let info = div()
        .flex()
        .flex_col()
        .gap(px(1.))
        .child(ui::text(name.clone(), 13.5, FontWeight::MEDIUM, p.text).line_height(px(19.)))
        .child(
            ui::text(format!("@{}", contributor.login), 12., FontWeight::NORMAL, p.accent_text).line_height(px(17.)),
        );
    div()
        .id(("about-contributor", i))
        .flex()
        .items_center()
        .gap(px(12.))
        .py(px(10.))
        .px(px(14.))
        .rounded(px(12.))
        .bg(p.sub)
        .border_1()
        .border_color(p.border)
        .cursor_pointer()
        .role(Role::Link)
        .aria_label(SharedString::from(name))
        .on_click(move |_, _, cx| cx.open_url(&url))
        .child(avatar_circle(p, contributor, avatar))
        .child(info)
}

fn avatar_circle(p: &Palette, contributor: &Contributor, avatar: Option<&Arc<Image>>) -> Div {
    let initials = initials_label(p, contributor.initials());
    let content = match avatar {
        Some(image) => img(image.clone())
            .size(px(AVATAR))
            .rounded_full()
            .with_fallback({
                let p = *p;
                let initials = contributor.initials();
                move || initials_label(&p, initials.clone()).into_any_element()
            })
            .into_any_element(),
        None => initials.into_any_element(),
    };
    div()
        .size(px(AVATAR))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .relative()
        .rounded_full()
        .overflow_hidden()
        .bg(p.border)
        .child(content)
        // The 1 pt ring is drawn over the photo, as the design's inside stroke is.
        .child(div().absolute().inset_0().rounded_full().border_1().border_color(p.border))
}

fn initials_label(p: &Palette, initials: String) -> Div {
    ui::text(initials, 12., FontWeight::SEMIBOLD, p.text).line_height(px(16.))
}

fn image_format(format: AvatarFormat) -> ImageFormat {
    match format {
        AvatarFormat::Png => ImageFormat::Png,
        AvatarFormat::Jpeg => ImageFormat::Jpeg,
        AvatarFormat::Gif => ImageFormat::Gif,
        AvatarFormat::Webp => ImageFormat::Webp,
    }
}
