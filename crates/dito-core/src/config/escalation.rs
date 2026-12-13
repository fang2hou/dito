use serde::{Deserialize, Serialize};

/// A text model named the way the settings already store one: the catalog id of a local model, or the id of one of
/// the text model's cloud configurations, whose key stays in the Keychain under that configuration's account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextModelRef {
    Local(String),
    Cloud(String),
}

impl TextModelRef {
    pub fn id(&self) -> &str {
        match self {
            Self::Local(id) | Self::Cloud(id) => id,
        }
    }

    /// An empty id names nothing.
    pub fn is_set(&self) -> bool {
        !self.id().trim().is_empty()
    }
}

/// Tiered polish: dictations that are long, or spoken into listed apps, are polished by a second text model, with
/// the text model as the fallback (`polish_tier::select_tier`). Off until the user sets it up, so a dictation polishes
/// exactly as without it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolishEscalation {
    pub enabled: bool,
    /// The secondary text model. `None` escalates nothing.
    pub target: Option<TextModelRef>,
    /// A transcript of at least this many characters escalates. `None` or 0 sets no length condition: a policy that
    /// sends every dictation to one model is the text model setting itself.
    pub min_chars: Option<usize>,
    /// A dictation into an app with one of these bundle ids escalates, compared without ASCII case.
    pub app_bundle_ids: Vec<String>,
}
