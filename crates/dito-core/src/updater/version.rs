use semver::Version;

use std::cmp::Ordering;

use super::client::is_allowed_url;
use super::types::{AvailableRelease, ManifestRelease, ReleaseManifest};
use crate::config::UpdateChannel;

const ASSET_SUFFIX: &str = "-macos-arm64.dmg";
/// A release body longer than this is cut at its last line break before the limit, so a runaway body never bloats the
/// offer file or the helper's layout.
const MAX_NOTES_BYTES: usize = 16 * 1024;

/// The version this binary was built as. `Info.plist` carries only the numeric form, so it is never the source.
pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("the workspace version is SemVer")
}

/// Accepts `v1.2.3` and `1.2.3`; anything else that is not SemVer 2.0.0 is not a release tag.
pub fn parse_release_tag(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

/// The entry of highest SemVer precedence among the channels `channel` accepts that is strictly newer than `current`,
/// so switching to a more stable channel never offers a downgrade. Build metadata has no precedence, so `1.0.0+mirror`
/// is not newer than `1.0.0`. An entry is skipped before ranking when its version is not SemVer, its prerelease label
/// belongs to another channel than the one it is listed under, or it cannot be installed, so it never hides an
/// installable release of another accepted channel.
pub fn select_latest_update(
    current: &Version,
    manifest: &ReleaseManifest,
    channel: UpdateChannel,
) -> Option<AvailableRelease> {
    UpdateChannel::ALL
        .into_iter()
        .filter(|&listed| channel.accepts(listed))
        .filter_map(|listed| {
            let release = manifest.channels.get(listed)?;
            let version = parse_release_tag(&release.version)?;
            (UpdateChannel::of_version(&version) == listed && is_installable(release))
                .then_some((version, listed, release))
        })
        .filter(|(version, ..)| version.cmp_precedence(current) == Ordering::Greater)
        .max_by(|(a, ..), (b, ..)| a.cmp_precedence(b))
        .map(|(version, listed, release)| available(version, listed, release))
}

/// An arm64 disk image at a URL the downloader accepts, and a SHA-256 to check it against: a well-formed digest, or a
/// checksum file at an accepted URL. The download repeats these checks.
fn is_installable(release: &ManifestRelease) -> bool {
    let asset = &release.asset;
    let checksum = asset.sha256.as_deref().is_some_and(is_sha256_hex)
        || release.checksums_url.as_deref().is_some_and(is_allowed_url);
    asset.name.ends_with(ASSET_SUFFIX) && is_allowed_url(&asset.url) && checksum
}

/// Whether `name` is what the Release workflow calls a disk image, `Dito-v<version>-macos-arm64.dmg`.
pub fn is_release_image_name(name: &str) -> bool {
    name.strip_prefix("Dito-v")
        .and_then(|rest| rest.strip_suffix(ASSET_SUFFIX))
        .is_some_and(|version| Version::parse(version).is_ok())
}

fn available(version: Version, channel: UpdateChannel, release: &ManifestRelease) -> AvailableRelease {
    AvailableRelease {
        version: version.to_string(),
        tag: release.tag.clone(),
        channel,
        html_url: release.html_url.clone(),
        published_at: release.published_at.clone(),
        notes_markdown: capped_notes(&release.notes),
        asset_name: release.asset.name.clone(),
        asset_url: release.asset.url.clone(),
        asset_size: release.asset.size,
        sha256: release.asset.sha256.as_deref().filter(|hex| is_sha256_hex(hex)).map(str::to_ascii_lowercase),
        checksums_url: release.checksums_url.clone(),
    }
}

pub(crate) fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn capped_notes(body: &str) -> String {
    if body.len() <= MAX_NOTES_BYTES {
        return body.to_owned();
    }
    let end = body.floor_char_boundary(MAX_NOTES_BYTES);
    let end = body[..end].rfind('\n').filter(|&at| at > 0).unwrap_or(end);
    body[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::types::{MANIFEST_SCHEMA, ManifestAsset, ManifestChannels};

    const DIGEST: &str = "ABCDEF0123456789abcdef0123456789ABCDEF0123456789abcdef0123456789";

    fn entry(version: &str) -> ManifestRelease {
        let tag = format!("v{version}");
        ManifestRelease {
            version: version.into(),
            tag: tag.clone(),
            published_at: None,
            html_url: format!("https://github.com/fang2hou/dito/releases/tag/{tag}"),
            notes: String::new(),
            asset: ManifestAsset {
                name: format!("Dito-{tag}-macos-arm64.dmg"),
                url: format!("https://example.com/{tag}.dmg"),
                size: 42,
                sha256: None,
            },
            checksums_url: Some(format!("https://example.com/{tag}/SHA256SUMS.txt")),
        }
    }

    fn manifest(stable: Option<&str>, beta: Option<&str>, alpha: Option<&str>) -> ReleaseManifest {
        ReleaseManifest {
            schema: MANIFEST_SCHEMA,
            generated_at: None,
            channels: ManifestChannels { stable: stable.map(entry), beta: beta.map(entry), alpha: alpha.map(entry) },
        }
    }

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn pick(current: &str, manifest: &ReleaseManifest, channel: UpdateChannel) -> Option<String> {
        select_latest_update(&v(current), manifest, channel).map(|release| release.version)
    }

    #[test]
    fn tags_order_by_semver_precedence() {
        let ordered = ["v1.0.0-alpha.1", "v1.0.0-alpha.2", "v1.0.0-alpha.10", "v1.0.0-beta.1", "v1.0.0-rc.1", "v1.0.0"];
        let parsed: Vec<_> = ordered.iter().map(|tag| parse_release_tag(tag).unwrap()).collect();
        assert!(parsed.windows(2).all(|pair| pair[0] < pair[1]), "{parsed:?}");
        assert_eq!(parse_release_tag("1.2.3"), Some(v("1.2.3")));
        for junk in ["vv1.0.0", "V1.0.0", "v1.0", "nightly", " v1.0.0", ""] {
            assert_eq!(parse_release_tag(junk), None, "{junk}");
        }
        assert_eq!(current_version().to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn each_channel_picks_the_highest_release_it_accepts() {
        use UpdateChannel::{Alpha, Beta, Stable};
        let all = manifest(Some("1.0.0"), Some("1.0.1-beta.2"), Some("1.0.1-alpha.1024"));
        assert_eq!(pick("1.0.0-alpha.412", &all, Alpha).as_deref(), Some("1.0.1-beta.2"), "beta outranks alpha");
        assert_eq!(pick("1.0.0-alpha.412", &all, Beta).as_deref(), Some("1.0.1-beta.2"));
        assert_eq!(pick("1.0.0-alpha.412", &all, Stable).as_deref(), Some("1.0.0"));

        let newer_alpha = manifest(Some("1.0.0"), Some("1.0.1-beta.2"), Some("1.0.2-alpha.1100"));
        let picked = select_latest_update(&v("1.0.0"), &newer_alpha, Alpha).unwrap();
        assert_eq!((picked.version.as_str(), picked.channel), ("1.0.2-alpha.1100", Alpha));
        assert_eq!(picked.tag, "v1.0.2-alpha.1100");
        assert_eq!(picked.checksums_url.as_deref(), Some("https://example.com/v1.0.2-alpha.1100/SHA256SUMS.txt"));
        assert_eq!(select_latest_update(&v("1.0.0"), &newer_alpha, Beta).unwrap().channel, Beta);
    }

    #[test]
    fn a_more_stable_channel_never_offers_a_downgrade() {
        use UpdateChannel::{Beta, Stable};
        let all = manifest(Some("1.0.0"), Some("1.0.1-beta.2"), Some("1.0.1-alpha.1024"));
        assert_eq!(pick("1.0.2-alpha.5", &all, Stable), None);
        assert_eq!(pick("1.0.2-alpha.5", &all, Beta), None);
        assert_eq!(pick("1.0.1-beta.2", &all, Beta), None, "only strictly newer");
        assert_eq!(pick("1.0.1-alpha.1024", &all, Stable), None);
        assert_eq!(pick("1.0.1-alpha.1024", &all, Beta).as_deref(), Some("1.0.1-beta.2"), "beta sorts after alpha");
    }

    #[test]
    fn missing_channels_and_mislabeled_entries_are_skipped() {
        use UpdateChannel::{Alpha, Stable};
        let only_alpha = manifest(None, None, Some("1.0.1-alpha.5"));
        assert_eq!(pick("1.0.0", &only_alpha, Stable), None);
        assert_eq!(pick("1.0.0", &only_alpha, Alpha).as_deref(), Some("1.0.1-alpha.5"));
        assert_eq!(pick("1.0.0", &manifest(None, None, None), Alpha), None);

        let mut mislabeled = manifest(Some("2.0.0-alpha.1"), None, Some("not-a-version"));
        assert_eq!(pick("1.0.0", &mislabeled, Alpha), None);
        mislabeled.channels.beta = Some(entry("1.5.0-rc.1"));
        let rc = select_latest_update(&v("1.0.0"), &mislabeled, Alpha).unwrap();
        assert_eq!((rc.version.as_str(), rc.channel), ("1.5.0-rc.1", UpdateChannel::Beta));
    }

    #[test]
    fn build_metadata_never_makes_an_equal_version_newer() {
        let mirrored = manifest(Some("1.0.0+mirror"), None, None);
        assert_eq!(pick("1.0.0", &mirrored, UpdateChannel::Stable), None);
        assert_eq!(pick("1.0.0+local", &mirrored, UpdateChannel::Stable), None);
        assert_eq!(pick("0.9.0", &mirrored, UpdateChannel::Stable).as_deref(), Some("1.0.0+mirror"));
    }

    #[test]
    fn an_uninstallable_entry_never_hides_an_installable_one() {
        let usable = |m: &ReleaseManifest| pick("0.9.0", m, UpdateChannel::Beta);
        let mut all = manifest(Some("1.0.0"), Some("1.1.0-beta.1"), None);
        assert_eq!(usable(&all).as_deref(), Some("1.1.0-beta.1"));

        all.channels.beta.as_mut().unwrap().asset.url = "http://example.com/beta.dmg".into();
        assert_eq!(usable(&all).as_deref(), Some("1.0.0"), "refused download URL");

        all = manifest(Some("1.0.0"), Some("1.1.0-beta.1"), None);
        all.channels.beta.as_mut().unwrap().asset.name = "Dito-v1.1.0-beta.1-macos-x86_64.dmg".into();
        assert_eq!(usable(&all).as_deref(), Some("1.0.0"), "not an arm64 disk image");

        all = manifest(Some("1.0.0"), Some("1.1.0-beta.1"), None);
        all.channels.beta.as_mut().unwrap().checksums_url = None;
        assert_eq!(usable(&all).as_deref(), Some("1.0.0"), "no checksum at all");
        all.channels.beta.as_mut().unwrap().asset.sha256 = Some("abc".into());
        assert_eq!(usable(&all).as_deref(), Some("1.0.0"), "a malformed digest is no checksum");
        all.channels.beta.as_mut().unwrap().checksums_url = Some("file:///tmp/SHA256SUMS.txt".into());
        assert_eq!(usable(&all).as_deref(), Some("1.0.0"), "refused checksum URL");
        all.channels.beta.as_mut().unwrap().asset.sha256 = Some(DIGEST.into());
        assert_eq!(usable(&all).as_deref(), Some("1.1.0-beta.1"), "a digest alone is enough");
    }

    #[test]
    fn digests_and_notes_are_extracted() {
        let mut with_digest = manifest(Some("2.0.0"), None, None);
        let stable = with_digest.channels.stable.as_mut().unwrap();
        stable.asset.sha256 = Some(DIGEST.into());
        stable.notes = "## What's new\n\n- **Faster** polish\n<!-- generated -->".into();
        let picked = select_latest_update(&v("1.0.0"), &with_digest, UpdateChannel::Stable).unwrap();
        assert_eq!(picked.sha256.as_deref(), Some(DIGEST.to_ascii_lowercase().as_str()));
        assert_eq!(picked.notes_markdown, "## What's new\n\n- **Faster** polish\n<!-- generated -->");

        with_digest.channels.stable.as_mut().unwrap().asset.sha256 = Some("abc".into());
        let short = select_latest_update(&v("1.0.0"), &with_digest, UpdateChannel::Stable).unwrap();
        assert_eq!(short.sha256, None, "a malformed digest falls back to SHA256SUMS.txt");
    }

    #[test]
    fn long_notes_are_cut_at_a_line_break_within_the_cap() {
        let line = "- いろいろ直しました\n";
        let body = line.repeat(MAX_NOTES_BYTES / line.len() + 10);
        let capped = capped_notes(&body);
        assert!(capped.len() <= MAX_NOTES_BYTES);
        assert!(body.starts_with(&capped) && body[capped.len()..].starts_with('\n'));
        let unbroken = "あ".repeat(MAX_NOTES_BYTES);
        assert!(capped_notes(&unbroken).len() <= MAX_NOTES_BYTES, "a body without line breaks is cut at a char");
        assert_eq!(capped_notes("short"), "short");
        let leading_break = format!("\n{}", "a".repeat(MAX_NOTES_BYTES * 2));
        assert_eq!(capped_notes(&leading_break).len(), MAX_NOTES_BYTES, "a leading break never empties the notes");
    }
}
