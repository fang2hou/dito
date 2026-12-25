//! Whether the service a cloud speech configuration uses also runs text models under the same key, and where
//! (`design:onboarding/cloud/text-model`). The answer is always on the host of the speech address, so a key never
//! reaches a server it was not given for, nor another region of the same service.

use reqwest::Url;
use serde_json::Value;

const CHAT_PATH: &str = "/chat/completions";
const BEARER_KEY: &str = "Bearer {{api_key}}";

/// The regional hosts take the same requests at the same path (openrouter.ai/docs/guides/features/in-region-routing).
const OPENROUTER_HOSTS: [&str; 3] = ["openrouter.ai", "eu.openrouter.ai", "us.openrouter.ai"];
const OPENROUTER_API: &str = "/api/v1";

/// Each region has its own host and keys, and serves its own API and the OpenAI-compatible one on that host
/// (alibabacloud.com/help/en/model-studio/base-url).
const DASHSCOPE_HOSTS: [&str; 4] = [
    "dashscope.aliyuncs.com",
    "dashscope-intl.aliyuncs.com",
    "dashscope-us.aliyuncs.com",
    "cn-hongkong.dashscope.aliyuncs.com",
];
/// After the name of the workspace, which is one label.
const DASHSCOPE_WORKSPACE_HOSTS: [&str; 6] = [
    "cn-beijing.maas.aliyuncs.com",
    "cn-hongkong.maas.aliyuncs.com",
    "ap-southeast-1.maas.aliyuncs.com",
    "ap-northeast-1.maas.aliyuncs.com",
    "us-east-1.maas.aliyuncs.com",
    "eu-central-1.maas.aliyuncs.com",
];
const DASHSCOPE_API: &str = "/api/v1";
const DASHSCOPE_COMPATIBLE_API: &str = "/compatible-mode/v1";

/// The base URL for text of the service that `config`, a speech request JSON, posts to. `None` when it is not known
/// to run text models with the same key.
pub fn text_base_url(config: &Value) -> Option<String> {
    let request = &config["request"];
    let bearer = request["headers"]
        .as_object()?
        .iter()
        .any(|(name, value)| name.eq_ignore_ascii_case("authorization") && value == BEARER_KEY);
    if !bearer || request["method"] != "POST" {
        return None;
    }
    let base = config["connection"]["base_url"].as_str()?.trim().trim_end_matches('/');
    let path = request["path"].as_str()?;
    if let Some(prefix) = path.strip_suffix(CHAT_PATH) {
        return Some(format!("{base}{prefix}")).filter(|base| Url::parse(base).is_ok());
    }
    let url = Url::parse(base).ok()?;
    if url.scheme() != "https" || url.port().is_some() {
        return None;
    }
    let host = url.host_str()?;
    if OPENROUTER_HOSTS.contains(&host) && url.path() == OPENROUTER_API {
        return Some(base.to_owned());
    }
    (is_dashscope(host) && url.path() == DASHSCOPE_API).then(|| format!("https://{host}{DASHSCOPE_COMPATIBLE_API}"))
}

/// Whether a key given for `known` may stay with `address`: both name the same server.
pub fn same_server(known: &str, address: &str) -> bool {
    let origin = |address: &str| Url::parse(address.trim()).ok().map(|url| url.origin());
    origin(known).is_some_and(|known| origin(address) == Some(known))
}

fn is_dashscope(host: &str) -> bool {
    DASHSCOPE_HOSTS.contains(&host)
        || host.split_once('.').is_some_and(|(_, region)| DASHSCOPE_WORKSPACE_HOSTS.contains(&region))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::CloudAsrTemplate;

    fn template(id: &str) -> Value {
        CloudAsrTemplate::ALL.into_iter().find(|template| template.id == id).unwrap().config()
    }

    fn at(id: &str, base_url: &str) -> Option<String> {
        let mut config = template(id);
        config["connection"]["base_url"] = base_url.into();
        text_base_url(&config)
    }

    #[test]
    fn the_bundled_services_run_text_with_the_same_key() {
        let filled = |id: &str| text_base_url(&template(id));
        assert_eq!(filled("funasr").as_deref(), Some("https://dashscope.aliyuncs.com/compatible-mode/v1"));
        assert_eq!(filled("qwen_asr").as_deref(), Some("https://dashscope.aliyuncs.com/compatible-mode/v1"));
        assert_eq!(filled("openrouter").as_deref(), Some("https://openrouter.ai/api/v1"));
    }

    #[test]
    fn the_text_address_stays_in_the_region_of_the_speech_address() {
        for host in [
            "dashscope-intl.aliyuncs.com",
            "cn-hongkong.dashscope.aliyuncs.com",
            "llm-abc.ap-southeast-1.maas.aliyuncs.com",
            "llm-abc.eu-central-1.maas.aliyuncs.com",
        ] {
            let text = Some(format!("https://{host}/compatible-mode/v1"));
            assert_eq!(at("funasr", &format!("https://{host}/api/v1/")), text);
            assert_eq!(at("qwen_asr", &format!("https://{host}/compatible-mode/v1")), text);
        }
        assert_eq!(
            at("openrouter", "https://eu.openrouter.ai/api/v1").as_deref(),
            Some("https://eu.openrouter.ai/api/v1")
        );
    }

    #[test]
    fn an_address_that_is_not_the_documented_one_fills_nothing() {
        for (id, address) in [
            ("funasr", "https://speech.example/api/v1"),
            ("funasr", "https://dashscope.aliyuncs.com.example/api/v1"),
            ("funasr", "https://llm-abc.moon-1.maas.aliyuncs.com/api/v1"),
            ("funasr", "http://dashscope.aliyuncs.com/api/v1"),
            ("funasr", "https://dashscope.aliyuncs.com:8443/api/v1"),
            ("funasr", "https://dashscope.aliyuncs.com/other"),
            ("openrouter", "https://relay.example/api/v1"),
            ("openrouter", "https://openrouter.ai/api/v2"),
            ("openrouter", ""),
        ] {
            assert_eq!(at(id, address), None, "{id} at {address}");
        }
    }

    #[test]
    fn an_edited_request_qualifies_only_as_a_chat_request_with_the_key_as_bearer() {
        let mut config = template("funasr");
        config["connection"]["base_url"] = "https://speech.example/".into();
        config["request"]["path"] = "/v1/chat/completions".into();
        assert_eq!(text_base_url(&config).as_deref(), Some("https://speech.example/v1"));

        let edited = |pointer: &str, value: Value| {
            let mut config = config.clone();
            *config.pointer_mut(pointer).unwrap() = value;
            text_base_url(&config)
        };
        assert_eq!(edited("/request/path", "/v1/audio/transcriptions".into()), None);
        assert_eq!(edited("/request/method", "PUT".into()), None);
        assert_eq!(edited("/request/headers/Authorization", "Token {{api_key}}".into()), None);
        assert_eq!(edited("/request/headers", serde_json::json!({ "X-Key": "{{api_key}}" })), None);
    }

    #[test]
    fn a_key_stays_with_its_server_only() {
        let known = "https://openrouter.ai/api/v1";
        assert!(same_server(known, "https://openrouter.ai/api/"));
        for other in ["https://eu.openrouter.ai/api/v1", "http://openrouter.ai/api/v1", "openrouter.ai", ""] {
            assert!(!same_server(known, other), "{other}");
        }
    }
}
