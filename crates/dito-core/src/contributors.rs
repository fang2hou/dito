//! The contributor list of `design:settings/about/contributors` and the avatar request it may make.
//!
//! The list is a snapshot written by `scripts/contributors-snapshot.sh` and bundled with the app; only the avatars are
//! fetched at runtime, from GitHub's avatar host alone (ADR-0008).

use std::time::Duration;

use serde::Deserialize;

const AVATAR_HOST: &str = "avatars.githubusercontent.com";
const AVATAR_TIMEOUT: Duration = Duration::from_secs(15);
/// A 64 px avatar is a few kilobytes; anything far larger is not an avatar.
const AVATAR_MAX_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Contributor {
    pub login: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub avatar_url: String,
}

impl Contributor {
    /// The snapshot falls back to the login already; an empty name from a hand-edited file does the same here.
    pub fn display_name(&self) -> &str {
        let name = self.name.trim();
        if name.is_empty() { &self.login } else { name }
    }

    pub fn profile_url(&self) -> String {
        format!("https://github.com/{}", self.login)
    }

    /// The first letters of the name's first two words, else the login's first letter.
    pub fn initials(&self) -> String {
        let from_name: String = self
            .name
            .split_whitespace()
            .take(2)
            .filter_map(|word| word.chars().next())
            .flat_map(char::to_uppercase)
            .collect();
        if !from_name.is_empty() {
            return from_name;
        }
        self.login.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
    }

    /// The avatar URL, when it points at GitHub's avatar host.
    pub fn allowed_avatar_url(&self) -> Option<&str> {
        is_allowed_avatar_url(&self.avatar_url).then_some(self.avatar_url.as_str())
    }
}

#[derive(Debug, Deserialize)]
struct Snapshot {
    contributors: Vec<Contributor>,
}

/// Entries without a usable login are dropped: they could not link to a profile.
pub fn parse_contributors(json: &str) -> Result<Vec<Contributor>, serde_json::Error> {
    let snapshot: Snapshot = serde_json::from_str(json)?;
    Ok(snapshot.contributors.into_iter().filter(|c| is_valid_login(&c.login)).collect())
}

fn is_valid_login(login: &str) -> bool {
    !login.is_empty() && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

pub fn is_allowed_avatar_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.host_str() == Some(AVATAR_HOST)
        && parsed.port().is_none()
        && parsed.username().is_empty()
        && parsed.password().is_none()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvatarFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl AvatarFormat {
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some(Self::Jpeg)
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
            Some(Self::Webp)
        } else {
            None
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AvatarError {
    #[error("avatar URL is not on {AVATAR_HOST}")]
    Disallowed,
    #[error("avatar request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("avatar request answered {0}")]
    Status(reqwest::StatusCode),
    #[error("avatar is larger than {AVATAR_MAX_BYTES} bytes")]
    TooLarge,
    #[error("avatar is not a PNG, JPEG, GIF or WebP image")]
    UnknownFormat,
}

/// No redirects: the avatar host answers directly, and a redirect could lead off it.
pub fn avatar_http_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(AVATAR_TIMEOUT)
        .user_agent(crate::updater::client::user_agent())
        .build()
}

/// Sends nothing but the GET of the avatar itself: no cookies, tokens or user data.
pub async fn fetch_avatar(client: &reqwest::Client, url: &str) -> Result<(AvatarFormat, Vec<u8>), AvatarError> {
    if !is_allowed_avatar_url(url) {
        return Err(AvatarError::Disallowed);
    }
    let mut response = client.get(url).send().await?;
    if !response.status().is_success() {
        return Err(AvatarError::Status(response.status()));
    }
    if response.content_length().is_some_and(|len| len > AVATAR_MAX_BYTES as u64) {
        return Err(AvatarError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > AVATAR_MAX_BYTES {
            return Err(AvatarError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    let format = AvatarFormat::sniff(&bytes).ok_or(AvatarError::UnknownFormat)?;
    Ok((format, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(login: &str, name: &str) -> Contributor {
        Contributor { login: login.into(), name: name.into(), avatar_url: String::new() }
    }

    #[test]
    fn bundled_snapshot_parses() {
        let json = include_str!("../../dito-app/assets/contributors/contributors.json");
        let contributors = parse_contributors(json).expect("bundled contributors.json parses");
        assert!(!contributors.is_empty());
        for c in &contributors {
            assert!(c.allowed_avatar_url().is_some(), "{} has an avatar off the allowed host", c.login);
        }
    }

    #[test]
    fn parse_drops_entries_without_a_valid_login() {
        let json = r#"{"contributors": [
            {"login": "fang2hou", "name": "Zhou Fang", "avatar_url": "https://avatars.githubusercontent.com/u/1?v=4&s=64"},
            {"login": "", "name": "Nobody"},
            {"login": "../evil", "name": "Path"},
            {"login": "uneco"}
        ]}"#;
        let logins: Vec<_> = parse_contributors(json).unwrap().into_iter().map(|c| c.login).collect();
        assert_eq!(logins, ["fang2hou", "uneco"]);
    }

    #[test]
    fn initials_take_two_words_then_fall_back_to_the_login() {
        assert_eq!(person("fang2hou", "Zhou Fang").initials(), "ZF");
        assert_eq!(person("uneco", "AOKI Yuuto").initials(), "AY");
        assert_eq!(person("x", "Jean Luc Picard").initials(), "JL");
        assert_eq!(person("solo", "madonna").initials(), "M");
        assert_eq!(person("uneco", "  ").initials(), "U");
        assert_eq!(person("uneco", "  ").display_name(), "uneco");
        assert_eq!(person("uneco", "").profile_url(), "https://github.com/uneco");
    }

    #[test]
    fn only_the_github_avatar_host_is_allowed() {
        assert!(is_allowed_avatar_url("https://avatars.githubusercontent.com/u/6694722?v=4&s=64"));
        assert!(!is_allowed_avatar_url("http://avatars.githubusercontent.com/u/1"));
        assert!(!is_allowed_avatar_url("https://avatars.githubusercontent.com.evil.example/u/1"));
        assert!(!is_allowed_avatar_url("https://user@avatars.githubusercontent.com/u/1"));
        assert!(!is_allowed_avatar_url("https://avatars.githubusercontent.com:8443/u/1"));
        assert!(!is_allowed_avatar_url("https://github.com/fang2hou.png"));
        assert!(!is_allowed_avatar_url(""));
    }

    #[test]
    fn sniff_recognizes_avatar_formats() {
        assert_eq!(AvatarFormat::sniff(b"\x89PNG\r\n\x1a\n...."), Some(AvatarFormat::Png));
        assert_eq!(AvatarFormat::sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(AvatarFormat::Jpeg));
        assert_eq!(AvatarFormat::sniff(b"GIF87a...."), Some(AvatarFormat::Gif));
        assert_eq!(AvatarFormat::sniff(b"GIF89a...."), Some(AvatarFormat::Gif));
        assert_eq!(AvatarFormat::sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some(AvatarFormat::Webp));
        assert_eq!(AvatarFormat::sniff(b"<html>"), None);
    }
}
