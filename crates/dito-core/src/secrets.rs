use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("{0}")]
    Backend(String),
}

/// The app uses the macOS keychain; tests use [`MemorySecrets`].
pub trait SecretStore: Send + Sync {
    fn get(&self, account: &str) -> Option<String>;
    /// Whether a key is stored, without reading it. Settings only ever asks this: reading a Keychain key can ask for
    /// the login password, while this check never does.
    fn has(&self, account: &str) -> bool;
    fn set(&self, account: &str, value: &str) -> Result<(), SecretError>;
    fn delete(&self, account: &str) -> Result<(), SecretError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Asr,
    Text,
}

pub fn text_account(id: &str) -> String {
    format!("polish.{id}")
}

pub fn asr_account(id: &str) -> String {
    format!("asr.{id}")
}

#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, String>>);

impl SecretStore for MemorySecrets {
    fn get(&self, account: &str) -> Option<String> {
        self.0.lock().expect("secrets mutex poisoned").get(account).cloned()
    }
    fn has(&self, account: &str) -> bool {
        self.0.lock().expect("secrets mutex poisoned").contains_key(account)
    }
    fn set(&self, account: &str, value: &str) -> Result<(), SecretError> {
        self.0.lock().expect("secrets mutex poisoned").insert(account.into(), value.into());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), SecretError> {
        self.0.lock().expect("secrets mutex poisoned").remove(account);
        Ok(())
    }
}
