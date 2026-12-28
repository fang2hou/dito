//! The `dito` command (ADR-0017): how agents reach the running app. It is built as `dito-cli`, because the app's own
//! binary is called `dito`, and ships as `Contents/Helpers/dito`.

mod app;
mod mcp;
mod open;

use std::path::PathBuf;
use std::process::ExitCode;

use dito_agent::AgentTool;
use rmcp::model::{CallToolRequestParams, Implementation};

use app::{App, Unavailable};

const MANUAL: &str = include_str!("manual.md");

const USAGE: &str = "\
Usage: dito <command>

  status   Show what Dito is doing and what the user allows agents to do, as JSON
  open     Start Dito in the background
  mcp      Serve MCP over stdio, for the configuration of an agent
  skill    Print the manual for agents

  --version, --help

Options:
  --data-dir <dir>   Use the Dito that was started with the same option
";

const USAGE_ERROR: u8 = 2;

enum Command {
    Status,
    Open,
    Mcp,
    Print(String),
}

fn main() -> ExitCode {
    let (command, app) = match parse(std::env::args().skip(1)) {
        Ok(parsed) => parsed,
        Err(problem) => {
            eprintln!("dito: {problem}\n\n{USAGE}");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime starts");
    match runtime.block_on(run(command, app)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("dito: {problem}");
            ExitCode::from(problem.exit_code())
        }
    }
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<(Command, App), String> {
    let mut command = None;
    let mut data_dir = dito_agent::data_dir();
    while let Some(arg) = args.next() {
        let parsed = match arg.as_str() {
            "--data-dir" => {
                data_dir = PathBuf::from(args.next().ok_or("--data-dir needs a directory")?);
                continue;
            }
            "status" => Command::Status,
            "open" => Command::Open,
            "mcp" => Command::Mcp,
            "skill" => Command::Print(MANUAL.to_owned()),
            "--help" | "-h" | "help" => Command::Print(USAGE.to_owned()),
            "--version" | "-V" => Command::Print(format!("dito {}\n", env!("CARGO_PKG_VERSION"))),
            _ => return Err(format!("unknown argument: {arg}")),
        };
        if command.replace(parsed).is_some() {
            return Err(format!("unexpected argument: {arg}"));
        }
    }
    Ok((command.ok_or("a command is missing")?, App::new(data_dir)))
}

async fn run(command: Command, app: App) -> Result<(), Unavailable> {
    match command {
        Command::Status => {
            let command = Implementation::new("dito", env!("CARGO_PKG_VERSION"));
            let answer = app.call(command, CallToolRequestParams::new(AgentTool::Status.name())).await?;
            println!("{:#}", answer.structured_content.unwrap_or_default());
            Ok(())
        }
        Command::Open => open::open(&app).await,
        Command::Mcp => mcp::serve(app).await,
        Command::Print(text) => {
            print!("{text}");
            Ok(())
        }
    }
}
