use std::sync::Arc;

use dito_core::secrets::SecretError;

use crate::state::AppState;

/// An emptied value removes the secret instead of storing an empty one. The cached engines are dropped either way,
/// since one may hold the old key. A failed write is logged and returned.
pub fn try_store_secret(st: &AppState, account: &str, value: &str) -> Result<(), SecretError> {
    let result = if value.is_empty() { st.secrets.delete(account) } else { st.secrets.set(account, value) };
    st.factory.invalidate_engines();
    result.inspect_err(|e| tracing::warn!("could not store API key: {e}"))
}

/// Runs on the runtime, because reading a key can wait for the login password. Nothing is copied when there is none.
pub fn copy_secret(st: &Arc<AppState>, from: String, to: String) {
    let owner = st.clone();
    st.rt.spawn_blocking(move || match owner.secrets.get(&from) {
        Ok(Some(key)) => drop(try_store_secret(&owner, &to, &key)),
        Ok(None) => {}
        Err(error) => tracing::warn!("could not copy API key: {error}"),
    });
}
