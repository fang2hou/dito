//! The link `~/.local/bin/dito` to the `dito` command in the app bundle (ADR-0017, `design:tools/agents`). Dito only ever
//! replaces or removes a link it made itself.

use std::io::{self, ErrorKind};
use std::os::unix::fs::symlink;
use std::path::{Component, Path, PathBuf};

use crate::updater::{
    Installability, RELEASE_BUNDLE_ID, UnsupportedReason, assess_current_app, bundle_identifier_at,
    current_app_bundle_path,
};

/// How the link is written for the user, and in the commands that connect an agent.
pub const COMMAND_LINK: &str = "~/.local/bin/dito";

const LINK_IN_HOME: &str = ".local/bin/dito";
const COMMAND_IN_APP: &str = "Contents/Helpers/dito";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandState {
    Missing,
    Installed,
    /// Something Dito did not make has the name.
    Foreign,
    /// The link points to an app that is no longer there.
    Moved,
    /// This copy of Dito will not stay where it is, so nothing may point to it.
    Temporary,
}

#[derive(Debug, Clone)]
pub struct CommandLink {
    link: PathBuf,
    /// The command of the running app, or `None` when the app runs from a place that does not last.
    command: Option<PathBuf>,
}

enum Occupant {
    Nobody,
    Dito { command: PathBuf },
    Foreign,
}

impl CommandLink {
    pub fn of_this_app() -> Self {
        let app = current_app_bundle_path().filter(|_| stays_in_place(&assess_current_app()));
        Self::new(&std::env::home_dir().unwrap_or_default(), app.as_deref())
    }

    /// `app` is the bundle to link to, or `None` when it must not be linked to.
    pub fn new(home: &Path, app: Option<&Path>) -> Self {
        Self { link: home.join(LINK_IN_HOME), command: app.map(|app| app.join(COMMAND_IN_APP)) }
    }

    pub fn path(&self) -> &Path {
        &self.link
    }

    pub fn state(&self) -> CommandState {
        match self.occupant() {
            Occupant::Dito { command } if command.exists() => CommandState::Installed,
            _ if self.command().is_none() => CommandState::Temporary,
            Occupant::Nobody => CommandState::Missing,
            Occupant::Dito { .. } => CommandState::Moved,
            Occupant::Foreign => CommandState::Foreign,
        }
    }

    /// Links to the running app, also in place of an earlier link of Dito.
    pub fn install(&self) -> io::Result<()> {
        let command = self.command().ok_or(ErrorKind::NotFound)?;
        self.remove()?;
        if let Some(dir) = self.link.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Fails when anything has the name, which `remove` leaves there unless it is Dito's.
        symlink(command, &self.link)
    }

    /// Leaves what Dito did not make.
    pub fn remove(&self) -> io::Result<()> {
        match self.occupant() {
            Occupant::Dito { .. } => std::fs::remove_file(&self.link),
            Occupant::Nobody | Occupant::Foreign => Ok(()),
        }
    }

    /// For the launch: a link of Dito follows the app to its new place. Installs nothing by itself.
    pub fn follow_app(&self) -> io::Result<()> {
        match (self.occupant(), self.command()) {
            (Occupant::Dito { command }, Some(own)) if command != own => self.install(),
            _ => Ok(()),
        }
    }

    fn command(&self) -> Option<&Path> {
        self.command.as_deref().filter(|command| command.exists())
    }

    fn occupant(&self) -> Occupant {
        match std::fs::read_link(&self.link) {
            Ok(command) if is_command_of_dito(&command) => Occupant::Dito { command },
            Ok(_) => Occupant::Foreign,
            Err(_) if self.link.symlink_metadata().is_ok() => Occupant::Foreign,
            Err(_) => Occupant::Nobody,
        }
    }
}

/// Where the app is gone, only the path can tell.
fn is_command_of_dito(command: &Path) -> bool {
    if !is_written_like_dito(command) {
        return false;
    }
    let app = command.ancestors().nth(Path::new(COMMAND_IN_APP).components().count());
    let Some(app) = app.filter(|app| app.join(COMMAND_IN_APP) == command) else { return false };
    if app.exists() {
        // Debug builds link nothing, so a link of Dito always leads to a release app.
        return bundle_identifier_at(app).as_deref() == Some(RELEASE_BUNDLE_ID);
    }
    let name = app.file_name().unwrap_or_default().to_string_lossy();
    name.starts_with("Dito") && name.ends_with(".app")
}

/// Dito links to the full path of an app and never to one on another volume (`UnsupportedReason::ReadOnlyVolume`).
fn is_written_like_dito(command: &Path) -> bool {
    let names = command.components().filter(|part| matches!(part, Component::RootDir | Component::Normal(_)));
    command.is_absolute() && names.collect::<PathBuf>().as_os_str() == command && !command.starts_with("/Volumes")
}

