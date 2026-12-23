//! Key fields in Settings never hold a stored key. Reading one from the Keychain can ask for the login password, so
//! opening a page only asks whether a key exists, and a field over a stored key shows a mask in its place. The stored
//! key is read only when it is used: by a connection test or by dictation.

use std::borrow::Cow;
use std::collections::HashSet;

use dito_core::secrets::{SecretError, SecretStore};

const MASK_CHAR: char = '\u{2022}';

/// Stands for the stored key in a masked field, which draws every character the same, so it looks like a key.
pub(crate) const MASK: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

/// What a key field shows for an account: the mask over a stored key, nothing otherwise.
pub(crate) fn shown(secrets: &dyn SecretStore, account: &str) -> String {
    if secrets.has(account) { MASK.to_owned() } else { String::new() }
}

/// The accounts that have a stored key, without reading any of them.
pub(crate) fn keyed(secrets: &dyn SecretStore, accounts: impl IntoIterator<Item = String>) -> HashSet<String> {
    accounts.into_iter().filter(|account| secrets.has(account)).collect()
}

/// The key a field holds after an edit. The mask never becomes part of a key, so typing into the mask or deleting
/// from it starts a new key (an emptied field removes the stored one).
pub(crate) fn typed(value: &str) -> Cow<'_, str> {
    if value.contains(MASK_CHAR) { Cow::Owned(value.replace(MASK_CHAR, "")) } else { Cow::Borrowed(value) }
}

/// The key to use: the stored one while the field still shows the mask.
pub(crate) fn resolve(secrets: &dyn SecretStore, account: &str, field: String) -> Result<String, SecretError> {
    if field == MASK { Ok(secrets.get(account)?.unwrap_or_default()) } else { Ok(field) }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use dito_core::secrets::MemorySecrets;

    use super::*;

    /// Counts the reads that return a key's data, the only Keychain call that can prompt, and the metadata-only
    /// existence checks.
    #[derive(Default)]
    pub(crate) struct RecordingSecrets {
        inner: MemorySecrets,
        gets: AtomicUsize,
        hases: AtomicUsize,
    }

    impl RecordingSecrets {
        pub(crate) fn gets(&self) -> usize {
            self.gets.load(Ordering::SeqCst)
        }

        pub(crate) fn hases(&self) -> usize {
            self.hases.load(Ordering::SeqCst)
        }
    }

    impl SecretStore for RecordingSecrets {
        fn get(&self, account: &str) -> Result<Option<String>, SecretError> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            self.inner.get(account)
        }
        fn has(&self, account: &str) -> bool {
            self.hases.fetch_add(1, Ordering::SeqCst);
            self.inner.has(account)
        }
        fn set(&self, account: &str, value: &str) -> Result<(), SecretError> {
            self.inner.set(account, value)
        }
        fn delete(&self, account: &str) -> Result<(), SecretError> {
            self.inner.delete(account)
        }
    }

    #[test]
    fn showing_key_fields_and_readiness_never_reads_a_key() {
        let secrets = RecordingSecrets::default();
        secrets.set("asr.qwen_asr", "sk-stored").unwrap();
        assert_eq!(shown(&secrets, "asr.qwen_asr"), MASK);
        assert_eq!(shown(&secrets, "asr.funasr"), "");
        let accounts = ["asr.qwen_asr", "asr.funasr", "asr.openrouter"].map(str::to_owned);
        assert_eq!(keyed(&secrets, accounts), HashSet::from(["asr.qwen_asr".to_owned()]));
        assert_eq!(secrets.gets(), 0);
        assert_eq!(secrets.hases(), 5);
    }

    #[test]
    fn the_mask_never_becomes_part_of_a_key() {
        assert_eq!(typed(MASK), "");
        assert_eq!(typed(&MASK[..MASK.len() - MASK_CHAR.len_utf8()]), "", "a deletion from the mask empties it");
        assert_eq!(typed(&format!("{MASK}sk-new")), "sk-new", "typing after the mask starts a new key");
        assert_eq!(typed("sk-pasted"), "sk-pasted");
        assert!(matches!(typed("sk-pasted"), Cow::Borrowed(_)));
    }

    #[test]
    fn only_a_field_left_masked_reads_the_stored_key() {
        let secrets = RecordingSecrets::default();
        secrets.set("asr.qwen_asr", "sk-stored").unwrap();
        assert_eq!(resolve(&secrets, "asr.qwen_asr", "sk-typed".into()).unwrap(), "sk-typed");
        assert_eq!(secrets.gets(), 0);
        assert_eq!(resolve(&secrets, "asr.qwen_asr", MASK.into()).unwrap(), "sk-stored");
        assert_eq!(secrets.gets(), 1);
    }
}
