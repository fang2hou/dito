//! Puts the user's Hugging Face endpoint in front of the download URLs of a model file.
//!
//! Only URLs under the Hugging Face origin are rewritten; the path (`/<repo>/resolve/<revision>/<file>`) is kept, so the
//! pinned revision, the compiled-in size and the SHA-256 apply to the endpoint's bytes exactly as they do to Hugging
//! Face's.

use dito_core::config::{DEFAULT_HF_ENDPOINT, HfEndpoint};

/// The URL of the same file on `endpoint`, or `None` when `url` is not under `origin`.
pub fn rewrite_hf_url(url: &str, origin: &str, endpoint: &HfEndpoint) -> Option<String> {
    let rest = url.strip_prefix(origin)?.strip_prefix('/')?;
    Some(format!("{}/{rest}", endpoint.as_str()))
}

/// The endpoint's URLs first, in the order of the originals they replace, then every original, so Hugging Face stays
/// the fallback. A URL appears once, at its first position. Without an endpoint, or with one that is the origin
/// itself, the list is unchanged.
pub fn prefer_endpoint(candidates: Vec<String>, origin: &str, endpoint: Option<&HfEndpoint>) -> Vec<String> {
    let Some(endpoint) = endpoint.filter(|endpoint| endpoint.as_str() != origin) else {
        return candidates;
    };
    let rewritten = candidates.iter().filter_map(|url| rewrite_hf_url(url, origin, endpoint));
    let mut ordered: Vec<String> = Vec::with_capacity(candidates.len() * 2);
    for url in rewritten.chain(candidates.iter().cloned()) {
        if !ordered.contains(&url) {
            ordered.push(url);
        }
    }
    ordered
}

pub fn is_endpoint_url(url: &str, endpoint: &HfEndpoint) -> bool {
    url.strip_prefix(endpoint.as_str()).is_some_and(|rest| rest.starts_with('/'))
}

pub(crate) const DEFAULT_ORIGIN: &str = DEFAULT_HF_ENDPOINT;

#[cfg(test)]
mod tests {
    use super::*;

    const HF: &str = "https://huggingface.co";
    const FILE: &str = "https://huggingface.co/org/repo/resolve/0123456789abcdef0123456789abcdef01234567/m.onnx";
    const GITHUB: &str = "https://github.com/org/repo/releases/download/v1/model.tar.bz2";

    fn endpoint(text: &str) -> HfEndpoint {
        HfEndpoint::parse(text).unwrap()
    }

    fn mirrored(candidates: &[&str], endpoint: Option<&HfEndpoint>) -> Vec<String> {
        prefer_endpoint(candidates.iter().map(|url| (*url).to_owned()).collect(), HF, endpoint)
    }

    #[test]
    fn rewrites_only_urls_under_the_origin() {
        let mirror = endpoint("https://hf-mirror.com");
        assert_eq!(
            rewrite_hf_url(FILE, HF, &mirror).as_deref(),
            Some("https://hf-mirror.com/org/repo/resolve/0123456789abcdef0123456789abcdef01234567/m.onnx")
        );
        assert_eq!(rewrite_hf_url(GITHUB, HF, &mirror), None);
        assert_eq!(rewrite_hf_url("https://huggingface.co.evil.example/x", HF, &mirror), None);
        assert_eq!(rewrite_hf_url("https://huggingface.co", HF, &mirror), None);
    }

    #[test]
    fn a_path_on_the_endpoint_is_kept() {
        let mirror = endpoint("https://example.com/hub/");
        assert_eq!(
            rewrite_hf_url("https://huggingface.co/a/b/resolve/r/f", HF, &mirror).as_deref(),
            Some("https://example.com/hub/a/b/resolve/r/f")
        );
    }

    #[test]
    fn without_an_endpoint_the_list_is_unchanged() {
        assert_eq!(mirrored(&[FILE], None), [FILE]);
        assert_eq!(mirrored(&[FILE], Some(&endpoint("https://huggingface.co/"))), [FILE]);
    }

    #[test]
    fn the_endpoint_goes_first_and_hugging_face_stays_as_the_fallback() {
        let mirror = endpoint("https://hf-mirror.com/");
        let urls = mirrored(&[FILE], Some(&mirror));
        assert_eq!(urls.len(), 2);
        assert!(urls[0].starts_with("https://hf-mirror.com/org/repo/resolve/"), "{urls:?}");
        assert_eq!(urls[1], FILE);
    }

    #[test]
    fn other_hosts_are_left_alone_and_keep_their_place() {
        let mirror = endpoint("https://hf-mirror.com");
        assert_eq!(mirrored(&[GITHUB], Some(&mirror)), [GITHUB]);
        let urls = mirrored(&["https://cdn.example.com/m.onnx", FILE], Some(&mirror));
        assert_eq!(urls.len(), 3);
        assert!(urls[0].starts_with("https://hf-mirror.com/"), "{urls:?}");
        assert_eq!(urls[1..], ["https://cdn.example.com/m.onnx", FILE]);
    }

    #[test]
    fn a_url_that_is_already_listed_is_not_repeated() {
        let mirror = endpoint("https://hf-mirror.com");
        let on_mirror = rewrite_hf_url(FILE, HF, &mirror).unwrap();
        let urls = mirrored(&[&on_mirror, FILE, FILE], Some(&mirror));
        assert_eq!(urls, [on_mirror, FILE.to_owned()]);

        let twice = mirrored(&[FILE, FILE], Some(&mirror));
        assert_eq!(twice.len(), 2);
    }

    #[test]
    fn recognizes_the_endpoints_own_urls() {
        let mirror = endpoint("https://hf-mirror.com");
        assert!(is_endpoint_url("https://hf-mirror.com/a/b", &mirror));
        assert!(!is_endpoint_url("https://hf-mirror.com.evil.example/a", &mirror));
        assert!(!is_endpoint_url(FILE, &mirror));
    }
}
