mod after_turn;
mod agent_loop;
mod artifacts;
mod aside_markup;
mod attachments;
#[cfg(unix)]
mod background;
mod browser;
mod bundled_skills;
mod cancellation;
mod chat_markdown;
mod completions;
mod composer;
mod config;
mod connection;
mod credentials;
mod diagnostics;
mod diff_syntax;
mod git_diff;
mod goal;
mod herdr;
mod identity;
mod interrupt;
mod line_diff;
mod local_time;
mod marketplace;
mod mcp;
mod mcp_cli;
mod mcp_oauth;
mod memory;
mod mermaid;
mod plans;
mod process_menu;
mod prompt_input;
mod providers;
mod questions;
mod recovery;
mod remote_control;
mod remote_tls;
mod routines;
mod sandbox;
mod search_api;
mod server_address;
mod sessions;
mod storage;
mod syntax;
mod terminal_cells;
mod terminal_paste;
mod tool_cards;
mod tui;
mod tui_companion;
mod tui_effects;
mod tui_image_preview;
mod tui_snow;
mod tui_theme;
mod tui_wave;
mod turn;
mod update;
mod user_shell;
mod voice;
#[cfg(windows)]
mod windows_process;

mod workspace_path;

use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const LOGO: &str = "┏━╸╻┏━┓┏━╸┏┓╻┏━╸\n┣╸ ┃┣┳┛┣╸ ┃┗┫┣╸\n┗━╸╹╹┗╸┗━╸╹ ╹┗━╸";

#[cfg(unix)]
const HELP: &str = HELP_TEXT;
#[cfg(windows)]
static HELP: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    HELP_TEXT
        .replace("Usage:\n", "Usage:\n  eirene update [edge] [check]   Check for or install a Windows update\n  eirene uninstall               Open Windows Installer to remove Eirene\n")
        .split_inclusive('\n')
        .filter(|line| !line.starts_with("  eirene ls ") && !line.starts_with("--task "))
        .collect()
});
const HELP_TEXT: &str = "eirene

Usage:
  eirene completions SHELL       Generate Bash, Zsh, Fish or PowerShell completions
  eirene [-C DIR] [--resume [ID] | --continue]  Open the terminal interface
  eirene ls [-C DIR] [--json]  List detached sessions (Unix)
  eirene sessions [-C DIR] [--json]  List saved sessions, newest first
  eirene sessions search QUERY [-C DIR] [--json]
  eirene sessions usage ID [--json]  Show saved token counts
  eirene sessions show ID [--json]  Show a saved conversation
  eirene sessions import PATH    Import an eirene JSON session export
  eirene sessions export ID [--json]  Export as Markdown or Python-compatible JSON
  eirene --list-providers [--json]  List known providers and support status
  eirene --configured-providers [--json]  List saved provider connections
  eirene --list-models [PROVIDER] [--json]    List models from the selected provider
  eirene -p TEXT --model MODEL     Start a saved conversation
  eirene -p TEXT --resume ID       Continue a saved conversation
  eirene -p TEXT --continue        Continue the newest session in the workspace
  eirene doctor [--json] [--live-mcp]  Check runtime health (alias --doctor)
  --live-mcp starts or contacts enabled MCP servers for a live check
  eirene mcp [add|list|get|remove|login|logout]  Manage MCP servers
  eirene plugin [command]                        Manage plugins and marketplaces
  eirene --help                     Show this help
  eirene --version                  Show the version

-C, --directory DIR  Select the workspace for prompts or session listing
--json               Emit JSON
--stream-json        Emit headless prompt events as JSON lines
-q, --quiet          Suppress the session ID notice
--choice KEY         Supply a slash-command choice in headless mode (repeatable)
--command-input TEXT Supply a slash-command text input in headless mode (repeatable)
--timeout SECONDS    Optional total prompt timeout
--task ID            Run a saved scheduled routine
--mode MODE          Set the headless approval mode
--sandbox PROFILE    Use strict, developer, read-only, workspace-write or danger-full-access
--access LEVEL       Legacy alias for sandboxed or full-access
--tools LIST         Limit the tool groups for this run
--mcp SERVERS        Grant access to named enabled MCP servers
--skills NAMES       Select the skills for this run
--max-steps N        Stop after N tool rounds
--max-tokens N       Limit cumulative model tokens for this prompt
--reduce-motion      Disable animated terminal indicators
";

