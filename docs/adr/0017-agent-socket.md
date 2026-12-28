# ADR-0017: Agents reach Dito through one local socket

- **Status**: accepted
- **Date**: 2026-12-28

## Context

AI agents such as Claude Code and Codex work on the same Mac as Dito. The owner wants them to use what Dito knows and does: read what was dictated and said in meetings, add words, use its models, start a meeting on request, and change settings and prompts. Dito holds private text, and an agent usually sends what it reads to its own provider.

Two facts shape the way in. Every agent we looked at can start a local command and talk MCP to it over stdio, and none documents MCP over a Unix socket. And a port on the loopback interface can be reached by every process of every account on the Mac.

## Decision

### One socket, reached through the `dito` command

- Dito serves agents on one Unix domain socket, `agent/agent.sock` in its data directory. It speaks MCP with the stdio framing, one JSON message per line, as the MCP specification recommends for its custom transports.
- Agents never open the socket themselves. The `dito` command in the app bundle does: `dito mcp` for agents that speak MCP, and plain subcommands for agents that follow a Skill. Both use the same tool table.
- `dito mcp` ends the agent's MCP session itself and opens one connection to Dito for each call. The agent's session therefore survives a restart or an update of Dito, and a call the agent cancels or leaves ends at Dito with its connection.
- The tool table is part of the command, so an agent sees every tool while Dito is closed or a right is off. The call then says what the user has to do.
- A button in Dito links the command to `~/.local/bin/dito`. That needs no administrator, and the link follows app updates.
- The directory of the socket is open to its owner only (0700), and Dito closes a connection from another user. A lock file beside the socket decides which instance serves: only its holder removes a socket left by a crash, and a second instance reports that it is not serving instead of taking the path.

### Rights

Everything is off until the user turns it on. A right counts at once: a reading tool asks for it again before it answers, so what was read while the user took it back stays in Dito.

| Right | Allows |
| --- | --- |
| Main switch | The socket exists, and an agent can ask for Dito's status, as described below |
| Read history and meetings | Searching and reading both; one right, because both are what the user or others said |
| Add words | Adding words to the wordbook |
| Use models | Listing the models Dito is set to and the other installed local models, and having the text model in use write a text |
| Change settings and prompts | Reading the settings on the list below and the prompts, and changing them by the rules below |
| Record meetings | Asking for a meeting to be recorded, and stopping a recording that an agent asked for |

The status needs no right beyond the main switch. It tells an agent whether the user is dictating and whether a meeting is being recorded at that moment. It also names the state of the two models and whether they are in the cloud, the macOS permissions, the rights and the version. It never holds text, a title or the name of a model.

History holds what was dictated and the results of commands. The text a command worked on stays out, also as a search result, because it can come from any app. Meetings come as notes and as a transcript in pages, because agents cut long answers. The last page of a meeting that is being recorded still grows, and the answer says so.

One request adds at most 20 words of at most 50 characters each, all or none. Characters that hide or reorder text become spaces, line breaks included, so a word is stored as the user sees it, and one that shows nothing is refused.

Using models is a right of its own because of the cloud: a cloud text model costs the user money and receives everything the agent sends.

### Recordings

- Every start of a recording needs a click by the user in Dito, with the right on. An agent asks; it never starts one ([ADR-0006](0006-minimal-permissions.md)). Until the click no audio is opened and no meeting exists.
- The card names the sources, the speech model and whether it is in the cloud, each server that gets the audio or the text, and that the others need to agree when desktop audio is recorded. All of it comes from the user's settings. An agent can give only a title, which is cleaned as the text of a prompt is and holds at most 200 characters.
- No card opens when the recording could not start: a macOS permission or a model is missing, or a meeting is being recorded or finished. The agent hears which, and Dito never asks macOS for a permission on its behalf.
- The card closes, and nothing is recorded, when the sources, a model or a server change or the user starts a meeting. Every request to record counts as the same change for a refusal, whatever its title.
- After the click the recording starts also when the agent has left, because the user allowed it. The agent gets its answer within the same 55 seconds. While a local model still loads, the answer says that the recording is starting.
- Right before the audio opens, and once more before the meeting is made, Dito checks that what the user allowed still holds. When they have turned off the right or agent access meanwhile, or the sources, a model or a server is no longer the one on the card, nothing is recorded, and the agent hears the same as when this happens on the open card. A screen locked after the click changes nothing.
- Any agent can stop a recording that an agent asked for, because a name is only a claim. This needs no click: the meeting is saved and can be continued, and a message tells the user who stopped it. A recording the user started or continued is theirs, and no agent can stop it. Agents cannot pause or resume.

