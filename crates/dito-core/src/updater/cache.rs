//! The last release manifest and its ETag, so a repeated check can be a conditional request answered with `304`. Kept apart from `config.toml`: it is disposable, and a corrupt file reads as no cache.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::types::{MANIFEST_SCHEMA, ReleaseManifest};

pub const CACHE_FILE_NAME: &str = "updater_cache.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateCache {
    pub etag: Option<String>,
    pub feed_url: String,
    pub manifest: ReleaseManifest,
    pub checked_at_unix: i64,
}

pub fn cache_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CACHE_FILE_NAME)
}

/// A cache of another manifest schema reads as no cache, as the network check would refuse it.
pub fn load(path: &Path) -> Option<UpdateCache> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<UpdateCache>(&bytes).ok().filter(|cache| cache.manifest.schema == MANIFEST_SCHEMA)
}

pub fn store(path: &Path, cache: &UpdateCache) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(cache).map_err(std::io::Error::other)?;
    write_atomically(path, &bytes)
}

/// A reader sees the old file or the new one, never a partial write. The temporary name is unique per call, so
/// concurrent writers in one or several processes never share it.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::types::ManifestChannels;

    #[test]
    fn a_stored_cache_reads_back_and_a_corrupt_one_reads_as_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = cache_path(dir.path());
        assert_eq!(load(&path), None);
        let cache = UpdateCache {
            etag: Some("W/\"abc\"".into()),
            feed_url: "https://example.com/releases/v1.json".into(),
            manifest: ReleaseManifest {
                schema: MANIFEST_SCHEMA,
                generated_at: None,
                channels: ManifestChannels::default(),
            },
            checked_at_unix: 7,
        };
        store(&path, &cache).unwrap();
        assert_eq!(load(&path).as_ref(), Some(&cache));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no temporary file is left behind");
        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(load(&path), None);
        let mut other_schema = cache.clone();
        other_schema.manifest.schema = MANIFEST_SCHEMA + 1;
        store(&path, &other_schema).unwrap();
        assert_eq!(load(&path), None);
    }
}