enum Command {
    Help,
    Version,
    Interactive {
        directory: Option<PathBuf>,
        latest: bool,
        reduce_motion: bool,
        resume: Option<String>,
        provider: Option<String>,
        model: Option<String>,
    },
    Doctor {
        json: bool,
        live_mcp: bool,
    },
    Sessions {
        #[cfg(unix)]
        background_only: bool,
        directory: Option<PathBuf>,
        query: Option<String>,
        json: bool,
    },
    ShowSession {
        id: String,
        json: bool,
        export: bool,
    },
    SessionUsage {
        id: String,
        json: bool,
    },
    ImportSession {
        path: PathBuf,
    },
    ListProviders {
        json: bool,
        provider: Option<String>,
        configured_only: bool,
    },
    ListModels {
        json: bool,
        provider: Option<String>,
    },
    Prompt {
        text: String,
        command_mode: Option<String>,
        command_full_access: bool,
        run_options: Box<turn::RunOptions>,
        choices: Vec<String>,
        command_inputs: Vec<String>,
        provider: Option<String>,
        model: Option<String>,
        resume: Option<String>,
        latest: bool,
        directory: Option<PathBuf>,
        json: bool,
        stream: bool,
        quiet: bool,
        timeout: Option<u32>,
        max_tokens: Option<u32>,
    },
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let Some(command) = args.next() else {
        return Ok(if io::stdin().is_terminal() && io::stdout().is_terminal() {
            Command::Interactive {
                directory: None,
                latest: false,
                reduce_motion: false,
                resume: None,
                provider: None,
                model: None,
            }
        } else {
            Command::Help
        });
    };
    if command
        .to_str()
        .is_some_and(|arg| arg.starts_with("--list-models="))
    {
        return parse_model_command(std::iter::once(command).chain(args));
    }
    if command == "--doctor" || command == "doctor" {
        return parse_doctor(args);
    }
    let mut args = args.peekable();
    if command == "--json"
        && args
            .next_if(|arg| arg == "--doctor" || arg == "doctor")
            .is_some()
    {
        return parse_doctor(std::iter::once(command).chain(args));
    }
    if runtime_flag(&command) {
        return parse_model_command(std::iter::once(command).chain(args));
    }
    match command.to_str() {
        Some("-h" | "--help") if args.next().is_none() => return Ok(Command::Help),
        Some("-v" | "--version") if args.next().is_none() => return Ok(Command::Version),
        Some("sessions") => {}
        #[cfg(unix)]
        Some("ls") => {}
        Some(name @ ("skill" | "skills")) => {
            let parts = args
                .map(|part| {
                    part.into_string()
                        .map_err(|_| "extension arguments must be UTF-8")
                })
                .collect::<Result<Vec<_>, _>>()?;
            let prompt = format!("/{name} {}", parts.join(" "));
            return parse_model_command([OsString::from("-p"), OsString::from(prompt)].into_iter());
        }
        Some(
            "--list-models"
            | "--list-providers"
            | "--configured-providers"
            | "-p"
            | "--prompt"
            | "--model"
            | "--provider"
            | "--json"
            | "--stream-json"
            | "-q"
            | "--quiet"
            | "--timeout"
            | "--max-tokens"
            | "--choice"
            | "--command-input"
            | "--reduce-motion"
            | "--resume"
            | "--continue"
            | "-C"
            | "--directory",
        ) => {
            return parse_model_command(std::iter::once(command).chain(args));
        }
        _ => return Err(format!("unexpected argument {command:?}. See --help.")),
    }

    let mut args = args.peekable();
    if args.next_if(|arg| arg == "import").is_some() {
        let path = args
            .next()
            .ok_or("expected a path to an eirene session export")?;
        if path == "-h" || path == "--help" {
            return Ok(Command::Help);
        }
        if let Some(extra) = args.next() {
            return Err(format!("unexpected argument {extra:?}. See --help."));
        }
        return Ok(Command::ImportSession {
            path: PathBuf::from(path),
        });
    }
    if let Some(action) = args.next_if(|arg| arg == "show" || arg == "export" || arg == "usage") {
        let id = args.next().ok_or("expected a saved session ID")?;
        if id == "--help" || id == "-h" {
            return Ok(Command::Help);
        }
        let id = id.into_string().map_err(|_| "session ID must be UTF-8")?;
        let json = args.next_if(|arg| arg == "--json").is_some();
        if let Some(arg) = args.next() {
            return Err(format!("unexpected argument {arg:?}. See --help."));
        }
        if action == "usage" {
            return Ok(Command::SessionUsage { id, json });
        }
        return Ok(Command::ShowSession {
            id,
            json,
            export: action == "export",
        });
    }

    let query = if args.next_if(|arg| arg == "search").is_some() {
        let query = args.next().ok_or("expected a session search query")?;
        if query == "--help" || query == "-h" {
            return Ok(Command::Help);
        }
        Some(query.into_string().map_err(|_| "query must be UTF-8")?)
    } else {
        None
    };
    let mut directory = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => return Ok(Command::Help),
            Some("--json") => json = true,
            Some("-C" | "--directory") if directory.is_none() => {
                directory = Some(PathBuf::from(args.next().ok_or("expected a directory")?));
            }
            _ => return Err(format!("unexpected argument {arg:?}. See --help.")),
        }
    }
    Ok(Command::Sessions {
        #[cfg(unix)]
        background_only: command == "ls" && query.is_none(),
        directory,
        query,
        json,
    })
}

fn parse_doctor(args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let (mut json, mut live_mcp) = (false, false);
    for arg in args {
        match arg.to_str() {
            Some("--json") if !json => json = true,
            Some("--live-mcp") if !live_mcp => live_mcp = true,
            Some("-h" | "--help") => return Ok(Command::Help),
            _ => return Err(format!("unexpected argument {arg:?}. See --help.")),
        }
    }
    Ok(Command::Doctor { json, live_mcp })
}

fn runtime_flag(arg: &std::ffi::OsStr) -> bool {
    arg.to_str().is_some_and(|arg| {
        matches!(
            arg.split_once('=').map_or(arg, |(flag, _)| flag),
            "--mode" | "--access" | "--sandbox" | "--tools" | "--mcp" | "--skills" | "--max-steps"
        )
    })
}

