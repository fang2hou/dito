//! Ignored by default because it touches the user's real login keychain:
//!   cargo test -p dito-platform --test keychain -- --ignored

use dito_core::secrets::SecretStore;
use dito_platform::KeychainSecrets;

#[test]
#[ignore = "touches the real login keychain"]
fn set_get_overwrite_delete() {
    let s = KeychainSecrets::with_service(&format!("com.fang2hou.dito.test.{}", std::process::id()));
    assert_eq!(s.get("asr.azure").unwrap(), None);
    assert!(!s.has("asr.azure"));
    s.set("asr.azure", "key-1").unwrap();
    assert_eq!(s.get("asr.azure").unwrap().as_deref(), Some("key-1"));
    let fresh = KeychainSecrets::with_service(&format!("com.fang2hou.dito.test.{}", std::process::id()));
    assert!(fresh.has("asr.azure"), "the attribute lookup finds a key this process never read");
    s.set("asr.azure", "日本語キー").unwrap();
    assert_eq!(s.get("asr.azure").unwrap().as_deref(), Some("日本語キー"));
    s.delete("asr.azure").unwrap();
    assert_eq!(s.get("asr.azure").unwrap(), None);
    assert!(!s.has("asr.azure"));
    s.delete("asr.azure").unwrap();
}