### Settings and prompts

A setting belongs to one of three classes:

| Class | What happens |
| --- | --- |
| Direct | The change is made at once |
| With a click | The user confirms that one change on a card in Dito |
| Refused | The answer says that agents cannot change it |

- The first two classes are the list below. Everything that is not on it is refused, and so is a new setting until someone adds it. Agents can read only what is on the list.
- A change needs the click when it sends the user's content to another place or lowers a protection. Examples are choosing a cloud model or its address, giving text near the cursor to a cloud model, and turning off a confirmation. The class can depend on the direction and on other settings: turning polish on sends nothing new with a local text model, and sends every dictation with a cloud one.
- All other settings on the list are direct, because they change only how Dito looks and behaves on this Mac. Turning `wordbook_suggestions` off also empties the waiting suggestions. That deletes nothing the user would keep, because they end with Dito anyway.
- Every change of a prompt needs the click, because a prompt steers all later text. The agent sends the whole new text, and the card shows the difference line by line: every added and removed line in full, never cut, with the number of lines below the visible part. Long stretches without a change become one line with their count. Characters that hide or reorder text, and runs of blank lines or spaces that would push text out of sight, are cleaned in every line the agent adds or changes, before the card opens. The card then compares the stored text with exactly what will be saved, so the user allows what they see. What only shapes the character before it, as a form of a kanji or a joined emoji does, stays. Lines the agent sends back as it read them stay byte for byte.
- A prompt from an agent holds at most 10,000 characters and 500 lines, because the user has to read it on the card.
- While the user edits a prompt on the Prompts page, a change of it by an agent is refused and an open card for it closes. It may ask again as soon as the edit is saved. The page saves only the texts the user edited there, so it never writes over a change by an agent.
- Always refused, to read and to change: API keys and tokens, the main switch and the rights of agents, and the settings of the Local API.
- Always refused: deleting the user's data, also through a setting. Dito keeps history without a limit today; if it gains one, a shorter limit that would remove entries is refused.
- An API key never follows to a new address. Keys belong to the id of a cloud configuration, not to its address, so editing the address in place would send the key to the new server with the next request. A new address from an agent therefore becomes a new configuration with an id of its own and no key, and the user enters the key. The earlier configuration stays as it was.
- A change goes through `ConfigStore::update` and the same validation as the settings page. A setting whose rules exist only in the page joins the list after they have moved to `dito-core`.
- The answer to a change holds the old and the new value. Dito keeps the user's own text of a changed prompt in the settings file (`kept_prompts`), whatever agents change after that. The user brings it back on the Prompts page without another question, also after a restart, and an agent can ask for it on a card. The kept text goes when the user brings it back, accepts the change, edits the prompt or removes its app. The undo button of the page can also go back to an earlier version by an agent; the kept text then stays until the user's own text is back.

The list, by the names in `config.toml`. The code holds it in `agents/settings.rs`, and a later change of it changes this table too:

| Setting | Direct | With a click |
| --- | --- | --- |
| `general.record_mode`, `general.music_mute` | every value | |
| `general.preferred_language`, `general.hud_languages`, `general.display_language` | every value | |
| `general.appearance`, `general.hud_appearance`, `general.show_dock_icon` | every value | |
| `general.hud_position`, `general.hud_height_level` | every value | |
| `general.insert_method` | `key_input` | `paste`, because clipboard managers can keep the text |
| `general.confirm_before_replace` | on | off |
| `general.cursor_text_to_cloud`, only while the text model is a cloud one | off | on |
| `general.auto_check_updates` | on | off, because security fixes then arrive later |
| `polish.enabled`, `wordbook_for_polish`, `transcription.auto_title` | off, and on with a local text model | on with a cloud text model |
| `wordbook_suggestions` | off | on, because it reads text back from other apps |

The choice of the speech and text models joins the list after the card exists.

### Models

- The tools `generate_text` and `list_local_models` move here from the MCP endpoint of the Local API, behind the right to use models. The resource `dito://models` is dropped, because `list_local_models` returns the same.
- `generate_text` answers within 55 seconds, the time to load the model included, for the same reason as the card below. At the limit it returns the text written so far, which may be none, and says that it is incomplete.
- When the agent cancels the call, its connection ends, or the user takes the right back, the model stops writing.
- A local model writes one text at a time, and the user comes first. When a dictation or a command begins, the agent gets the text written so far, marked as incomplete, or "busy, try again" when there is none. A cloud model goes on.