fn parse_model_command(args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut args = args.peekable();
    let mut discovery = None;
    let mut discovery_provider = None;
    let mut json = false;
    let mut stream = false;
    let mut quiet = false;
    let mut text = None;
    let mut choices = Vec::new();
    let mut command_inputs = Vec::new();
    let mut model = None;
    let mut provider = None;
    let mut timeout = None;
    let mut max_tokens = None;
    let mut resume = None;
    let mut latest = false;
    let mut reduce_motion = false;
    let mut directory = None;
    let mut runtime_options = std::collections::BTreeMap::new();
    while let Some(arg) = args.next() {
        if runtime_flag(&arg) {
            let raw = arg.to_str().unwrap();
            let (flag, inline) = raw
                .split_once('=')
                .map_or((raw, None), |(flag, value)| (flag, Some(value)));
            let value = match inline {
                Some(value) => value.to_owned(),
                None => args
                    .next()
                    .ok_or_else(|| format!("expected a value after {flag}"))?
                    .into_string()
                    .map_err(|_| format!("{flag} must be UTF-8"))?,
            };
            runtime_options.insert(flag.to_string(), value);
            continue;
        }
        let target = match arg.to_str() {
            Some("-h" | "--help") => return Ok(Command::Help),
            Some("--list-models" | "--list-providers" | "--configured-providers")
                if discovery.is_none() =>
            {
                if arg == "--list-models"
                    && let Some(value) =
                        args.next_if(|value| !value.to_string_lossy().starts_with('-'))
                {
                    discovery_provider =
                        Some(value.into_string().map_err(|_| "provider must be UTF-8")?);
                }
                discovery = arg.into_string().ok();
                continue;
            }
            Some(value) if discovery.is_none() && value.starts_with("--list-models=") => {
                discovery_provider = value
                    .split_once('=')
                    .map(|(_, provider)| provider.to_owned());
                discovery = Some("--list-models".into());
                continue;
            }
            Some("--reduce-motion") => {
                reduce_motion = true;
                continue;
            }
            Some("--stream-json") => {
                stream = true;
                continue;
            }
            Some("-q" | "--quiet") => {
                quiet = true;
                continue;
            }
            Some("--json") => {
                json = true;
                continue;
            }
            Some("--choice") => {
                let choice = args.next().ok_or("expected a value after --choice")?;
                choices.push(choice.into_string().map_err(|_| "choice must be UTF-8")?);
                continue;
            }
            Some("--command-input") => {
                let input = args
                    .next()
                    .ok_or("expected a value after --command-input")?;
                command_inputs.push(
                    input
                        .into_string()
                        .map_err(|_| "command input must be UTF-8")?,
                );
                continue;
            }
            Some("-p" | "--prompt") if text.is_none() => &mut text,
            Some("--model") if model.is_none() => &mut model,
            Some("--provider") if provider.is_none() => &mut provider,
            Some("--timeout") if timeout.is_none() => &mut timeout,
            Some("--max-tokens") if max_tokens.is_none() => &mut max_tokens,
            Some("--resume") if resume.is_none() => {
                resume = Some(
                    match args.next_if(|value| !value.to_string_lossy().starts_with('-')) {
                        Some(value) => value
                            .into_string()
                            .map_err(|_| "session ID must be UTF-8")?,
                        None => String::new(),
                    },
                );
                continue;
            }
            Some("--continue") if !latest => {
                latest = true;
                continue;
            }
            Some("-C" | "--directory") if directory.is_none() => {
                directory = Some(PathBuf::from(args.next().ok_or("expected a directory")?));
                continue;
            }
            _ => return Err(format!("unexpected argument {arg:?}. See --help.")),
        };
        let value = args
            .next()
            .ok_or_else(|| format!("expected a value after {arg:?}"))?;
        let value = value
            .into_string()
            .map_err(|_| format!("value for {arg:?} must be UTF-8"))?;
        if value.trim().is_empty() && arg != "-p" && arg != "--prompt" {
            return Err(format!("value for {arg:?} cannot be empty"));
        }
        *target = Some(value);
    }
    if json && stream {
        return Err("use either --json or --stream-json, not both".into());
    }
    if latest && resume.is_some() {
        return Err("--resume and --continue are mutually exclusive".into());
    }
    if text.is_none() && (!choices.is_empty() || !command_inputs.is_empty()) {
        return Err("--choice and --command-input require --prompt".into());
    }
    if text.is_none() && !runtime_options.is_empty() {
        return Err("runtime options require --prompt".into());
    }
    let mut command_mode = runtime_options
        .remove("--mode")
        .map(|mode| mode.to_ascii_lowercase());
    if command_mode
        .as_deref()
        .is_some_and(|mode| !matches!(mode, "auto" | "manual" | "accept" | "plan"))
    {
        return Err("--mode must be auto, manual, accept or plan".into());
    }
    let access = runtime_options.remove("--access");
    let sandbox = runtime_options.remove("--sandbox");
    if access.is_some() && sandbox.is_some() {
        return Err("use either --access or --sandbox".into());
    }
    if sandbox.is_some() && command_mode.is_none() {
        command_mode = Some("auto".into());
    }
    let sandbox_read_only = sandbox.as_deref() == Some("read-only");
    let command_full_access = match (sandbox.as_deref(), access.as_deref()) {
        (None, None | Some("sandboxed"))
        | (Some("strict" | "developer" | "read-only" | "workspace-write"), None) => false,
        (None, Some("full-access")) | (Some("danger-full-access"), None) => true,
        (Some(_), _) => {
            return Err(
                "--sandbox must be strict, developer, read-only, workspace-write or danger-full-access".into(),
            );
        }
        _ => return Err("--access must be sandboxed or full-access".into()),
    };
    let names = |value: String| match value.trim().to_ascii_lowercase().as_str() {
        "*" | "all" | "every" => vec!["*".into()],
        "" | "none" => Vec::new(),
        _ => value
            .split(|ch: char| ch == ',' || ch.is_whitespace())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    };
    let groups = runtime_options.remove("--tools");
    let groups = groups
        .map(|value| routines::tool_groups(&value))
        .transpose()
        .map_err(|err| err.to_string())?;
    let run_options = turn::RunOptions {
        sandbox_profile: match sandbox.as_deref() {
            Some("strict") => Some("strict"),
            Some("developer") => Some("developer"),
            _ => None,
        },
        sandbox_read_only,
        groups,
        mcp: runtime_options.remove("--mcp").map(names),
        skills: runtime_options.remove("--skills").map(names),
        max_steps: positive_limit(runtime_options.remove("--max-steps"), "--max-steps")?,
    };
    match (discovery.as_deref(), text) {
        (Some(action), None)
            if timeout.is_none()
                && max_tokens.is_none()
                && resume.is_none()
                && model.is_none()
                && !latest
                && !quiet
                && !stream
                && directory.is_none() =>
        {
            if action == "--list-models" {
                Ok(Command::ListModels {
                    json,
                    provider: discovery_provider
                        .filter(|value| !value.is_empty())
                        .or(provider),
                })
            } else {
                Ok(Command::ListProviders {
                    json,
                    provider,
                    configured_only: action == "--configured-providers",
                })
            }
        }
        (None, Some(text)) => {
            if resume.as_deref().is_some_and(|id| id.trim().is_empty()) {
                return Err("--prompt requires a session ID when used with --resume".into());
            }
            let timeout = positive_limit(timeout, "--timeout")?;
            let max_tokens = positive_limit(max_tokens, "--max-tokens")?;
            Ok(Command::Prompt {
                text,
                command_mode,
                command_full_access,
                run_options: Box::new(run_options),
                choices,
                command_inputs,
                provider,
                model,
                resume,
                latest,
                directory,
                json,
                stream,
                quiet,
                timeout,
                max_tokens,
            })
        }
        (None, None) if !json && !stream && !quiet && timeout.is_none() && max_tokens.is_none() => {
            Ok(Command::Interactive {
                directory,
                latest,
                reduce_motion,
                resume,
                provider,
                model,
            })
        }
        _ => Err("choose one discovery command or supply --prompt. See --help.".into()),
    }
}

