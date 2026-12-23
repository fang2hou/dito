use std::collections::HashMap;
use std::sync::Mutex;

use dito_core::secrets::{SecretError, SecretStore};
use security_framework::base::Error;
use security_framework::item::{ItemClass, ItemSearchOptions};
use security_framework::passwords;

/// `errSecItemNotFound`.
const ITEM_NOT_FOUND: i32 = -25300;

/// API keys in the login keychain (generic passwords under one service name).
///
/// Reading a key's data can make macOS ask for the login keychain password, so each key is read at most once per
/// process and kept in memory, and [`SecretStore::has`] asks only for the item's attributes, which never prompts.
/// The data protection keychain would avoid the prompt altogether, but it needs a provisioning profile with a
/// keychain access group, which a Developer ID build does not have.
pub struct KeychainSecrets {
    service: String,
    cache: Cache,
}

impl KeychainSecrets {
    pub fn new() -> Self {
        Self::with_service(dito_core::identity::BUNDLE_ID)
    }

    pub fn with_service(service: &str) -> Self {
        Self { service: service.into(), cache: Cache::default() }
    }

    fn read(&self, account: &str) -> Result<Option<String>, Error> {
        match passwords::get_generic_password(&self.service, account) {
            Ok(bytes) => Ok(String::from_utf8(bytes).ok()),
            Err(e) if e.code() == ITEM_NOT_FOUND => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Attributes only: without `kSecReturnData` the item is not decrypted, so its access control never prompts.
    fn exists(&self, account: &str) -> Result<bool, Error> {
        let found = ItemSearchOptions::new()
            .class(ItemClass::generic_password())
            .service(&self.service)
            .account(account)
            .load_attributes(true)
            .search();
        match found {
            Ok(items) => Ok(!items.is_empty()),
            Err(e) if e.code() == ITEM_NOT_FOUND => Ok(false),
            Err(e) => Err(e),
        }
    }
}

impl Default for KeychainSecrets {
    fn default() -> Self {
        Self::new()
    }
}

fn backend_error(error: Error) -> SecretError {
    SecretError::Backend(error.to_string())
}

impl SecretStore for KeychainSecrets {
    fn get(&self, account: &str) -> Result<Option<String>, SecretError> {
        self.cache.get(account, || self.read(account)).map_err(backend_error)
    }

    fn has(&self, account: &str) -> bool {
        self.cache.has(account, || self.exists(account))
    }

    fn set(&self, account: &str, value: &str) -> Result<(), SecretError> {
        self.cache
            .write(account, Some(value), || passwords::set_generic_password(&self.service, account, value.as_bytes()))
            .map_err(backend_error)
    }

    fn delete(&self, account: &str) -> Result<(), SecretError> {
        self.cache
            .write(account, None, || match passwords::delete_generic_password(&self.service, account) {
                Err(e) if e.code() == ITEM_NOT_FOUND => Ok(()),
                other => other,
            })
            .map_err(backend_error)
    }
}

/// What this process knows of each account: `Some(Some(key))` read or written, `Some(None)` known to be absent.
/// The cache is process-scoped, so external Keychain edits (such as in Keychain Access) take effect on restart.
///
/// The lock is held across the Keychain call, so two threads that want the same key wait for one read instead of
/// raising two password prompts. A failed call caches nothing, so a prompt that was refused is asked again next time.
#[derive(Default)]
struct Cache(Mutex<HashMap<String, Option<String>>>);

impl Cache {
    fn get(
        &self,
        account: &str,
        read: impl FnOnce() -> Result<Option<String>, Error>,
    ) -> Result<Option<String>, Error> {
        let mut known = self.0.lock().expect("keychain cache mutex poisoned");
        if let Some(value) = known.get(account) {
            return Ok(value.clone());
        }
        let value =
            read().inspect_err(|error| tracing::warn!(%error, account, "could not read the key from the Keychain"))?;
        known.insert(account.to_owned(), value.clone());
        Ok(value)
    }

    /// A key found this way is not read, so only its absence is remembered.
    fn has(&self, account: &str, exists: impl FnOnce() -> Result<bool, Error>) -> bool {
        let mut known = self.0.lock().expect("keychain cache mutex poisoned");
        if let Some(value) = known.get(account) {
            return value.is_some();
        }
        match exists() {
            Ok(true) => true,
            Ok(false) => {
                known.insert(account.to_owned(), None);
                false
            }
            Err(error) => {
                tracing::warn!(%error, account, "could not look the key up in the Keychain");
                false
            }
        }
    }

    /// After a failed write the Keychain may hold either value, so the account is read again next time.
    fn write(
        &self,
        account: &str,
        value: Option<&str>,
        write: impl FnOnce() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut known = self.0.lock().expect("keychain cache mutex poisoned");
        let result = write();
        match result {
            Ok(()) => known.insert(account.to_owned(), value.map(str::to_owned)),
            Err(_) => known.remove(account),
        };
        result
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn denied() -> Error {
        Error::from_code(-128)
    }

    #[test]
    fn a_key_is_read_once_and_then_served_from_memory() {
        let cache = Cache::default();
        let reads = Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Ok(Some("key".to_owned()))
        };
        assert_eq!(cache.get("asr.funasr", read).unwrap().as_deref(), Some("key"));
        assert_eq!(cache.get("asr.funasr", read).unwrap().as_deref(), Some("key"));
        assert!(cache.has("asr.funasr", || panic!("a key in memory needs no lookup")));
        assert_eq!(reads.get(), 1);
    }

    #[test]
    fn has_never_reads_and_remembers_only_an_absence() {
        let cache = Cache::default();
        let lookups = Cell::new(0);
        let found = || {
            lookups.set(lookups.get() + 1);
            Ok(true)
        };
        assert!(cache.has("polish.compat", found));
        assert!(cache.has("polish.compat", found));
        assert_eq!(lookups.get(), 2, "a key that exists is not cached unread");

        assert!(!cache.has("polish.azure", || Ok(false)));
        assert!(!cache.has("polish.azure", || panic!("a known absence needs no lookup")));
        assert_eq!(cache.get("polish.azure", || panic!("nor a read")).unwrap(), None);
    }

    #[test]
    fn writes_update_memory_and_failures_forget_it() {
        let cache = Cache::default();
        cache.write("asr.qwen_asr", Some("new"), || Ok(())).unwrap();
        assert_eq!(cache.get("asr.qwen_asr", || panic!("a written key is in memory")).unwrap().as_deref(), Some("new"));
        cache.write("asr.qwen_asr", None, || Ok(())).unwrap();
        assert!(!cache.has("asr.qwen_asr", || panic!("a deleted key is known to be gone")));

        assert!(cache.write("asr.qwen_asr", Some("other"), || Err(denied())).is_err());
        assert_eq!(cache.get("asr.qwen_asr", || Ok(Some("on disk".to_owned()))).unwrap().as_deref(), Some("on disk"));
    }

    #[test]
    fn a_refused_read_is_asked_again() {
        let cache = Cache::default();
        assert!(cache.get("asr.funasr", || Err(denied())).is_err(), "a refusal is not an absent key");
        assert!(!cache.has("asr.funasr", || Err(denied())));
        assert_eq!(cache.get("asr.funasr", || Ok(Some("key".to_owned()))).unwrap().as_deref(), Some("key"));
    }
}
