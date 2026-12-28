use std::path::Path;

use dito_platform::CommandLink;

const INFO: &str = "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key>\
                    <string>com.fang2hou.dito</string></dict></plist>";

/// The command of a stand-in app, linked in a home folder inside `data_dir`.
pub fn link(data_dir: &Path) -> std::io::Result<CommandLink> {
    let home = data_dir.join("home");
    let app = home.join("Applications/Dito.app");
    std::fs::create_dir_all(app.join("Contents/Helpers"))?;
    std::fs::write(app.join("Contents/Info.plist"), INFO)?;
    std::fs::write(app.join("Contents/Helpers/dito"), "")?;
    Ok(CommandLink::new(&home, Some(&app)))
}