fn stays_in_place(app: &Installability) -> bool {
    matches!(app, Installability::Installable { .. } | Installability::Unsupported(UnsupportedReason::NotWritable))
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    fn app_at(path: PathBuf, bundle_id: &str) -> PathBuf {
        fs::create_dir_all(path.join("Contents/Helpers")).unwrap();
        let info = format!(
            "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key>\
             <string>{bundle_id}</string></dict></plist>"
        );
        fs::write(path.join("Contents/Info.plist"), info).unwrap();
        fs::write(path.join(COMMAND_IN_APP), "command").unwrap();
        path
    }

    fn dito_in(dir: &Path) -> PathBuf {
        app_at(dir.join("Applications/Dito.app"), RELEASE_BUNDLE_ID)
    }

    fn setup() -> (TempDir, PathBuf, CommandLink) {
        let home = tempfile::tempdir().unwrap();
        let app = dito_in(home.path());
        let link = CommandLink::new(home.path(), Some(&app));
        (home, app, link)
    }

    #[test]
    fn install_creates_the_folder_and_remove_takes_only_the_link() {
        let (home, app, link) = setup();
        assert_eq!(link.state(), CommandState::Missing);
        assert!(!home.path().join(".local").exists());

        link.install().unwrap();
        assert_eq!(link.state(), CommandState::Installed);
        assert_eq!(fs::read_to_string(home.path().join(".local/bin/dito")).unwrap(), "command");

        link.remove().unwrap();
        assert_eq!(link.state(), CommandState::Missing);
        assert!(app.join(COMMAND_IN_APP).exists() && home.path().join(".local/bin").exists());
    }

    #[test]
    fn a_file_dito_did_not_make_is_never_replaced_or_removed() {
        type Occupy = fn(&Path, &Path);
        let cases: [(&str, Occupy); 10] = [
            ("a file", |at, _| fs::write(at, "theirs").unwrap()),
            ("a folder", |at, _| fs::create_dir(at).unwrap()),
            ("a link to a file", |at, home| {
                fs::write(home.join("other"), "theirs").unwrap();
                symlink(home.join("other"), at).unwrap();
            }),
            ("a link that leads nowhere", |at, home| symlink(home.join("gone"), at).unwrap()),
            ("a link into another app", |at, home| {
                let other = app_at(home.join("Dito Other.app"), "com.example.other");
                symlink(other.join(COMMAND_IN_APP), at).unwrap();
            }),
            ("a link into another app that is gone", |at, home| {
                symlink(home.join("Other.app").join(COMMAND_IN_APP), at).unwrap();
            }),
            ("a relative link into another app", |at, home| {
                app_at(home.join("Applications/Ditoner.app"), "com.example.other");
                symlink("../../Applications/Ditoner.app/Contents/Helpers/dito", at).unwrap();
            }),
            ("a relative link that leads nowhere", |at, _| symlink("Dito.app/Contents/Helpers/dito", at).unwrap()),
            ("a link into an app on a drive that is not attached", |at, _| {
                symlink("/Volumes/Dito Test Drive/Ditoner.app/Contents/Helpers/dito", at).unwrap();
            }),
            ("a link with a detour", |at, home| {
                symlink(home.join("Applications/../Dito.app").join(COMMAND_IN_APP), at).unwrap();
            }),
        ];
        for (what, occupy) in cases {
            let (home, _, link) = setup();
            fs::create_dir_all(home.path().join(".local/bin")).unwrap();
            occupy(link.path(), home.path());
            let before = (link.path().symlink_metadata().unwrap().modified().unwrap(), fs::read_link(link.path()).ok());

            assert_eq!(link.state(), CommandState::Foreign, "{what}");
            assert_eq!(link.install().unwrap_err().kind(), ErrorKind::AlreadyExists, "{what}");
            link.follow_app().unwrap();
            link.remove().unwrap();
            let after = (link.path().symlink_metadata().unwrap().modified().unwrap(), fs::read_link(link.path()).ok());
            assert_eq!(before, after, "{what}");
        }
    }

    #[test]
    fn the_link_follows_a_moved_app_at_launch() {
        let (home, app, link) = setup();
        link.follow_app().unwrap();
        assert_eq!(link.state(), CommandState::Missing, "a launch installs nothing by itself");
        link.install().unwrap();

        let moved = home.path().join("Dito.app");
        fs::rename(&app, &moved).unwrap();
        let after = CommandLink::new(home.path(), Some(&moved));
        assert_eq!(after.state(), CommandState::Moved);
        after.follow_app().unwrap();
        assert_eq!(after.state(), CommandState::Installed);
        assert_eq!(fs::read_link(after.path()).unwrap(), moved.join(COMMAND_IN_APP));

        let newer = app_at(home.path().join("Desktop/Dito.app"), RELEASE_BUNDLE_ID);
        CommandLink::new(home.path(), Some(&newer)).follow_app().unwrap();
        assert_eq!(fs::read_link(after.path()).unwrap(), newer.join(COMMAND_IN_APP), "the copy that runs has the link");
    }

    #[test]
    fn a_copy_in_a_temporary_place_links_nothing() {
        use UnsupportedReason::*;
        for reason in [DebugBuild, NotBundled, AppTranslocation, ReadOnlyVolume] {
            assert!(!stays_in_place(&Installability::Unsupported(reason)), "{reason:?}");
        }
        assert!(stays_in_place(&Installability::Unsupported(NotWritable)), "an administrator installed it");

        let (home, app, link) = setup();
        let temporary = CommandLink::new(home.path(), None);
        assert_eq!(temporary.state(), CommandState::Temporary);
        assert!(temporary.install().is_err());
        assert!(!home.path().join(".local").exists());

        link.install().unwrap();
        temporary.follow_app().unwrap();
        assert_eq!(temporary.state(), CommandState::Installed, "the command of the installed app still works");
        fs::remove_dir_all(app).unwrap();
        assert_eq!(temporary.state(), CommandState::Temporary, "a broken link cannot be repaired from here");
    }

    #[test]
    fn a_folder_that_may_not_be_written_is_reported() {
        let (home, _, link) = setup();
        let local = home.path().join(".local");
        fs::create_dir(&local).unwrap();
        fs::set_permissions(&local, Permissions::from_mode(0o555)).unwrap();
        assert_eq!(link.install().unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(link.state(), CommandState::Missing);
        fs::set_permissions(&local, Permissions::from_mode(0o755)).unwrap();
    }
}
