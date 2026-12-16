use semver::Version;

use super::types::{AvailableRelease, GitHubAsset, GitHubRelease};

const ASSET_SUFFIX: &str = "-macos-arm64.dmg";
const CHECKSUMS_ASSET: &str = "SHA256SUMS.txt";
const MAX_NOTE_LINES: usize = 5;

/// The version this binary was built as. `Info.plist` carries only the numeric form, so it is never the source.
pub fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("the workspace version is SemVer")
}

pub fn is_prerelease_version(ver: &str) -> bool {
    parse_release_tag(ver).is_some_and(|version| !version.pre.is_empty())
}

/// Accepts `v1.2.3` and `1.2.3`; anything else that is not SemVer 2.0.0 is not a release tag.
pub fn parse_release_tag(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

pub fn select_latest_update(
    current: &Version,
    releases: &[GitHubRelease],
    include_prereleases: bool,
) -> Option<AvailableRelease> {
    releases
        .iter()
        .filter(|release| !release.draft)
        .filter_map(|release| Some((parse_release_tag(&release.tag_name)?, release)))
        .filter(|(version, release)| include_prereleases || (!release.prerelease && version.pre.is_empty()))
        .filter(|(version, _)| version > current)
        .filter_map(|(version, release)| Some((version, release, dmg_asset(release)?)))
        .max_by(|(a, ..), (b, ..)| a.cmp(b))
        .map(|(version, release, asset)| available(version, release, asset))
}

fn dmg_asset(release: &GitHubRelease) -> Option<&GitHubAsset> {
    let preferred = format!("Dito-{}{ASSET_SUFFIX}", release.tag_name);
    release
        .assets
        .iter()
        .find(|asset| asset.name == preferred)
        .or_else(|| release.assets.iter().find(|asset| asset.name.ends_with(ASSET_SUFFIX)))
}

fn available(version: Version, release: &GitHubRelease, asset: &GitHubAsset) -> AvailableRelease {
    AvailableRelease {
        version: version.to_string(),
        tag: release.tag_name.clone(),
        prerelease: release.prerelease || !version.pre.is_empty(),
        html_url: release.html_url.clone(),
        published_at: release.published_at.clone(),
        notes: release.body.as_deref().map(note_lines).unwrap_or_default(),
        asset_name: asset.name.clone(),
        asset_url: asset.browser_download_url.clone(),
        asset_size: asset.size,
        sha256: asset.digest.as_deref().and_then(parse_digest),
        checksums_url: release
            .assets
            .iter()
            .find(|candidate| candidate.name == CHECKSUMS_ASSET)
            .map(|candidate| candidate.browser_download_url.clone()),
    }
}

/// `sha256:<64 hex>` in either case, returned in lowercase.
pub(crate) fn parse_digest(digest: &str) -> Option<String> {
    let (algorithm, hex) = digest.trim().split_once(':')?;
    (algorithm.eq_ignore_ascii_case("sha256") && is_sha256_hex(hex)).then(|| hex.to_ascii_lowercase())
}

pub(crate) fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The first lines of the release body with Markdown bullets and heading marks removed; blank lines are skipped.
fn note_lines(body: &str) -> Vec<String> {
    body.lines()
        .map(clean_note_line)
        .filter(|line| !line.is_empty() && !line.chars().all(|c| matches!(c, '-' | '*' | '_' | '=')))
        .take(MAX_NOTE_LINES)
        .map(str::to_owned)
        .collect()
}

fn clean_note_line(line: &str) -> &str {
    let line = line.trim().trim_start_matches('#').trim_start();
    ["- ", "* ", "+ "].iter().find_map(|marker| line.strip_prefix(marker)).unwrap_or(line).trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIGEST: &str = "ABCDEF0123456789abcdef0123456789ABCDEF0123456789abcdef0123456789";

    fn release(tag: &str, prerelease: bool) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.into(),
            draft: false,
            prerelease,
            body: None,
            html_url: format!("https://github.com/fang2hou/dito/releases/tag/{tag}"),
            published_at: None,
            assets: vec![
                GitHubAsset {
                    name: format!("Dito-{tag}-macos-arm64.dmg"),
                    browser_download_url: format!("https://example.com/{tag}.dmg"),
                    size: 42,
                    digest: None,
                },
                GitHubAsset {
                    name: CHECKSUMS_ASSET.into(),
                    browser_download_url: format!("https://example.com/{tag}/SHA256SUMS.txt"),
                    size: 100,
                    digest: None,
                },
            ],
        }
    }

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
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
        assert!(is_prerelease_version("1.0.0-alpha.1") && is_prerelease_version("v2.0.0-rc.1"));
        assert!(!is_prerelease_version("1.0.0") && !is_prerelease_version("garbage"));
        assert_eq!(current_version().to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn the_highest_newer_installable_release_wins() {
        let mut no_dmg = release("v1.0.0-alpha.12", true);
        no_dmg.assets.retain(|asset| !asset.name.ends_with(ASSET_SUFFIX));
        let mut draft = release("v1.0.0-alpha.11", true);
        draft.draft = true;
        let releases = vec![
            release("v1.0.0-alpha.2", true),
            release("v1.0.0-alpha.10", true),
            release("v1.0.0-alpha.9", true),
            draft,
            no_dmg,
            release("not-a-version", false),
            release("v0.9.0", false),
        ];
        let picked = select_latest_update(&v("1.0.0-alpha.1"), &releases, true).unwrap();
        assert_eq!((picked.version.as_str(), picked.tag.as_str()), ("1.0.0-alpha.10", "v1.0.0-alpha.10"));
        assert!(picked.prerelease);
        assert_eq!(picked.checksums_url.as_deref(), Some("https://example.com/v1.0.0-alpha.10/SHA256SUMS.txt"));
        assert_eq!(select_latest_update(&v("1.0.0-alpha.10"), &releases, true), None, "only strictly newer");
    }

    #[test]
    fn stable_channel_skips_prereleases_by_flag_or_by_tag() {
        let releases = vec![release("v1.1.0-beta.1", false), release("v1.2.0", true), release("v1.0.1", false)];
        let stable = select_latest_update(&v("1.0.0"), &releases, false).unwrap();
        assert_eq!(stable.version, "1.0.1");
        assert!(!stable.prerelease);
        let all = select_latest_update(&v("1.0.0"), &releases, true).unwrap();
        assert_eq!(all.version, "1.2.0");
        assert!(all.prerelease, "the GitHub flag marks it even without a prerelease tag");
        assert_eq!(select_latest_update(&v("1.0.1"), &releases, false), None);
    }

    #[test]
    fn the_named_disk_image_is_preferred_over_another_arm64_image() {
        let mut picked = release("v2.0.0", false);
        picked.assets.insert(
            0,
            GitHubAsset {
                name: "Dito-debug-macos-arm64.dmg".into(),
                browser_download_url: "https://example.com/debug.dmg".into(),
                size: 1,
                digest: None,
            },
        );
        let chosen = select_latest_update(&v("1.0.0"), &[picked.clone()], false).unwrap();
        assert_eq!(chosen.asset_name, "Dito-v2.0.0-macos-arm64.dmg");
        picked.assets.retain(|asset| asset.name != "Dito-v2.0.0-macos-arm64.dmg");
        let fallback = select_latest_update(&v("1.0.0"), &[picked], false).unwrap();
        assert_eq!(fallback.asset_name, "Dito-debug-macos-arm64.dmg");
    }

    #[test]
    fn digests_and_notes_are_extracted() {
        let mut with_digest = release("v2.0.0", false);
        with_digest.assets[0].digest = Some(format!("sha256:{DIGEST}"));
        with_digest.body = Some(
            "## What's new\r\n\r\n- Faster polish\n---\n* **Fixed** the HUD\n  - Nested item\n\n### Fixes\nPlain line"
                .into(),
        );
        let picked = select_latest_update(&v("1.0.0"), &[with_digest], false).unwrap();
        assert_eq!(picked.sha256.as_deref(), Some(DIGEST.to_ascii_lowercase().as_str()));
        assert_eq!(picked.notes, ["What's new", "Faster polish", "**Fixed** the HUD", "Nested item", "Fixes"]);

        assert_eq!(parse_digest(&format!("SHA256:{DIGEST}")), Some(DIGEST.to_ascii_lowercase()));
        let bad =
            ["sha256:abc".to_owned(), format!("sha512:{DIGEST}"), format!("sha256:{}g", &DIGEST[1..]), DIGEST.into()];
        for bad in bad {
            assert_eq!(parse_digest(&bad), None, "{bad}");
        }
    }
}
