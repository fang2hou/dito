//! The `dito` command (ADR-0017): how agents reach the running app. It is built as `dito-cli`, because the app's own
//! binary is called `dito`, and ships as `Contents/Helpers/dito`.

mod app;
mod mcp;
mod open;
mod output;

use std::ffi::OsString;
use std::process::ExitCode;

use dito_agent::AgentTool;
use rmcp::model::{CallToolRequestParams, Implementation};
use serde_json::{Value, json};

use app::{App, Unavailable};

const MANUAL: &str = include_str!("manual.md");

const USAGE: &str = "\
Usage: dito <command>

  status                               Show what Dito is doing and what the user allows agents to do
  history search [<text>] [--since <time>] [--limit <n>]
                                       Find dictations and command results, newest first
  history read <id>                    Show one of them in full
  meeting list [<text>] [--since <time>] [--limit <n>]
                                       Find recorded meetings, newest first
  meeting read <id|current> [--notes] [--page <n>]
                                       Show the notes and the transcript, or only the notes
  meeting record [--title <title>]     Ask the user to let Dito record a meeting
  meeting stop                         Stop a recording that an agent started
  words add <word> ...                 Add up to 20 words to the wordbook
  text generate [--system <text>] <prompt>
                                       Have the text model of Dito write a text
  models list                          List the models in use and the installed local ones
  settings read                        List the settings agents may change
  settings change <name>=<value> ...   Change up to three settings, all of them or none
  prompts read <ja|en|zh>              Show the prompts for one language
  prompts change <ja|en|zh> <common|app id> <text> [--example <text>] ...
                                       Replace a prompt, and its examples if any are given
  prompts undo <ja|en|zh> <common|app id>
                                       Bring back the prompt the user had before agents changed it
  open                                 Start Dito in the background
  mcp                                  Serve MCP over stdio, for the configuration of an agent
  skill                                Print the manual for agents

  --version, --help

