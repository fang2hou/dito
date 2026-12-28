//! The `dito` command (ADR-0017): how agents reach the running app. It is built as `dito-cli`, because the app's own
//! binary is called `dito`, and ships as `Contents/Helpers/dito`.

mod app;
mod mcp;
mod open;

use std::path::PathBuf;
use std::process::ExitCode;

use dito_agent::AgentTool;
use rmcp::model::{CallToolRequestParams, Implementation};
use serde_json::{Value, json};

use app::{App, Unavailable};

const MANUAL: &str = include_str!("manual.md");

const USAGE: &str = "\
Usage: dito <command>

  status                               Show what Dito is doing and what the user allows agents to do
  settings read                        List the settings agents may change
  settings change <name>=<value> ...   Change up to three settings, all of them or none
  prompts read <ja|en|zh>              Show the prompts for one language
  open                                 Start Dito in the background
  mcp                                  Serve MCP over stdio, for the configuration of an agent
  skill                                Print the manual for agents

  --version, --help

Answers are JSON.

Options:
  --data-dir <dir>                     Use the Dito that was started with the same option
";

const USAGE_ERROR: u8 = 2;

enum Command {
    Call(AgentTool, Value),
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
    let mut words = Vec::new();
    let mut data_dir = dito_agent::data_dir();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data-dir" => data_dir = PathBuf::from(args.next().ok_or("--data-dir needs a directory")?),
            _ => words.push(arg),
        }
    }
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let command = match words.as_slice() {
        ["status"] => Command::Call(AgentTool::Status, json!({})),
        ["settings", "read"] => Command::Call(AgentTool::ReadSettings, json!({})),
        ["settings", "change", changes @ ..] => Command::Call(AgentTool::ChangeSettings, wanted(changes)?),
        ["prompts", "read", language] => Command::Call(AgentTool::ReadPrompts, json!({ "language": language })),
        ["open"] => Command::Open,
        ["mcp"] => Command::Mcp,
        ["skill"] => Command::Print(MANUAL.to_owned()),
        ["--help" | "-h" | "help"] => Command::Print(USAGE.to_owned()),
        ["--version" | "-V"] => Command::Print(format!("dito {}\n", env!("CARGO_PKG_VERSION"))),
        [] => return Err("a command is missing".to_owned()),
        _ => return Err(format!("unknown command: {}", words.join(" "))),
    };
    Ok((command, App::new(data_dir)))
}

fn wanted(changes: &[&str]) -> Result<Value, String> {
    let changes: Result<Vec<_>, _> = changes
        .iter()
        .map(|change| match change.split_once('=') {
            Some((name, value)) => Ok(json!({ "name": name, "value": value })),
            None => Err(format!("a change is written as name=value, not {change}")),
        })
        .collect();
    Ok(json!({ "changes": changes? }))
}

async fn run(command: Command, app: App) -> Result<(), Unavailable> {
    match command {
        Command::Call(tool, arguments) => {
            let command = Implementation::new("dito", env!("CARGO_PKG_VERSION"));
            let request = CallToolRequestParams::new(tool.name())
                .with_arguments(arguments.as_object().cloned().unwrap_or_default());
            let answer = app.call(command, request).await?;
            if answer.is_error == Some(true) {
                let reason = answer.content.iter().filter_map(|part| part.as_text()).map(|part| part.text.as_str());
                return Err(Unavailable::Refused(reason.collect()));
            }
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