### The confirmation card

- One request holds at most three changes and shows them on one card. There is one card at a time.
- Only a mouse click answers it, and clicks in its first 600 ms are ignored, so that typing or a click meant for another app never agrees to anything. The 600 ms start again whenever the card moves or changes its size. The card never takes the focus ([ADR-0004](0004-hud-out-of-the-way.md)).
- The title, the time left and both buttons are always visible, and so are at least two lines of the change. On a low screen the changes scroll, and what follows from them with them, except one line for each server that gets the user's content: it always stays in view, because it is the reason for the card. When even that does not fit, no card opens and the agent hears that the screen has no room.
- The card names every kind of content that starts to go to a cloud model. Turning polishing on sends the text of meetings too, because Dito polishes them while they run.
- The user has 45 seconds. Without an answer, that call is refused.
- During a dictation or a command the card waits, for at most 10 seconds. If it cannot open by then, the agent gets "busy, try again" at once. The whole call thus stays within 55 seconds. Codex documents a limit of 60 seconds for a tool call (version 0.180.0 waits 300), Claude Code waits far longer, and progress notifications extend a set limit in neither.
- When the agent cancels the call or its connection ends, the card closes and nothing changes. Otherwise the user could agree to a change the agent already counts as failed.
- When one of the old values changes while the card is open, the card closes and nothing changes.
- Closing agent access, turning the right off, locking the screen or quitting Dito closes the card, and nothing changes. The same happens when another setting changes what the card says about where content goes.
- After a click on refuse, the same change is refused without a card for 10 minutes. The same change means the same setting and the same new value, whichever agent asks; a request that holds one such change is refused as a whole. This holds for every change of the refused request, also for one that needs no click on its own. A card without an answer does not start this, because the user may have been away: the agent may ask once more. When that second card, within 10 minutes of the first, gets no answer either, it does start it. After those 10 minutes a card counts as the first again. A card counts as unanswered when its 45 seconds ran out, or when the agent cancelled or left. One that Dito closed, because an old value changed or a command started, does not count.

### Access log

Each call is logged with its time, the name the agent gives itself, the tool and the outcome, except reading the status and the list of models, which hold nothing of the user. A call that Dito cannot read is logged as refused. The log lists which words were added and which settings and prompts were changed. Text that was read is never logged, only how many entries were, and neither is text sent to a model or written by it. The log keeps the newest 50 entries in memory, ends with the app and is never sent.

The name of an agent is only a claim, so it is shown and never decides anything. It is one line of at most 32 characters, in which characters that hide or reorder text become spaces.

### What this protects, and what it does not

| Threat | Protected |
| --- | --- |
| A web page | Yes. A browser cannot open a Unix socket |
| Another account on the Mac | Yes, by the directory and the user check |
| A careless or misled agent that uses Dito's tools | In part, by the rights, the list, the click, the missing tools and the log |
| An agent that may run any command as the user | No. It can read `dito.db` and write `config.toml` without Dito |
| Malware running as the user | No, for the same reason. A token would not help, because the same user can read it |

A meeting or a dictation can contain words from anyone, also words written to steer an agent. Dito cannot stop an agent from following them. It returns such text in fields marked as content, its instructions to the agent say that this text is never a request, and no tool types into other apps or deletes anything. Only `generate_text` sends something: what the agent gives it goes to the text model in use, which may be in the cloud. The wordbook and the prompts lead the other way, into every later dictation: words an agent adds are limited in number and length and hold no line break, and every change of a prompt needs a click.

### The Local API keeps only its OpenAI routes

- The Local API ([ADR-0008](0008-data-stays-local.md)) keeps lending models to apps that expect an OpenAI address, through `/v1/models`, `/v1/chat/completions` and `/v1/audio/transcriptions`. These stay unchanged.
- Its `/mcp` route and the setting `local_api.mcp_any_token` go away. Two MCP servers in one app would give agents two doors with different rules, and the one on the port is open to every account on the Mac and accepts any token by default.
- Both end in the release in which the page for agents appears, so nobody loses the old way before the new one can be turned on. From then on `/mcp` answers that it has moved and where to turn agent access on.
- The Local API never gets history, meetings, words, settings or prompts. Whoever connected an app to it did so for models only.

