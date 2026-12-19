//! The base URL model files are downloaded from instead of `https://huggingface.co`, chosen by the user.

use std::fmt;

use serde::{Deserialize, Serialize};

pub const DEFAULT_HF_ENDPOINT: &str = "https://huggingface.co";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HfEndpointError {
    #[error("the endpoint must start with https://")]
    NotHttps,
    #[error("the endpoint is not a plain https base URL: {0}")]
    Malformed(&'static str),
}

/// A validated `https://` base URL without a trailing slash, such as `https://mirror.example.com` or
/// `https://example.com/hf`. It is checked when parsed, so a value read from `config.toml` or typed in Settings can
/// never hold anything else. The path of a model file (`/<repo>/resolve/<revision>/<file>`) is appended to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HfEndpoint(String);

impl HfEndpoint {
    /// Surrounding whitespace and trailing slashes are dropped, the scheme and host are lowercased. A query, a
    /// fragment, credentials and anything that is not https are rejected.
    pub fn parse(input: &str) -> Result<Self, HfEndpointError> {
        let input = input.trim();
        let rest = match input.get(..8) {
            Some(scheme) if scheme.eq_ignore_ascii_case("https://") => &input[8..],
            _ => return Err(HfEndpointError::NotHttps),
        };
        Self::from_authority_and_path(rest)
    }

    /// For tests against a server on this machine, which cannot speak https. Only built for tests (the `test-support`
    /// feature), and not reachable from `config.toml`: only [`parse`](Self::parse) is used when a file is read.
    #[cfg(any(test, feature = "test-support"))]
    pub fn loopback_http_for_tests(input: &str) -> Result<Self, HfEndpointError> {
        let rest = input.trim().strip_prefix("http://").ok_or(HfEndpointError::NotHttps)?;
        let host = rest.split(['/', ':']).next().unwrap_or_default();
        if !matches!(host, "127.0.0.1" | "localhost") {
            return Err(HfEndpointError::NotHttps);
        }
        let mut endpoint = Self::from_authority_and_path(rest)?;
        endpoint.0.replace_range(..8, "http://");
        Ok(endpoint)
    }

    fn from_authority_and_path(rest: &str) -> Result<Self, HfEndpointError> {
        let rest = rest.trim_end_matches('/');
        if !rest.is_ascii() || rest.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\') {
            return Err(HfEndpointError::Malformed("only plain ASCII without spaces"));
        }
        if rest.contains(['?', '#']) {
            return Err(HfEndpointError::Malformed("no query or fragment"));
        }
        let (authority, path) = rest.split_once('/').map_or((rest, ""), |(authority, path)| (authority, path));
        if authority.contains('@') {
            return Err(HfEndpointError::Malformed("no credentials"));
        }
        if !valid_authority(authority) {
            return Err(HfEndpointError::Malformed("the host is missing or invalid"));
        }
        let authority = authority.to_ascii_lowercase();
        Ok(Self(if path.is_empty() { format!("https://{authority}") } else { format!("https://{authority}/{path}") }))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The authority, port included, as shown to the user: `https://mirror.example.com:8443/hf` is
    /// `mirror.example.com:8443`.
    pub fn host(&self) -> &str {
        let rest = self.0.split_once("://").map_or(self.0.as_str(), |(_, rest)| rest);
        rest.split('/').next().unwrap_or(rest)
    }

    pub fn is_default(&self) -> bool {
        self.0 == DEFAULT_HF_ENDPOINT
    }
}

fn valid_authority(authority: &str) -> bool {
    let (host_ok, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((literal, after)) = bracketed.split_once(']') else { return false };
        let literal_ok =
            literal.contains(':') && literal.bytes().all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.'));
        match (after, after.strip_prefix(':')) {
            ("", _) => (literal_ok, None),
            (_, Some(port)) => (literal_ok, Some(port)),
            _ => return false,
        }
    } else {
        let (host, port) = authority.split_once(':').map_or((authority, None), |(host, port)| (host, Some(port)));
        (valid_host_name(host), port)
    };
    host_ok && port.is_none_or(valid_port)
}

fn valid_host_name(host: &str) -> bool {
    host.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn valid_port(port: &str) -> bool {
    port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|port| port > 0)
}

impl fmt::Display for HfEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for HfEndpoint {
    type Error = HfEndpointError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<HfEndpoint> for String {
    fn from(endpoint: HfEndpoint) -> Self {
        endpoint.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(input: &str) -> String {
        HfEndpoint::parse(input).unwrap().to_string()
    }

    #[test]
    fn normalizes_slashes_case_and_whitespace() {
        assert_eq!(parsed("https://hf-mirror.com"), "https://hf-mirror.com");
        assert_eq!(parsed("  https://hf-mirror.com/// "), "https://hf-mirror.com");
        assert_eq!(parsed("HTTPS://HF-Mirror.com/Hub/"), "https://hf-mirror.com/Hub");
        assert_eq!(parsed("https://mirror.example.com:8443/hf"), "https://mirror.example.com:8443/hf");
        assert_eq!(parsed("https://[::1]:8443/"), "https://[::1]:8443");
        assert_eq!(parsed("https://192.168.1.2"), "https://192.168.1.2");
        assert!(parsed("https://huggingface.co/") == DEFAULT_HF_ENDPOINT);
        assert!(HfEndpoint::parse("https://huggingface.co/").unwrap().is_default());
        assert_eq!(HfEndpoint::parse("https://mirror.example.com:8443/hf").unwrap().host(), "mirror.example.com:8443");
    }

    #[test]
    fn rejects_anything_but_a_plain_https_base_url() {
        for (input, expected) in [
            ("http://hf-mirror.com", HfEndpointError::NotHttps),
            ("ftp://hf-mirror.com", HfEndpointError::NotHttps),
            ("hf-mirror.com", HfEndpointError::NotHttps),
            ("", HfEndpointError::NotHttps),
            ("https", HfEndpointError::NotHttps),
        ] {
            assert_eq!(HfEndpoint::parse(input), Err(expected), "{input:?}");
        }
        for input in [
            "https://",
            "https:///path",
            "https://user:pw@hf-mirror.com",
            "https://hf-mirror.com?x=1",
            "https://hf-mirror.com/#top",
            "https://hf mirror.com",
            "https://hf-mirror.com:port",
            "https://hf-mirror.com:",
            "https://.com",
            "https://ミラー.example",
            "https://a:b:80",
            "https://:::",
            "https://hf-mirror.com:0",
            "https://hf-mirror.com:99999",
            "https://hf-mirror.com:080808",
            "https://[::1",
            "https://[::1]x:443",
            "https://a..b",
            "https://-a.example",
        ] {
            assert!(matches!(HfEndpoint::parse(input), Err(HfEndpointError::Malformed(_))), "{input:?}");
        }
    }

    #[test]
    fn config_boundary_rejects_a_bad_value_and_keeps_a_good_one_normalized() {
        #[derive(Deserialize, Serialize)]
        struct Holder {
            endpoint: Option<HfEndpoint>,
        }
        let ok: Holder = toml::from_str("endpoint = 'https://hf-mirror.com/'").unwrap();
        assert_eq!(toml::to_string(&ok).unwrap().trim(), "endpoint = \"https://hf-mirror.com\"");
        let none: Holder = toml::from_str("").unwrap();
        assert_eq!(none.endpoint, None);
        for bad in ["http://hf-mirror.com", "https://", "not a url"] {
            assert!(toml::from_str::<Holder>(&format!("endpoint = '{bad}'")).is_err(), "{bad}");
        }
    }

    #[test]
    fn loopback_http_is_only_for_this_machine() {
        assert_eq!(
            HfEndpoint::loopback_http_for_tests("http://127.0.0.1:9000/").unwrap().as_str(),
            "http://127.0.0.1:9000"
        );
        assert!(HfEndpoint::loopback_http_for_tests("http://example.com").is_err());
        assert!(HfEndpoint::loopback_http_for_tests("https://127.0.0.1").is_err());
    }
}
