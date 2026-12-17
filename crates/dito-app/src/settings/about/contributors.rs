// design:settings/about/contributors

use std::collections::HashMap;
use std::io::Cursor;
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use dito_core::contributors::{AvatarFormat, Contributor, avatar_http_client, fetch_avatar, parse_contributors};
use dito_core::i18n::Tr;
use gpui_kit::prelude::*;
use gpui_kit::*;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::task::{AbortHandle, JoinSet};

use super::page::AboutPage;
use crate::settings::Ctx;
use crate::theme::Palette;
use crate::ui;

const CONTRIBUTORS_URL: &str = "https://github.com/fang2hou/dito/graphs/contributors";
const AVATAR: f32 = 32.;
/// Avatars are requested at 64 px; anything past this is not an avatar and is not decoded.
const AVATAR_MAX_SIDE: u32 = 512;
const AVATAR_MAX_ALLOC: u64 = 16 * 1024 * 1024;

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
    loaded: HashMap<String, Arc<RenderImage>>,
    fetch: Option<AbortHandle>,
    receive: Option<Task<()>>,
}

impl Avatars {
    /// Aborting the fetch drops its `JoinSet`, which aborts every request still in flight; the next render asks again
    /// for the avatars still missing.
    pub(super) fn cancel(&mut self) {
        if let Some(fetch) = self.fetch.take() {
            fetch.abort();
        }
        self.receive = None;
        self.requested = false;
    }
}

impl Drop for Avatars {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl AboutPage {
    /// Runs on the first render, so the avatar host is asked only once the About page is shown.
    pub(super) fn request_avatars(&mut self, cx: &mut Context<Self>) {
        if self.avatars.requested || self.st.opts.mock {
            return;
        }
        self.avatars.requested = true;
        let targets: Vec<(String, String)> = CONTRIBUTORS
            .iter()
            .filter(|c| !self.avatars.loaded.contains_key(&c.login))
            .filter_map(|c| c.allowed_avatar_url().map(|url| (c.login.clone(), url.to_owned())))
            .collect();
        if targets.is_empty() {
            return;
        }
        let (tx, mut rx) = unbounded_channel();
        self.avatars.fetch = Some(self.st.rt.spawn(fetch_avatars(targets, tx)).abort_handle());
        self.avatars.receive = Some(cx.spawn(async move |this, cx| {
            while let Some((login, image)) = rx.recv().await {
                let updated = this.update(cx, |this, cx| {
                    this.avatars.loaded.insert(login, image);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        }));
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

fn contributor_card(
    i: usize,
    p: &Palette,
    contributor: &Contributor,
    avatar: Option<&Arc<RenderImage>>,
) -> Stateful<Div> {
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

fn avatar_circle(p: &Palette, contributor: &Contributor, avatar: Option<&Arc<RenderImage>>) -> Div {
    let content = match avatar {
        Some(image) => {
            img(image.clone()).size(px(AVATAR)).rounded_full().object_fit(ObjectFit::Cover).into_any_element()
        }
        None => {
            ui::text(contributor.initials(), 12., FontWeight::SEMIBOLD, p.text).line_height(px(16.)).into_any_element()
        }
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
        .bg(p.nav_on)
        .child(content)
        // The 1 pt ring is drawn over the photo, as the design's inside stroke is.
        .child(div().absolute().inset_0().rounded_full().border_1().border_color(p.border))
}

/// Every failure is silent (ADR-0008): the circle keeps the initials.
async fn fetch_avatars(targets: Vec<(String, String)>, tx: UnboundedSender<(String, Arc<RenderImage>)>) {
    let client = match avatar_http_client() {
        Ok(client) => client,
        Err(e) => {
            tracing::debug!("contributor avatars skipped: {e}");
            return;
        }
    };
    let mut requests = JoinSet::new();
    for (login, url) in targets {
        let client = client.clone();
        requests.spawn(async move {
            let fetched = fetch_avatar(&client, &url).await;
            (login, fetched)
        });
    }
    while let Some(joined) = requests.join_next().await {
        let Ok((login, fetched)) = joined else { continue };
        let (format, bytes) = match fetched {
            Ok(fetched) => fetched,
            Err(e) => {
                tracing::debug!("avatar of {login} unavailable: {e}");
                continue;
            }
        };
        match tokio::task::spawn_blocking(move || decode_avatar(format, &bytes)).await {
            Ok(Ok(image)) => {
                let _ = tx.send((login, Arc::new(image)));
            }
            Ok(Err(e)) => tracing::debug!("avatar of {login} does not decode: {e}"),
            Err(_) => {}
        }
    }
}

/// Decodes one static frame within `AVATAR_MAX_SIDE`, so an animated or oversized image costs no more than a
/// small still, and hands GPUI pixels it never has to decode itself.
fn decode_avatar(format: AvatarFormat, bytes: &[u8]) -> image::ImageResult<RenderImage> {
    use image::ImageDecoder as _;

    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), image_format(format));
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(AVATAR_MAX_SIDE);
    limits.max_image_height = Some(AVATAR_MAX_SIDE);
    limits.max_alloc = Some(AVATAR_MAX_ALLOC);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut decoded = image::DynamicImage::from_decoder(decoder)?;
    decoded.apply_orientation(orientation);
    let mut pixels = decoded.into_rgba8();
    // GPUI draws BGRA.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(RenderImage::new(vec![image::Frame::new(pixels)]))
}

fn image_format(format: AvatarFormat) -> image::ImageFormat {
    match format {
        AvatarFormat::Png => image::ImageFormat::Png,
        AvatarFormat::Jpeg => image::ImageFormat::Jpeg,
        AvatarFormat::Gif => image::ImageFormat::Gif,
        AvatarFormat::Webp => image::ImageFormat::WebP,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use dito_core::contributors::AvatarFormat;

    use super::{AVATAR_MAX_SIDE, decode_avatar};

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbaImage::new(width, height)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .expect("encode test PNG");
        bytes
    }

    #[test]
    fn decode_accepts_an_avatar_and_refuses_oversized_or_broken_images() {
        assert!(decode_avatar(AvatarFormat::Png, &png(64, 64)).is_ok());
        assert!(decode_avatar(AvatarFormat::Png, &png(AVATAR_MAX_SIDE + 1, 8)).is_err());
        let mut truncated = png(64, 64);
        truncated.truncate(40);
        assert!(decode_avatar(AvatarFormat::Png, &truncated).is_err());
    }
}