Answers are JSON. A time is written as 2026-12-28 or 2026-12-28T09:15:00+09:00.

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
    let (command, app) = match parse(std::env::args_os().skip(1)) {
        Ok(parsed) => parsed,
        Err(problem) => {
            output::complain(&format!("{problem}\n\n{USAGE}"));
            return ExitCode::from(USAGE_ERROR);
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime starts");
    match runtime.block_on(run(command, app)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            output::complain(&problem.to_string());
            ExitCode::from(problem.exit_code())
        }
    }
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<(Command, App), String> {
    let mut words = Vec::new();
    let mut data_dir = dito_agent::data_dir();
    while let Some(arg) = args.next() {
        if arg == "--data-dir" {
            let given = args.next().ok_or("--data-dir needs a directory")?;
            // `open` passes it on to the app, which runs in another directory.
            data_dir = std::path::absolute(given).map_err(|e| format!("--data-dir: {e}"))?;
        } else {
            words.push(arg.into_string().map_err(|arg| format!("not UTF-8: {}", arg.display()))?);
        }
    }
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let command = match words.as_slice() {
        ["status"] => Command::Call(AgentTool::Status, json!({})),
        ["history", "search", rest @ ..] => Command::Call(AgentTool::SearchHistory, search(rest)?),
        ["history", "read", id] => Command::Call(AgentTool::ReadHistory, json!({ "id": number(id)? })),
        ["meeting", "list", rest @ ..] => Command::Call(AgentTool::ListMeetings, search(rest)?),
        ["meeting", "read", meeting, rest @ ..] => Command::Call(AgentTool::ReadMeeting, read_meeting(meeting, rest)?),
        ["meeting", "record"] => Command::Call(AgentTool::StartRecording, json!({})),
        ["meeting", "record", "--title", title] => Command::Call(AgentTool::StartRecording, json!({ "title": title })),
        ["meeting", "stop"] => Command::Call(AgentTool::StopRecording, json!({})),
        ["words", "add", words @ ..] => Command::Call(AgentTool::AddWords, json!({ "words": words })),
        ["text", "generate", "--system", system, prompt] => {
            Command::Call(AgentTool::GenerateText, json!({ "system": system, "prompt": prompt }))
        }
        ["text", "generate", prompt] => Command::Call(AgentTool::GenerateText, json!({ "prompt": prompt })),
        ["models", "list"] => Command::Call(AgentTool::ListLocalModels, json!({})),
        ["settings", "read"] => Command::Call(AgentTool::ReadSettings, json!({})),
        ["settings", "change", changes @ ..] => Command::Call(AgentTool::ChangeSettings, wanted(changes)?),
        ["prompts", "read", language] => Command::Call(AgentTool::ReadPrompts, json!({ "language": language })),
        ["prompts", "change", language, target, instruction, examples @ ..] => {
            Command::Call(AgentTool::ChangePrompt, new_prompt(language, target, instruction, examples)?)
        }
        ["prompts", "undo", language, target] => {
            Command::Call(AgentTool::UndoPromptChange, json!({ "language": language, "target": target }))
        }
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

fn number(text: &str) -> Result<u32, String> {
    text.parse().map_err(|_| format!("a number is expected, not {text}"))
}

fn search(rest: &[&str]) -> Result<Value, String> {
    let mut wanted = json!({});
    let mut text = Vec::new();
    let mut rest = rest.iter();
    while let Some(word) = rest.next() {
        let mut value = || rest.next().copied().ok_or_else(|| format!("{word} needs a value"));
        match *word {
            "--since" => wanted["since"] = value()?.into(),
            "--limit" => wanted["limit"] = number(value()?)?.into(),
            option if option.starts_with("--") => return Err(format!("unknown option: {option}")),
            word => text.push(word),
        }
    }
    if !text.is_empty() {
        wanted["text"] = text.join(" ").into();
    }
    Ok(wanted)
}

fn read_meeting(meeting: &str, rest: &[&str]) -> Result<Value, String> {
    let mut wanted = json!({ "meeting": meeting });
    match rest {
        [] => {}
        ["--notes"] => wanted["notes_only"] = true.into(),
        ["--page", page] => wanted["page"] = number(page)?.into(),
        _ => return Err(format!("unknown option: {}", rest.join(" "))),
    }
    Ok(wanted)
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

fn new_prompt(language: &str, target: &str, instruction: &str, examples: &[&str]) -> Result<Value, String> {
    let mut wanted = json!({ "language": language, "target": target, "instruction": instruction });
    if !examples.is_empty() {
        let examples: Result<Vec<_>, _> = examples
            .chunks(2)
            .map(|pair| match pair {
                ["--example", example] => Ok(*example),
                _ => Err("each example is written as --example <text>".to_owned()),
            })
            .collect();
        wanted["examples"] = json!(examples?);
    }
    Ok(wanted)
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
            Ok(output::print(&output::json(&answer.structured_content.unwrap_or_default()))?)
        }
        Command::Open => open::open(&app).await,
        Command::Mcp => mcp::serve(app).await,
        Command::Print(text) => Ok(output::print(&text)?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_option_reaches_the_tool() {
        for (words, tool, arguments) in [
            (
                "history search --since 2026-12-28 --limit 3 on friday",
                AgentTool::SearchHistory,
                json!({ "text": "on friday", "since": "2026-12-28", "limit": 3 }),
            ),
            ("meeting list --since 2026-12-28", AgentTool::ListMeetings, json!({ "since": "2026-12-28" })),
            ("meeting read 7 --page 2", AgentTool::ReadMeeting, json!({ "meeting": "7", "page": 2 })),
            (
                "meeting read current --notes",
                AgentTool::ReadMeeting,
                json!({ "meeting": "current", "notes_only": true }),
            ),
            ("meeting record", AgentTool::StartRecording, json!({})),
            ("meeting record --title Weekly", AgentTool::StartRecording, json!({ "title": "Weekly" })),
            ("meeting stop", AgentTool::StopRecording, json!({})),
            (
                "text generate --system Short. Hello",
                AgentTool::GenerateText,
                json!({ "system": "Short.", "prompt": "Hello" }),
            ),
        ] {
            let Ok((Command::Call(called, given), _)) = parse(words.split(' ').map(OsString::from)) else {
                panic!("{words}")
            };
            assert_eq!((called, given), (tool, arguments), "{words}");
        }
    }
}