fn positive_limit(value: Option<String>, flag: &str) -> Result<Option<u32>, String> {
    value
        .map(|value| {
            value
                .parse::<u32>()
                .ok()
                .filter(|value| *value > 0)
                .ok_or_else(|| format!("{flag} requires a positive integer"))
        })
        .transpose()
}

fn run(command: Command, mut output: impl Write) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        Command::Help => output.write_all(HELP.as_bytes())?,
        Command::Version => writeln!(output, "eirene {}", env!("CARGO_PKG_VERSION"))?,
        Command::Interactive {
            directory,
            resume,
            latest,
            reduce_motion,
            provider,
            model,
        } => {
            let (directory, resume) = if latest {
                let workspace = match directory {
                    Some(path) => sessions::resolve_workspace(path)?,
                    None => env::current_dir()?.canonicalize()?,
                };
                let Some(session) =
                    sessions::latest(&sessions::data_dir()?.join("sessions"), &workspace)?
                else {
                    writeln!(output, "no saved sessions for {}", workspace.display())?;
                    return Ok(());
                };
                (Some(workspace), Some(session.id))
            } else {
                (directory, resume)
            };
            if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
                if resume.as_deref() == Some("") {
                    let workspace =
                        sessions::resolve_workspace(directory.unwrap_or(std::env::current_dir()?))?;
                    let rows =
                        sessions::recent(&sessions::data_dir()?.join("sessions"), &workspace)?;
                    if rows.is_empty() {
                        writeln!(output, "no saved sessions for {}", workspace.display())?;
                    } else {
                        writeln!(output, "sessions for {}:", workspace.display())?;
                        for row in rows {
                            let stamp = format!(
                                "{}  ",
                                local_time::minute(row.modified.unwrap_or(std::time::UNIX_EPOCH))?
                            );
                            let suffix = if row.turns == 1 { "" } else { "s" };
                            let short = sessions::short_id(&row.id);
                            writeln!(
                                output,
                                "  {}\n    {}  {stamp}{} turn{suffix}",
                                terminal_text(&row.name),
                                terminal_text(&short),
                                row.turns
                            )?;
                        }
                        writeln!(output, "\nresume one with: eirene --resume <id>")?;
                    }
                    return Ok(());
                }
                return Err("the interactive interface requires a terminal".into());
            }
            {
                let mut workspace = directory.map(sessions::resolve_workspace).transpose()?;
                // The screen guard must be able to restore stdout on drop.
                drop(output);
                let resume = if resume.as_deref() == Some("") {
                    let folder = workspace
                        .take()
                        .map_or_else(|| env::current_dir()?.canonicalize(), Ok)?;
                    let rows = sessions::recent(&sessions::data_dir()?.join("sessions"), &folder)?;
                    if rows.is_empty() {
                        println!("no saved sessions for {}", folder.display());
                        return Ok(());
                    }
                    let Some(id) = tui::choose_resume(io::stdout(), &folder, rows)? else {
                        return Ok(());
                    };
                    workspace = Some(folder);
                    Some(id)
                } else {
                    resume
                };
                #[cfg(unix)]
                if let Some(id) = &resume
                    && background::attach(id)?
                {
                    return Ok(());
                }
                let resume = resume
                    .map(|id| sessions::resolve_id(&sessions::data_dir()?.join("sessions"), &id))
                    .transpose()?;
                #[cfg(unix)]
                let background = background::Background::supervise()?;
                tui::run(
                    io::stdout(),
                    workspace,
                    resume,
                    provider,
                    model,
                    reduce_motion,
                    #[cfg(unix)]
                    background,
                )?;
            }
        }
        Command::Doctor { json, live_mcp } => {
            let report = diagnostics::collect(&std::env::current_dir()?, live_mcp)?;
            if json {
                write_json(&mut output, &report)?;
            } else {
                diagnostics::render(&report, &mut output)?;
            }
            if report["ok"] != true {
                return Err(diagnostics::NotReady.into());
            }
        }
        Command::ListProviders {
            json,
            provider,
            configured_only,
        } => {
            let config = config::Config::load()?;
            let rows = config.providers(provider.as_deref(), configured_only);
            if json {
                write_json(&mut output, &serde_json::json!({"data": rows}))?;
            } else if rows.is_empty() {
                writeln!(output, "no configured providers")?;
            } else {
                for row in rows {
                    let mut marks = Vec::new();
                    if row.configured {
                        marks.push("configured");
                    }
                    if row.active {
                        marks.push("active");
                    }
                    if !row.supported {
                        marks.push("Python only");
                    }
                    write!(output, "{} — {}", row.provider, row.name)?;
                    if !marks.is_empty() {
                        write!(output, " ({})", marks.join(", "))?;
                    }
                    writeln!(output)?;
                }
            }
        }
        Command::ListModels { json, provider } => {
            let config = config::Config::load()?;
            let connection = config.connection(provider.as_deref())?;
            let models = providers::models(
                connection.protocol,
                connection.base_url,
                connection.api_key.as_deref(),
                None,
            )?;
            if json {
                write_json(&mut output, &models)?;
            } else if models.is_empty() {
                writeln!(output, "no Ollama models installed")?;
            } else {
                for model in models {
                    writeln!(output, "{}", plain(&model))?;
                }
            }
        }
        Command::Prompt {
            text,
            command_mode,
            command_full_access,
            run_options,
            choices,
            command_inputs,
            provider,
            model,
            resume,
            latest,
            directory,
            json,
            stream,
            quiet,
            timeout,
            max_tokens,
        } => {
            if let Some(profile) = run_options.sandbox_profile {
                config::COMMAND_PROFILE
                    .set(profile)
                    .map_err(|_| "Command profile already selected")?;
            }
            let mut report = HeadlessReport::new(text);
            let result = (|| -> Result<(), Box<dyn std::error::Error>> {
                report.input = prompt_input::read(report.input.clone())?;
                if let Some(command) = report.input.split_whitespace().next()
                    && matches!(
                        command.to_ascii_lowercase().as_str(),
                        "/recap" | "/prompt-suggest" | "/fast"
                    )
                {
                    return Err(format!("{command} is an interactive interface command").into());
                }
                let slash = report.input.trim();
                let (command, args) = slash.split_once(char::is_whitespace).unwrap_or((slash, ""));
                #[cfg(windows)]
                if matches!(
                    command.to_ascii_lowercase().as_str(),
                    "/bg" | "/background" | "/schedule" | "/routines"
                ) {
                    return Err(format!("{command} is unavailable on Windows").into());
                }
                #[cfg(windows)]
                if command.eq_ignore_ascii_case("/sandbox") && args.is_empty() {
                    let workspace = directory
                        .clone()
                        .map(sessions::resolve_workspace)
                        .transpose()?
                        .map_or_else(env::current_dir, Ok)?;
                    let plan = command_mode.as_deref() == Some("plan");
                    report.output = crate::sandbox::probe(
                        &workspace,
                        !run_options.sandbox_read_only && !plan,
                        command_full_access && !plan,
                    )?;
                    if stream {
                        write_json_event(
                            &mut output,
                            &serde_json::json!({"type":"text","text":report.output}),
                        )?;
                    } else if !json {
                        writeln!(output, "{}", report.output)?;
                    }
                    return Ok(());
                }
                if command.eq_ignore_ascii_case("/update") {
                    let visible = !json && !stream && io::stderr().is_terminal();
                    let mut shown = false;
                    let result = update::run(args, |progress| {
                        if visible {
                            let width =
                                crossterm::terminal::size().map_or(80, |(w, _)| usize::from(w));
                            let meter = progress.lines(width.saturating_sub(1)).join("  ");
                            let (meter, _) = terminal_cells::clip(&meter, width.saturating_sub(1));
                            eprint!("\r\x1b[2K\x1b[97m{meter}\x1b[0m");
                            shown = true;
                        }
                    });
                    if shown {
                        eprint!("\r\x1b[2K");
                    }
                    report.output = result?;
                    if stream {
                        write_json_event(
                            &mut output,
                            &serde_json::json!({"type": "text", "text": report.output}),
                        )?;
                    } else if !json {
                        writeln!(output, "{}", report.output)?;
                    }
                    return Ok(());
                }
                if report.input.trim().eq_ignore_ascii_case("/restart") {
                    return Err("/restart is an interactive interface command".into());
                }
                let inline_search_args = search_api::command_args(report.input.trim())
                    .is_some_and(|args| !args.is_empty());
                if inline_search_args {
                    report.input = "/search-api".into();
                    return Err(search_api::INLINE_KEY_ERROR.into());
                }
                let mcp_args = mcp::command_args(report.input.trim())
                    .map(|(command, args)| (command, args.to_owned()));
                if let Some((command, _)) = &mcp_args {
                    report.input = format!("/{command}");
                }
                let workspace = directory.map(sessions::resolve_workspace).transpose()?;
                let directory = sessions::data_dir()?.join("sessions");
                let resume = if latest {
                    let workspace = workspace.clone().map_or_else(env::current_dir, Ok)?;
                    let Some(session) = sessions::latest(&directory, &workspace)? else {
                        if !json && !stream {
                            writeln!(output, "no saved sessions for {}", workspace.display())?;
                        }
                        return Ok(());
                    };
                    Some(session.id)
                } else {
                    resume
                };
                let resume = match resume {
                    Some(id) if !id.trim().is_empty() => {
                        Some(sessions::resolve_id(&directory, &id)?)
                    }
                    resume => resume,
                };
                if let Some((command, args)) = routines::command_args(report.input.trim()) {
                    let workspace = workspace.map_or_else(env::current_dir, Ok)?;
                    let (text, data, result) = routines::headless(
                        routines::Host {
                            workspace: &workspace,
                            mode: command_mode.as_deref().unwrap_or("auto"),
                            provider: provider.as_deref(),
                            model: model.as_deref(),
                            full_access: command_full_access,
                            sandbox_read_only: run_options.sandbox_read_only,
                            session_edits: false,
                            ask: &mut |_| Ok(None),
                            emit: &mut |_| {},
                        },
                        command,
                        args,
                        &choices,
                        &command_inputs,
                    );
                    report.output = text;
                    report.data = data;
                    if stream {
                        write_json_event(
                            &mut output,
                            &serde_json::json!({
                                "type": "text", "text": report.output,
                            }),
                        )?;
                    } else if !json {
                        write!(output, "{}", terminal_text(&report.output))?;
                    }
                    result?;
                    return Ok(());
                }
                if let Some((command, args)) = mcp_args {
                    let workspace = workspace.map_or_else(env::current_dir, Ok)?;
                    let bridge = mcp::Bridge::start(
                        &workspace,
                        "auto",
                        command,
                        &args,
                        Some((&choices, &command_inputs)),
                    )?;
                    let mut failure = None;
                    bridge.headless(|event| match event {
                        mcp::Event::Notice {
                            text,
                            warning: false,
                        } => {
                            report.output.push_str(&terminal_text(&text));
                            report.output.push('\n');
                        }
                        mcp::Event::Data { data } => report.data = data,
                        mcp::Event::Notice {
                            text,
                            warning: true,
                        } => {
                            failure = Some(io::Error::other(terminal_text(&text)));
                        }
                        _ => {}
                    })?;
                    if !report.output.is_empty() {
                        if stream {
                            write_json_event(
                                &mut output,
                                &serde_json::json!({
                                    "type": "text", "text": report.output,
                                }),
                            )?;
                        } else if !json {
                            write!(output, "{}", report.output)?;
                        }
                    }
                    if let Some(error) = failure {
                        return Err(error.into());
                    }
                    return Ok(());
                }
                if search_api::command_args(report.input.trim()).is_some() {
                    let result = search_api::headless(
                        choices,
                        !command_inputs.is_empty(),
                        &mut report.output,
                        &mut report.data,
                    );
                    report.input = "/search-api".into();
                    if !report.output.is_empty() {
                        if stream {
                            write_json_event(
                                &mut output,
                                &serde_json::json!({
                                    "type": "text", "text": report.output,
                                }),
                            )?;
                        } else if !json {
                            write!(output, "{}", report.output)?;
                        }
                    }
                    result?;
                    return Ok(());
                }
                if !choices.is_empty() || !command_inputs.is_empty() {
                    return Err(
                        "--choice and --command-input are supported only with /mcp and /search-api"
                            .into(),
                    );
                }
                let interrupt = interrupt::Interrupt::start()?;
                let cancellation = Some(interrupt.cancellation());
                if report
                    .input
                    .split_whitespace()
                    .next()
                    .is_some_and(|command| command.eq_ignore_ascii_case("/undo"))
                {
                    if !report.input.trim().eq_ignore_ascii_case("/undo") {
                        return Err("use /undo".into());
                    }
                    let id = resume
                        .as_deref()
                        .ok_or("/undo requires --resume ID or --continue")?;
                    let root = workspace.clone().map_or_else(env::current_dir, Ok)?;
                    let summary = sessions::undo_recovery(&directory, id, &root)?;
                    report.output = format!("{summary}\n");
                    if stream {
                        write_json_event(
                            &mut output,
                            &serde_json::json!({"type":"text","text":report.output}),
                        )?;
                    } else if !json {
                        write!(output, "{}", terminal_text(&report.output))?;
                    }
                    return Ok(());
                }
                let instruction =
                    if let Some((security, base)) = git_diff::review_command(report.input.trim()) {
                        let root = workspace.clone().map_or_else(env::current_dir, Ok)?;
                        match git_diff::review(&root, base, security, interrupt.cancellation())? {
                            Some((label, instruction)) => {
                                report.input = label;
                                Some(instruction)
                            }
                            None => {
                                report.output = "Nothing to review\n".into();
                                if stream {
                                    write_json_event(
                                        &mut output,
                                        &serde_json::json!({"type":"text","text":report.output}),
                                    )?;
                                } else if !json {
                                    write!(output, "{}", report.output)?;
                                }
                                return Ok(());
                            }
                        }
                    } else {
                        None
                    };
                let mut pending_id = None;
                let mut workspace = workspace;
                if let Some(args) = goal::args(report.input.trim()) {
                    let root = if let Some(root) = &workspace {
                        root.clone()
                    } else if let Some(id) = &resume {
                        PathBuf::from(sessions::transcript(&directory, id)?.session.sandbox)
                            .canonicalize()?
                    } else {
                        env::current_dir()?.canonicalize()?
                    };
                    let id = resume
                        .clone()
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                    let result = goal::command(&root, &id, args, false)?;
                    report.session = resume.clone();
                    let Some(prompt) = result.prompt else {
                        report.output = result.text;
                        if stream {
                            write_json_event(
                                &mut output,
                                &serde_json::json!({"type":"text","text":report.output}),
                            )?;
                        } else if !json {
                            writeln!(output, "{}", terminal_text(&report.output))?;
                        }
                        return Ok(());
                    };
                    report.input = prompt;
                    if resume.is_none() {
                        pending_id = Some(id);
                    }
                    workspace = Some(root);
                }
                let turn = turn::Turn::prepare(turn::Request {
                    directory: &directory,
                    resume: resume.as_deref(),
                    pending_id: pending_id.as_deref(),
                    workspace: workspace.as_deref(),
                    provider: provider.as_deref(),
                    model,
                    timeout,
                    max_tokens,
                })?;
                report.session = Some(turn.session_id().to_owned());
                report.provider = Some(turn.provider());
                report.model = Some(turn.model.clone());
                let mode = if instruction.is_some() {
                    "plan"
                } else {
                    command_mode.as_deref().unwrap_or(
                        if command_full_access
                            || run_options.sandbox_read_only
                            || run_options.groups.is_some()
                            || run_options.mcp.is_some()
                        {
                            "auto"
                        } else {
                            "plan"
                        },
                    )
                };
                if stream {
                    write_json_event(
                        &mut output,
                        &serde_json::json!({
                            "type": "start", "session": report.session, "provider": report.provider,
                            "model": report.model, "cwd": turn.workspace,
                            "mode": mode, "tools": run_options.groups, "mcp": run_options.mcp, "skills": run_options.skills,
                        }),
                    )?;
                }
                let turn_output = std::cell::RefCell::new(&mut output);
                let stream_error = std::cell::RefCell::new(None);
                let tool_calls = std::cell::RefCell::new(Vec::new());
                let partial = std::cell::RefCell::new(turn::TurnReport::default());
                let files_edited = std::cell::RefCell::new(std::collections::BTreeSet::new());
                let completed = turn.execute(
                    &report.input,
                    instruction.as_deref(),
                    &mut report.output,
                    cancellation,
                    turn::ToolUi {
                        meter: Some(&partial),
                        artifacts: false,
                        mode,
                        options: *run_options,
                        full_access: instruction.is_none() && command_full_access,
                        files: &[],
                        ask: None,
                        approve: None,
                        activity: &|event| {
                            let kind = event["activity"].as_str().unwrap_or_default();
                            if kind == "finished" {
                                for change in event["changes"].as_array().into_iter().flatten() {
                                    if let Some(path) = change["path"].as_str() {
                                        files_edited.borrow_mut().insert(path.to_owned());
                                    }
                                }
                                tool_calls.borrow_mut().push(serde_json::json!({
                                    "name": event["name"], "label": event["label"],
                                    "is_error": event["error"], "seconds": event["seconds"],
                                }));
                            }
                            if stream {
                                let result = write_json_event(
                                    &mut **turn_output.borrow_mut(),
                                    &serde_json::json!({"type": "tool_activity", "event": event}),
                                );
                                if let Err(error) = result {
                                    *stream_error.borrow_mut() = Some(error);
                                }
                            }
                        },
                    },
                    |chunk| {
                        if stream {
                            write_json_event(
                                &mut **turn_output.borrow_mut(),
                                &serde_json::json!({"type": "text", "text": chunk}),
                            )?;
                        } else if !json {
                            let mut output = turn_output.borrow_mut();
                            write!(output, "{}", terminal_text(chunk))?;
                            output.flush()?;
                        }
                        Ok(())
                    },
                );
                report.tool_calls = tool_calls.into_inner();
                report.files_edited = files_edited.into_inner().into_iter().collect();
                let partial = partial.into_inner();
                report.usage = partial.usage;
                report.verification = partial.verification;
                report.saved = partial.saved;
                report.cost_usd = report.usage.cost_usd;
                let completed = completed?;
                if let Some(error) = stream_error.into_inner() {
                    return Err(error.into());
                }
                report.usage = completed.usage;
                report.cost_usd = completed.cost_usd;
                report.saved = true;
                if !json && !stream {
                    writeln!(output)?;
                    if !quiet {
                        eprintln!("Session {}", report.session.as_deref().unwrap_or_default());
                    }
                }
                Ok(())
            })();
            if json || stream {
                report.write(
                    &mut output,
                    stream,
                    result.as_ref().err().map(|error| error.as_ref()),
                )?;
            }
            result?;
        }
        Command::SessionUsage { id, json } => {
            let directory = sessions::data_dir()?.join("sessions");
            let mut usage = sessions::usage(&directory, &id, true)?;
            if let Ok(config) = config::Config::load() {
                usage.estimate_cost(&config);
            }
            if json {
                write_json(&mut output, &usage)?;
            } else {
                for line in usage.summary() {
                    writeln!(output, "{}", plain(&line))?;
                }
            }
        }
        Command::ImportSession { path } => {
            let directory = sessions::data_dir()?.join("sessions");
            let id = sessions::PromptSession::import(&directory, &path, None)?;
            writeln!(output, "{id}")?;
        }
        Command::ShowSession { id, json, export } => {
            let directory = sessions::data_dir()?.join("sessions");
            if export {
                let session = sessions::export(&directory, &id)?;
                if json {
                    write_json(&mut output, &session)?;
                } else {
                    session.write_markdown(&mut output)?;
                }
                return Ok(());
            }
            let transcript = sessions::transcript(&directory, &id)?;
            if json {
                write_json(&mut output, &transcript)?;
            } else {
                writeln!(
                    output,
                    "{} ({})",
                    plain(&transcript.session.name),
                    plain(&id)
                )?;
                for message in transcript.messages {
                    let speaker = if message.role == "user" {
                        "User"
                    } else {
                        "eirene"
                    };
                    writeln!(output, "\n{speaker}")?;
                    writeln!(output, "{}", terminal_text(&message.content))?;
                }
            }
        }
        Command::Sessions {
            #[cfg(unix)]
            background_only,
            directory,
            query,
            json,
        } => {
            let workspace = directory.map(sessions::resolve_workspace).transpose()?;
            #[cfg(unix)]
            if background_only {
                {
                    let rows = background::list(workspace.as_deref())?;
                    if json {
                        write_json(&mut output, &rows)?;
                    } else if rows.is_empty() {
                        writeln!(output, "no background sessions")?;
                    } else {
                        for row in rows {
                            writeln!(
                                output,
                                "{}  {}  {}",
                                row.id,
                                row.status,
                                plain(&row.workspace.to_string_lossy())
                            )?;
                        }
                    }
                    return Ok(());
                }
            }
            let directory = sessions::data_dir()?.join("sessions");
            if let Some(query) = query {
                let hits = sessions::search(&directory, workspace.as_deref(), &query)?;
                if json {
                    write_json(&mut output, &hits)?;
                } else if hits.is_empty() {
                    writeln!(output, "no matching sessions")?;
                } else {
                    for hit in hits {
                        write_session(&mut output, &hit.session)?;
                        for snippet in hit.snippets {
                            writeln!(output, "  {}", plain(&snippet))?;
                        }
                    }
                }
                return Ok(());
            }
            let rows = sessions::list(&directory, workspace.as_deref())?;
            if json {
                write_json(&mut output, &rows)?;
            } else if rows.is_empty() {
                writeln!(output, "no saved sessions")?;
            } else {
                for row in rows {
                    write_session(&mut output, &row)?;
                }
            }
        }
    }
    Ok(())
}

