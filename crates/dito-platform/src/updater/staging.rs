//! Takes `Dito.app` out of a downloaded disk image into a staging folder and proves it is a release build of Dito
//! before anything touches the installed copy.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub const RELEASE_BUNDLE_ID: &str = "com.fang2hou.dito";
pub const RELEASE_TEAM_ID: &str = "H92ZU4GBSY";
pub const APP_NAME: &str = "Dito.app";

const HDIUTIL: &str = "/usr/bin/hdiutil";
const DITTO: &str = "/usr/bin/ditto";
const CODESIGN: &str = "/usr/bin/codesign";
const SPCTL: &str = "/usr/sbin/spctl";

#[derive(Debug, thiserror::Error)]
pub enum StagingError {
    #[error("{program} failed: {detail}")]
    Command { program: &'static str, detail: String },
    #[error("the disk image has no mount point")]
    NoMountPoint,
    #[error("the disk image has no {APP_NAME}")]
    AppMissing,
    #[error("{field} is {found:?}, expected {expected}")]
    IdentityMismatch { field: &'static str, expected: String, found: Option<String> },
    #[error("disk: {0}")]
    Io(#[from] std::io::Error),
}

impl From<StagingError> for dito_core::updater::UpdateError {
    fn from(error: StagingError) -> Self {
        match error {
            StagingError::Io(error) => Self::Io(error.to_string()),
            other => Self::VerificationFailed(other.to_string()),
        }
    }
}

/// Detaches the image when dropped, whichever way staging ends.
#[derive(Debug)]
pub struct MountedDmg {
    mount_point: PathBuf,
}

impl MountedDmg {
    pub fn mount_point(&self) -> &Path {
        &self.mount_point
    }
}

impl Drop for MountedDmg {
    fn drop(&mut self) {
        let detached = Command::new(HDIUTIL).arg("detach").arg("-force").arg(&self.mount_point).output();
        if !detached.as_ref().is_ok_and(|output| output.status.success()) {
            tracing::warn!(mount_point = %self.mount_point.display(), "could not detach the update disk image");
        }
    }
}

/// Mounted without a Finder window and read-only, so nothing on the image can change while it is checked.
pub fn mount_dmg_readonly(dmg_path: &Path) -> Result<MountedDmg, StagingError> {
    let output = run(
        HDIUTIL,
        ["attach".as_ref(), "-nobrowse".as_ref(), "-readonly".as_ref(), "-plist".as_ref(), dmg_path.as_os_str()],
    )?;
    let plist = String::from_utf8_lossy(&output.stdout);
    let mut mount_points = parse_mount_points(&plist).into_iter();
    let mount_point = mount_points.next().ok_or(StagingError::NoMountPoint)?;
    Ok(MountedDmg { mount_point })
}

/// Every `mount-point` string in `hdiutil attach -plist` output, in document order.
pub fn parse_mount_points(plist: &str) -> Vec<PathBuf> {
    const KEY: &str = "<key>mount-point</key>";
    let mut found = Vec::new();
    let mut rest = plist;
    while let Some(at) = rest.find(KEY) {
        rest = rest[at + KEY.len()..].trim_start();
        let Some(value) = rest.strip_prefix("<string>") else { continue };
        let Some(end) = value.find("</string>") else { break };
        found.push(PathBuf::from(unescape_xml(&value[..end])));
        rest = &value[end..];
    }
    found
}

fn unescape_xml(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// `ditto` keeps the extended attributes, resource forks and code signature that a plain recursive copy can lose.
pub fn copy_app_from_mount(mount_point: &Path, staging_dir: &Path) -> Result<PathBuf, StagingError> {
    let source = mount_point.join(APP_NAME);
    if !source.is_dir() {
        return Err(StagingError::AppMissing);
    }
    std::fs::create_dir_all(staging_dir)?;
    let staged = staging_dir.join(APP_NAME);
    if staged.exists() {
        std::fs::remove_dir_all(&staged)?;
    }
    if let Err(error) = ditto(&source, &staged) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(error);
    }
    Ok(staged)
}

/// Mounts `dmg_path`, copies the app into `staging_dir`, detaches, and verifies the copy. The returned app is safe
/// to install.
pub fn stage_release(dmg_path: &Path, staging_dir: &Path) -> Result<PathBuf, StagingError> {
    let staged = {
        let mounted = mount_dmg_readonly(dmg_path)?;
        copy_app_from_mount(mounted.mount_point(), staging_dir)?
    };
    verify_or_cleanup(staged, RELEASE_BUNDLE_ID, RELEASE_TEAM_ID)
}

fn verify_or_cleanup(staged: PathBuf, bundle_id: &str, team_id: &str) -> Result<PathBuf, StagingError> {
    if let Err(error) = verify_staged_app(&staged, bundle_id, team_id) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(error);
    }
    Ok(staged)
}

/// A valid signature, the expected identifier and team, and a Gatekeeper pass (which includes notarization).
pub fn verify_staged_app(
    staged_app: &Path,
    expected_bundle_id: &str,
    expected_team_id: &str,
) -> Result<(), StagingError> {
    let app = staged_app.as_os_str();
    run(CODESIGN, ["--verify".as_ref(), "--deep".as_ref(), "--strict".as_ref(), app])?;
    let details = run(CODESIGN, ["-dvv".as_ref(), app])?;
    let (identifier, team) = parse_codesign_identity(&String::from_utf8_lossy(&details.stderr));
    expect_field("Identifier", expected_bundle_id, identifier)?;
    expect_field("TeamIdentifier", expected_team_id, team)?;
    run(SPCTL, ["--assess".as_ref(), "--type".as_ref(), "execute".as_ref(), "--verbose=4".as_ref(), app])?;
    Ok(())
}

fn expect_field(field: &'static str, expected: &str, found: Option<String>) -> Result<(), StagingError> {
    if found.as_deref() == Some(expected) {
        return Ok(());
    }
    Err(StagingError::IdentityMismatch { field, expected: expected.to_owned(), found })
}

/// `Identifier=` and `TeamIdentifier=` from `codesign -dvv`, which writes its report to stderr.
pub fn parse_codesign_identity(report: &str) -> (Option<String>, Option<String>) {
    let field = |name: &str| {
        report.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('=').map(|value| value.trim().to_owned()))
    };
    (field("Identifier"), field("TeamIdentifier"))
}

pub(crate) fn ditto(source: &Path, dest: &Path) -> Result<(), StagingError> {
    run(DITTO, [source.as_os_str(), dest.as_os_str()]).map(drop)
}

fn run<'a>(program: &'static str, args: impl IntoIterator<Item = &'a OsStr>) -> Result<Output, StagingError> {
    let output = Command::new(program).args(args).output()?;
    if output.status.success() {
        return Ok(output);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = format!("{}: {}", output.status, stderr.trim());
    Err(StagingError::Command { program, detail })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ATTACH_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>system-entities</key>
	<array>
		<dict>
			<key>content-hint</key>
			<string>GUID_partition_scheme</string>
			<key>dev-entry</key>
			<string>/dev/disk9</string>
		</dict>
		<dict>
			<key>content-hint</key>
			<string>Apple_HFS</string>
			<key>dev-entry</key>
			<string>/dev/disk9s1</string>
			<key>mount-point</key>
			<string>/Volumes/Dito 1.0 &amp; More</string>
		</dict>
		<dict>
			<key>mount-point</key>
			<string>/Volumes/Second</string>
		</dict>
	</array>
</dict>
</plist>
"#;

    #[test]
    fn mount_points_come_from_every_entity_in_order() {
        assert_eq!(
            parse_mount_points(ATTACH_PLIST),
            [PathBuf::from("/Volumes/Dito 1.0 & More"), PathBuf::from("/Volumes/Second")]
        );
        assert!(
            parse_mount_points("<plist><dict><key>dev-entry</key><string>/dev/disk9</string></dict></plist>")
                .is_empty()
        );
        assert!(parse_mount_points("<key>mount-point</key><string>/Volumes/cut").is_empty());
    }

    #[test]
    fn codesign_identity_fields_are_read_exactly() {
        let report = "Executable=/tmp/Dito.app/Contents/MacOS/dito\nIdentifier=com.fang2hou.dito\nFormat=app bundle\n\
                      Authority=Developer ID Application: Someone (H92ZU4GBSY)\nTeamIdentifier=H92ZU4GBSY\n";
        let (identifier, team) = parse_codesign_identity(report);
        assert_eq!((identifier.as_deref(), team.as_deref()), (Some(RELEASE_BUNDLE_ID), Some(RELEASE_TEAM_ID)));
        let adhoc = parse_codesign_identity("Identifier=com.fang2hou.dito-dev\nTeamIdentifier=not set\n");
        assert_eq!(adhoc, (Some("com.fang2hou.dito-dev".into()), Some("not set".into())));
        assert!(expect_field("TeamIdentifier", RELEASE_TEAM_ID, adhoc.1).is_err());
        assert!(expect_field("Identifier", RELEASE_BUNDLE_ID, None).is_err());
    }

    /// Creating and attaching an image takes about ten seconds:
    /// `cargo test -p dito-platform --lib updater::staging -- --ignored`.
    #[test]
    #[ignore = "creates and mounts a real disk image"]
    fn a_mounted_image_is_copied_from_and_always_detached() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir_all(source.join("Dito.app/Contents")).unwrap();
        std::fs::write(source.join("Dito.app/Contents/marker"), "release").unwrap();
        let dmg = dir.path().join("Dito.dmg");
        let volume = format!("Dito Update Test {}", std::process::id());
        let created = Command::new(HDIUTIL)
            .args(["create", "-quiet", "-fs", "HFS+", "-format", "UDRO", "-volname", &volume, "-srcfolder"])
            .arg(&source)
            .arg(&dmg)
            .status()
            .unwrap();
        assert!(created.success());

        let mounted = mount_dmg_readonly(&dmg).unwrap();
        let mount_point = mounted.mount_point().to_owned();
        assert!(mount_point.ends_with(&volume), "{}", mount_point.display());
        let staged = copy_app_from_mount(&mount_point, &dir.path().join("staging")).unwrap();
        assert_eq!(std::fs::read_to_string(staged.join("Contents/marker")).unwrap(), "release");
        assert!(std::fs::write(mount_point.join("probe"), b"").is_err(), "the image is mounted read-only");
        drop(mounted);
        assert!(!mount_point.exists(), "dropping the mount detaches it");
    }

    #[test]
    fn an_unsigned_copy_fails_verification_and_a_missing_app_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("mount");
        std::fs::create_dir_all(mount.join("Dito.app/Contents/MacOS")).unwrap();
        std::fs::write(mount.join("Dito.app/Contents/MacOS/dito"), b"#!/bin/sh\n").unwrap();
        let staged = copy_app_from_mount(&mount, &dir.path().join("staging")).unwrap();
        assert!(staged.join("Contents/MacOS/dito").is_file());
        let refused = verify_or_cleanup(staged.clone(), RELEASE_BUNDLE_ID, RELEASE_TEAM_ID);
        assert!(matches!(refused, Err(StagingError::Command { program: CODESIGN, .. })), "{refused:?}");
        assert!(!staged.exists(), "an unverified bundle is removed from staging");
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(matches!(copy_app_from_mount(&empty, dir.path()), Err(StagingError::AppMissing)));
    }
}
