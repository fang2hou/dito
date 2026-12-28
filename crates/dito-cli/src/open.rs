use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use crate::app::{App, Unavailable};
use crate::output;

const START_TIMEOUT: Duration = Duration::from_secs(20);
/// A running Dito is not started a second time, so one with another data folder never answers here.
const NO_ANSWER: &str = "it was opened but does not answer. If it was already running, ask the user to quit it and open \
                         it again";
const POLL: Duration = Duration::from_millis(200);

/// Starts Dito only when it does not answer: opening a running Dito again shows its settings window (ADR-0014).
pub async fn open(app: &App) -> Result<(), Unavailable> {
    match app.connect().await {
        Ok(_) => {
            return Ok(output::print("Dito is already running.\n")?);
        }
        Err(Unavailable::NotRunning) => {}
        Err(other) => return Err(other),
    }
    let bundle = bundle().ok_or_else(|| Unavailable::NotStarted("this command is not part of an app".to_owned()))?;
    let started = Command::new("/usr/bin/open")
        .arg("-g")
        .arg(bundle)
        .arg("--args")
        .arg("--data-dir")
        .arg(&app.data_dir)
        .output()?;
    if !started.status.success() {
        return Err(Unavailable::NotStarted(String::from_utf8_lossy(&started.stderr).trim().to_owned()));
    }
    let ready = async {
        loop {
            match app.connect().await {
                Err(Unavailable::NotRunning) => tokio::time::sleep(POLL).await,
                reached => break reached,
            }
        }
    };
    tokio::time::timeout(START_TIMEOUT, ready).await.map_err(|_| Unavailable::NotStarted(NO_ANSWER.to_owned()))??;
    Ok(output::print("Dito is running.\n")?)
}

/// The app this command ships in, also when it was started through a link.
fn bundle() -> Option<PathBuf> {
    let command = std::env::current_exe().ok()?.canonicalize().ok()?;
    command.ancestors().find(|path| path.extension().is_some_and(|extension| extension == "app")).map(PathBuf::from)
}