struct HeadlessReport {
    input: String,
    output: String,
    data: serde_json::Value,
    tool_calls: Vec<serde_json::Value>,
    files_edited: Vec<String>,
    verification: serde_json::Value,
    session: Option<String>,
    provider: Option<&'static str>,
    model: Option<String>,
    usage: providers::Usage,
    cost_usd: Option<f64>,
    started: std::time::Instant,
    saved: bool,
}

impl HeadlessReport {
    fn new(input: String) -> Self {
        Self {
            input,
            output: String::new(),
            data: serde_json::Value::Null,
            tool_calls: Vec::new(),
            files_edited: Vec::new(),
            verification: serde_json::Value::Null,
            session: None,
            provider: None,
            model: None,
            usage: providers::Usage::default(),
            cost_usd: None,
            started: std::time::Instant::now(),
            saved: false,
        }
    }

    fn write(
        &self,
        mut output: impl Write,
        stream: bool,
        error: Option<&(dyn std::error::Error + 'static)>,
    ) -> io::Result<()> {
        let code = error.map_or(0, error_exit_code);
        let (status, kind) = match code {
            0 => ("completed", None),
            124 => ("timeout", Some("timeout")),
            130 => ("interrupted", Some("interrupted")),
            2 => ("failed", Some("input")),
            6 => ("incomplete", Some("incomplete")),
            _ => ("failed", Some("failed")),
        };
        let message = error.map(ToString::to_string);
        let mut payload = serde_json::json!({
            "input": self.input, "output": self.output,
            "provider": self.provider, "model": self.model, "session": self.session,
            "duration_seconds": (self.started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
            "status": status, "error_kind": kind,
            "errors": message.iter().collect::<Vec<_>>(),
            "cost_source": self.cost_usd.map(|_|if self.usage.cost_usd.is_some(){"reported"}else{"estimated"}),
            "cost_usd": self.cost_usd, "tool_calls": self.tool_calls, "files_edited": self.files_edited, "data": self.data,
            "verification": self.verification,
            "exit_code": code,
        });
        let mut counters = sessions::counters(&self.usage);
        counters.as_object_mut().unwrap().remove("cost_usd");
        if self.usage.tool_calls == 0 && !self.tool_calls.is_empty() {
            counters["tool_call_count"] = serde_json::json!(self.tool_calls.len());
        }
        payload
            .as_object_mut()
            .unwrap()
            .append(counters.as_object_mut().unwrap());
        if stream {
            if let Some(message) = message {
                write_json_event(
                    &mut output,
                    &serde_json::json!({
                        "type": "error", "text": message, "kind": kind,
                    }),
                )?;
            }
            payload["type"] = serde_json::json!("result");
            write_json_event(output, &payload)
        } else {
            payload["text"] = serde_json::json!(self.output);
            payload["session_id"] = serde_json::json!(self.session.as_ref().filter(|_| self.saved));
            write_json(output, &payload)
        }
    }
}

fn error_exit_code(error: &(dyn std::error::Error + 'static)) -> u8 {
    if error.is::<prompt_input::InputError>() {
        return 2;
    }
    if error
        .downcast_ref::<io::Error>()
        .is_some_and(agent_loop::is_incomplete)
    {
        return 6;
    }
    match error.downcast_ref::<io::Error>().map(io::Error::kind) {
        Some(io::ErrorKind::TimedOut) => 124,
        Some(io::ErrorKind::Interrupted) => 130,
        _ => 1,
    }
}

fn write_session(mut output: impl Write, row: &sessions::Session) -> io::Result<()> {
    writeln!(
        output,
        "{}  {}  {}",
        plain(&sessions::short_id(&row.id)),
        plain(&row.name),
        plain(&row.sandbox)
    )
}

fn write_json_event(mut output: impl Write, event: &serde_json::Value) -> io::Result<()> {
    write_json(&mut output, event)?;
    output.flush()
}

fn write_json(mut output: impl Write, value: &impl serde::Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut output, value).map_err(io::Error::other)?;
    writeln!(output)
}

fn terminal_text(text: &str) -> String {
    text.chars()
        .filter(|ch| matches!(ch, '\n' | '\t') || !ch.is_control())
        .collect()
}

fn plain(text: &str) -> String {
    text.split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|ch| !ch.is_control())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn main() -> ExitCode {
    #[cfg(windows)]
    if let Some(result) = sandbox::windows::native::dispatch() {
        return match result {
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("Windows Native Developer: {error}");
                ExitCode::FAILURE
            }
        };
    }
    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            sandbox::runtime::cleanup()
        }
    }
    let _cleanup = Cleanup;
    #[cfg(windows)]
    if env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--internal-appcontainer")) {
        match sandbox::windows::container::run() {
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("Windows sandbox failed: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
    if let Some(code) = completions::dispatch() {
        return code;
    }
    update::remember_executable();
    #[cfg(windows)]
    if let Some(action) = env::args()
        .nth(1)
        .filter(|s| matches!(s.as_str(), "update" | "uninstall" | "--setup-update"))
    {
        let args = env::args().skip(2).collect::<Vec<_>>();
        let shortcut = action == "--setup-update";
        let result = if shortcut || action == "update" {
            update::run(&args.join(" "), |event| {
                if let update::Progress::Stage(message) = event {
                    eprintln!("{message}");
                }
            })
        } else if args.is_empty() {
            update::windows_setup(None)
        } else {
            Err(io::Error::other("use eirene uninstall"))
        };
        if shortcut && result.as_deref().ok() != Some(update::SETUP_MESSAGE) {
            let message = match &result {
                Ok(message) => message.clone(),
                Err(error) => format!("Update failed: {error}"),
            };
            let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
            // The Start menu console closes on exit. Keep the outcome visible.
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                    std::ptr::null_mut(),
                    text.as_ptr(),
                    windows_sys::w!("Eirene Update"),
                    0,
                );
            }
        }
        return match result {
            Ok(message) => {
                println!("{message}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("{action} failed: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let command = {
        let args = env::args_os().skip(1).collect::<Vec<_>>();
        if matches!(
            args.first().and_then(|s| s.to_str()),
            Some("plugin" | "plugins")
        ) {
            return mcp::plugin_cli::dispatch(&args[1..]);
        }
        if let Some(code) = mcp_cli::dispatch(&args) {
            return ExitCode::from(code);
        }
        #[cfg(unix)]
        if let Some(result) = routines::task_cli(&args) {
            return match result {
                Ok(code) => ExitCode::from(code),
                Err(error) => {
                    eprintln!("eirene: {error}");
                    ExitCode::FAILURE
                }
            };
        }
        parse(args.into_iter())
    };
    let command = match command {
        Ok(command) => command,
        Err(error) => {
            eprintln!("eirene: {error}");
            return ExitCode::from(2);
        }
    };

    let result = run(command, io::stdout().lock());
    let _ = process_menu::stop_all();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if error.is::<diagnostics::NotReady>() => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("eirene: {error}");
            ExitCode::from(error_exit_code(error.as_ref()))
        }
    }
}