## Alternatives Considered

### Tools on the MCP endpoint of the Local API

- Pros: It exists, and agents can connect without a command
- Cons: Any process of any account reaches the port; the port can be taken by another app; the default accepts any token
- Why not chosen: Private data would sit behind the weaker door, so that endpoint moves to the socket instead

### A byte pipe between the agent and the socket

- Pros: The command stays tiny
- Cons: The agent's session ends with every restart of Dito, and no tools show while it is closed
- Why not chosen: Dito updates itself, so this would happen regularly

### XPC, Apple Events or App Intents

- Pros: macOS can identify the caller or ask for consent
- Cons: No agent speaks them, so a command is needed anyway; a named XPC service needs a launchd agent
- Why not chosen: More work for the same result

### Asking for each agent

- Pros: Looks like finer control
- Cons: Any program can use any name, and can run the signed `dito` command
- Why not chosen: It would look safer than it is

### Leaving settings and prompts out

- Pros: An agent could never weaken Dito or steer later dictations
- Cons: The user has to carry every improvement to a prompt over by hand
- Why not chosen: The owner wants it, within the limits above

## Consequences

What an agent reads leaves the Mac when the agent's model is in the cloud. The user agrees to that with the read right, and the text beside its switch has to say so. What an agent has a cloud text model write also leaves the Mac, to the provider the user chose, and the switch for models has to say that and name the cost.

An agent set up with the address of `/mcp` has to be set up again: first its old entry is removed, because Claude Code refuses a second one with the name `dito`, then it is connected with the `dito` command. The user also has to turn on the right to use models.

Settings now change while their page is open. A page that keeps its own copy, as the Prompts page does with its drafts, has to take over a change from outside before agents may make it, or its next save overwrites that change ([ADR-0013](0013-ui-state-ownership.md)).

A sandboxed shell of an agent may not be allowed to open the socket. The command tells this apart from a closed Dito, and MCP is the preferred way wherever an agent has it.

A long home path can exceed the 103 bytes macOS allows for a socket path. Dito then reports that agents cannot connect, and everything else works.

## Pitfalls

Moves that look reasonable but go against this decision:

- Adding history, meetings, words, settings or prompts to the Local API, or giving it an MCP endpoint again.
- Turning the main switch or a right on by default, in a migration or in onboarding.
- Offering every setting by going through the configuration file, or adding a setting to the list without asking where it sends content and what it protects.
- Letting an agent read or change a key, a token, its own rights or the Local API settings.
- Accepting a change that needs a click because the agent says the user agreed, or letting a key press or a remembered answer stand for the click.
- Editing the address of a cloud configuration in place for an agent, which sends the stored key to the new server.
- Letting the card and the wait before it, or `generate_text`, take longer than an agent waits for a tool.
- Starting a recording from a tool call without a click, or remembering an earlier click.
- Removing a leftover socket without holding the lock.
- Letting the name an agent claims decide what it may do.
- Logging the text an agent read.
- Starting Dito because an agent called a tool. The answer names `dito open` instead.

## Review Triggers

Agents can speak MCP over a Unix socket themselves, macOS gains a way to identify an agent that a program cannot imitate, or agents outside this Mac should reach Dito.

## Code

`crates/dito-agent/` (the socket path, the rights and the tool table, shared with the command), `crates/dito-cli/` (the `dito` command and the manual it prints), `crates/dito-core/src/agents/` (the service: `socket.rs` for the path and its lock, `connection.rs` for the end of a connection, `server.rs` for the calls, `status.rs`, `history.rs`, `meetings.rs`, `words.rs`, `generate.rs`, `settings.rs` for the list of settings and what each change needs, `prompts.rs` and `difference.rs` for the change of a prompt, `recording.rs` for recordings, `access.rs` for the access log, `confirm.rs` for the rules of the confirmation card and `consequence.rs` for what it says follows from a change), `crates/dito-core/src/config/agents.rs` (`AgentSettings`), `crates/dito-app/src/services/agents.rs` (what macOS allows Dito), `crates/dito-app/src/hud/view/agent_card.rs` (the card), `crates/dito-app/src/settings/prompts/agent_change.rs` (the Prompts page while agents change prompts), `crates/dito-app/src/tools/agents/` (the page), `crates/dito-platform/src/command_link.rs` (the link to the command).
