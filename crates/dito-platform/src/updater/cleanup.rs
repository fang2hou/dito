//! Removes what earlier updates left on disk. Everything is matched by its place and by the exact name Dito gives it, so
//! a file of the user is never touched.

use std::io;
use std::path::Path;

use dito_core::updater::is_release_image_name;

use super::bundle_identifier_at;
use super::staging::APP_NAME;

/// Only the helper that holds the helper lock may call it, before it downloads anything. Removes:
/// - release images beside `offered_image`, and their partial files, except those of `offered_image` itself;
/// - the app staged for an earlier install;
/// - copies of `target_app` a swap left next to it, unless `target_app` itself is missing or not a readable app, since
///   one of them may then be the only copy.
///
/// Best effort: it goes through all of them and returns the first error.
pub fn remove_update_leftovers(offered_image: &Path, staging_dir: &Path, target_app: &Path) -> io::Result<()> {
    let offered = offered_image.file_name().unwrap_or_default().to_string_lossy();
    let images = offered_image.parent().map_or(Ok(()), |downloads| {
        remove_entries(downloads, |name, is_dir| {
            let image = name.strip_suffix(".part").unwrap_or(name);
            !is_dir && image != offered && is_release_image_name(image)
        })
    });
    let staged = remove_entries(staging_dir, |name, is_dir| is_dir && name == APP_NAME);
    let _ = std::fs::remove_dir(staging_dir);
    let copies = match (target_app.parent(), target_app.file_name(), bundle_identifier_at(target_app)) {
        (Some(folder), Some(app), Some(_)) => {
            let app = app.to_string_lossy();
            remove_entries(folder, |name, is_dir| is_dir && is_swap_copy(name, &app))
        }
        _ => Ok(()),
    };
    images.and(staged).and(copies)
}

/// `.<app>.<kind>.<pid>-<n>`, the names `swap` gives.
fn is_swap_copy(name: &str, app: &str) -> bool {
    let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_prefix(app)?.strip_prefix('.')?.split_once('.'))
        .filter(|(kind, _)| matches!(*kind, "new" | "backup" | "failed"))
        .and_then(|(_, tag)| tag.split_once('-'))
        .is_some_and(|(pid, n)| number(pid) && number(n))
}

/// Removes the entries of `dir` whose name and kind (`true` for a folder, never for a link to one) `matches` accepts.
/// A missing `dir` has none.
pub(super) fn remove_entries(dir: &Path, matches: impl Fn(&str, bool) -> bool) -> io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut first_error = None;
    for entry in entries {
        let removed = entry.and_then(|entry| {
            let is_dir = entry.file_type()?.is_dir();
            if !matches(&entry.file_name().to_string_lossy(), is_dir) {
                return Ok(());
            }
            if is_dir { std::fs::remove_dir_all(entry.path()) } else { std::fs::remove_file(entry.path()) }
        });
        match removed {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                first_error.get_or_insert(error);
            }
            _ => {}
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        image: PathBuf,
        staging: PathBuf,
        target: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let image = dir.path().join("downloads/Dito-v1.0.1-alpha.10-macos-arm64.dmg");
            let staging = dir.path().join("staging");
            let target = dir.path().join("Applications/Dito.app");
            for folder in [image.parent().unwrap(), &staging, &target.join("Contents")] {
                std::fs::create_dir_all(folder).unwrap();
            }
            Self { _dir: dir, image, staging, target }
        }

        fn write_info_plist(&self) {
            let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.fang2hou.dito</string></dict></plist>"#;
            std::fs::write(self.target.join("Contents/Info.plist"), plist).unwrap();
        }

        fn clean(&self) {
            remove_update_leftovers(&self.image, &self.staging, &self.target).unwrap();
        }
    }

    #[test]
    fn old_images_and_staged_apps_go_and_the_offered_image_and_other_files_stay() {
        let f = Fixture::new();
        let downloads = f.image.parent().unwrap();
        for name in [
            "Dito-v1.0.1-alpha.10-macos-arm64.dmg",
            "Dito-v1.0.1-alpha.10-macos-arm64.dmg.part",
            "Dito-v1.0.1-alpha.9-macos-arm64.dmg",
            "Dito-v1.0.0-macos-arm64.dmg.part",
            "Dito-notes-macos-arm64.dmg",
            "holiday.dmg",
        ] {
            std::fs::write(downloads.join(name), b"x").unwrap();
        }
        std::fs::create_dir_all(f.staging.join("Dito.app/Contents")).unwrap();
        f.clean();
        assert_eq!(
            names(downloads),
            [
                "Dito-notes-macos-arm64.dmg",
                "Dito-v1.0.1-alpha.10-macos-arm64.dmg",
                "Dito-v1.0.1-alpha.10-macos-arm64.dmg.part",
                "holiday.dmg",
            ]
        );
        assert!(!f.staging.exists());

        std::fs::create_dir_all(f.staging.join("Dito.app")).unwrap();
        std::fs::write(f.staging.join("mine.txt"), b"x").unwrap();
        f.clean();
        assert_eq!(names(&f.staging), ["mine.txt"]);
    }

    #[test]
    fn copies_next_to_the_app_go_only_while_the_app_itself_is_there() {
        let copies = [".Dito.app.backup.12-0", ".Dito.app.failed.12-1", ".Dito.app.new.12-2"];
        let others = [".Dito.app.backup.old", ".Dito.app.other.1-0", ".Other.app.backup.12-0", "Dito.app"];
        for readable in [false, true] {
            let f = Fixture::new();
            let folder = f.target.parent().unwrap();
            for name in copies.iter().chain(&others) {
                std::fs::create_dir_all(folder.join(name)).unwrap();
            }
            if readable {
                f.write_info_plist();
            }
            f.clean();
            let left = names(folder);
            assert!(others.iter().all(|name| left.iter().any(|kept| kept == name)), "{left:?}");
            for copy in copies {
                assert_eq!(left.iter().any(|kept| kept == copy), !readable, "{copy}, readable app: {readable}");
            }
        }
    }
}
