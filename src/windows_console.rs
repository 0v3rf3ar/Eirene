use crate::{providers, sessions, turn, update};
use std::io::{self, Write};
use std::path::PathBuf;

pub fn run(
    directory: Option<PathBuf>,
    mut resume: Option<String>,
    mut provider: Option<String>,
    mut model: Option<String>,
    reduce_motion: bool,
) -> io::Result<()> {
    let mut pending_shell = Vec::new();
    let store = sessions::data_dir()?.join("sessions");
    let explicit = directory.map(sessions::resolve_workspace).transpose()?;
    let workspace = match (explicit, resume.as_deref()) {
        (Some(workspace), _) => workspace,
        (None, Some(id)) if !id.is_empty() => {
            PathBuf::from(sessions::transcript(&store, id)?.session.sandbox).canonicalize()?
        }
        (None, _) => std::env::current_dir()?.canonicalize()?,
    };
    if resume.as_deref() == Some("") {
        resume = sessions::recent(&store, &workspace)?
            .into_iter()
            .next()
            .map(|row| row.id);
    }
    println!("eirene · {}\nType /help for commands.", workspace.display());
    if let Some(id) = &resume {
        let saved = sessions::transcript(&store, id)?;
        for message in saved.messages.iter().rev().take(6).rev() {
            if message.role == "user"
                && let Some((command, output)) = crate::user_shell::display_record(&message.content)
            {
                println!("\n$ {command}\n{output}");
            } else if matches!(message.role, "user" | "assistant") {
                println!("\n{}  {}", message.role, message.content);
            }
        }
    }
    let config = crate::config::Config::load()?;
    let mut implementation = None;
    let mut mode = config.mode().unwrap_or("manual").to_owned();
    let mut read_only = false;
    let stdin = io::stdin();
    let mut line = String::new();
    loop {
        line.clear();
        let effort = if let Some(effort) = implementation.take() {
            line.push_str(turn::IMPLEMENT_PLAN);
            effort
        } else {
            print!("\neirene> ");
            io::stdout().flush()?;
            if stdin.read_line(&mut line)? == 0 {
                break;
            }
            None
        };
        let mut pending_id = None;
        let goal_prompt;
        let mut input = line.trim();
        if let Some(args) = crate::goal::args(input) {
            let id = resume
                .clone()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            match crate::goal::command(&workspace, &id, args, false) {
                Ok(result) => {
                    let Some(prompt) = result.prompt else {
                        println!("{}", crate::terminal_text(&result.text));
                        continue;
                    };
                    if resume.is_none() {
                        pending_id = Some(id);
                    }
                    goal_prompt = prompt;
                    input = &goal_prompt;
                }
                Err(error) => {
                    eprintln!("eirene: {error}");
                    continue;
                }
            }
        }
        if let Some(command) = crate::user_shell::command(input) {
            if !command.is_empty() {
                let result = (|| {
                    let session =
                        sessions::PromptSession::open(&store, resume.as_deref(), Some(&workspace))?;
                    let result = crate::user_shell::run(
                        command,
                        &workspace,
                        &crate::cancellation::Cancellation::default(),
                        |_| {},
                    );
                    println!("{}", result.display());
                    match session.save_user_shell(command, &result)? {
                        Some(id) => resume = Some(id),
                        None => pending_shell.push(result.record(command)),
                    }
                    Ok::<(), io::Error>(())
                })();
                if let Err(error) = result {
                    eprintln!("eirene: {error}");
                }
            }
            continue;
        }
        let (command, args) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
        let args = args.trim();
        let result = match command {
            "" => continue,
            "/help" => {
                println!("/connect PROVIDER  /model NAME  /sessions  /clear  /compact  /pwd");
                println!("/update [edge] [check]  /restart  /exit");
                println!("/doctor [--json] [--live-mcp]  Check runtime health");
                println!("/sandbox  Check the sandbox");
                println!(
                    "/artifacts  Use on, off, status, gallery, close, link, open, export, or attach"
                );
                println!("/goal [OBJECTIVE|pause|resume|edit OBJECTIVE|clear]");
                println!("/permissions [read-only|workspace-write]");
                println!("!command  Run a local shell command and keep its output in the session");
                Ok(())
            }
            "/exit" | "/quit" => break,
            "/sandbox" => crate::sandbox::probe(&workspace, !read_only && mode != "plan", false)
                .map(|result| println!("{result}")),
            "/permissions" => {
                match args {
                    "" => {}
                    "read-only" => read_only = true,
                    "workspace-write" => read_only = false,
                    _ => {
                        eprintln!("Use /permissions read-only or /permissions workspace-write");
                        continue;
                    }
                }
                println!(
                    "Sandbox: {}",
                    if read_only {
                        "read-only"
                    } else {
                        "workspace-write"
                    }
                );
                Ok(())
            }
            "/doctor" => crate::diagnostics::slash(&workspace, args).map(|(text, _)| {
                println!("{}", crate::terminal_text(&text));
            }),
            "/pwd" => {
                println!("{}", workspace.display());
                Ok(())
            }
            "/clear" => {
                pending_shell.clear();
                resume = None;
                Ok(())
            }
            "/restart" if args.is_empty() => {
                return update::restart(
                    &workspace,
                    resume.as_deref(),
                    provider.as_deref(),
                    model.as_deref(),
                    reduce_motion,
                );
            }
            "/update" => match update::run(args) {
                Ok(update::Status::Message(message)) => {
                    println!("{message}");
                    Ok(())
                }
                Ok(update::Status::ExitForInstall(message)) => {
                    println!("{message}");
                    break;
                }
                Err(error) => Err(error),
            },
            "/artifacts" => crate::artifacts::action(args, resume.as_deref()).map(|text| {
                println!("{}", crate::terminal_text(&text));
                if crate::config::Config::artifacts_enabled() {
                    println!("{}", crate::artifacts::LABEL);
                }
                if args.is_empty() && crate::artifacts::running() {
                    println!("Close artifacts with /artifacts close");
                }
            }),
            "/sessions" if args.is_empty() => {
                for row in sessions::recent(&store, &workspace)?.iter().take(20) {
                    println!("{}  {}", row.id, row.name);
                }
                Ok(())
            }
            "/sessions" => sessions::transcript(&store, args).map(|row| {
                println!("Resumed {}", row.session.name);
                pending_shell.clear();
                resume = Some(row.session.id);
            }),
            "/connect" if args.is_empty() => {
                let config = crate::config::Config::load()?;
                for row in config.providers(None, false) {
                    println!("{}  {}", row.provider, row.name);
                }
                println!(
                    "Use /connect PROVIDER or configure a provider in {}",
                    sessions::data_dir()?.join("config.json").display()
                );
                Ok(())
            }
            "/connect" => (|| {
                let protocol = providers::Protocol::parse(args.trim_end_matches('!'))
                    .ok_or_else(|| io::Error::other("unknown provider"))?;
                if protocol == providers::Protocol::ChatGptPlan {
                    use crate::providers::chatgpt::auth::{self as chatgpt_auth, AccountAction};
                    let (choices, selected) = chatgpt_auth::account_choices()?;
                    let action = if args.ends_with('!') || choices.len() == 1 {
                        AccountAction::New
                    } else {
                        let Some(action) = choose(&stdin, "ChatGPT account", choices, selected)?
                        else {
                            return Ok(());
                        };
                        action
                    };
                    let cancel = crate::cancellation::Cancellation::default();
                    let previous = match action {
                        AccountAction::Logout(id) => {
                            let confirmed = chatgpt_auth::logout(&id, &cancel)?;
                            if provider.as_deref().and_then(providers::Protocol::parse)
                                == Some(protocol)
                            {
                                provider = Some("ollama-local".into());
                                model = None;
                            }
                            println!("signed out of ChatGPT");
                            if !confirmed {
                                println!(
                                    "remote sign-out was not confirmed; disconnect eirene in ChatGPT Settings"
                                );
                            }
                            return crate::config::Config::disconnect_chatgpt();
                        }
                        AccountAction::New => Some(None),
                        AccountAction::Reauthenticate(id) => Some(Some(id)),
                        AccountAction::Select(id) => {
                            (!chatgpt_auth::select(&id, &cancel)?).then_some(Some(id))
                        }
                    };
                    if let Some(previous) = previous {
                        chatgpt_auth::login(previous.as_deref(), &cancel, |url| {
                            println!("Open this URL in your browser to connect ChatGPT:\n{url}");
                            let _ = crate::browser::open(&url);
                            Ok(())
                        })?;
                    }
                }
                if protocol == providers::Protocol::Copilot {
                    use crate::providers::copilot::{self, AccountAction};
                    let action = if args.ends_with('!') {
                        AccountAction::SignIn
                    } else {
                        let choices = copilot::account_choices(copilot::active_login(None)?);
                        let Some(action) = choose(&stdin, "GitHub Copilot account", choices, 0)?
                        else {
                            return Ok(());
                        };
                        action
                    };
                    if !action.run()? {
                        if provider.as_deref().and_then(providers::Protocol::parse)
                            == Some(protocol)
                        {
                            provider = Some("ollama-local".into());
                            model = None;
                        }
                        println!("signed out of the active GitHub Copilot account");
                        return Ok(());
                    }
                }
                provider = Some(protocol.key().into());
                model = None;
                Ok(())
            })(),
            "/model" if !args.is_empty() => (|| {
                let config = crate::config::Config::load()?;
                let session_provider = match (provider.as_deref(), resume.as_deref()) {
                    (None, Some(id)) => {
                        sessions::PromptSession::open(&store, Some(id), Some(&workspace))?.provider
                    }
                    _ => None,
                };
                let chosen = provider
                    .as_deref()
                    .or(session_provider.as_deref())
                    .or_else(|| config.setting("provider").as_str())
                    .and_then(providers::Protocol::parse);
                if let Some(protocol) = chosen {
                    let connection = config.connection(Some(protocol.key()))?;
                    let options = providers::reasoning::load(
                        protocol,
                        connection.base_url,
                        connection.api_key.as_deref(),
                        args,
                        None,
                        None,
                    )?;
                    if options.len() < 2 {
                        model = Some(args.to_owned());
                        return Ok(());
                    }
                    let saved = config.reasoning_effort(protocol, args);
                    let selected = options
                        .iter()
                        .position(|option| Some(option.key.as_str()) == saved)
                        .unwrap_or(0);
                    let options = options
                        .into_iter()
                        .map(|option| {
                            let label = if option.hint.is_empty() {
                                option.label
                            } else {
                                format!("{}  {}", option.label, option.hint)
                            };
                            (label, option.key)
                        })
                        .collect();
                    let Some(effort) = choose(
                        &stdin,
                        &format!("reasoning level for {args}"),
                        options,
                        selected,
                    )?
                    else {
                        return Ok(());
                    };
                    crate::config::Config::save_provider_model(
                        Some(protocol.key()),
                        args,
                        &crate::config::ConnectionDraft {
                            reasoning_effort: Some(effort),
                            ..Default::default()
                        },
                    )?;
                }
                model = Some(args.to_owned());
                Ok(())
            })(),
            "/model" => {
                println!(
                    "{}",
                    model
                        .as_deref()
                        .unwrap_or("using the session or configured model")
                );
                Ok(())
            }
            "/compact" => {
                let prepare = turn::Turn::prepare(turn::Request {
                    directory: &store,
                    resume: resume.as_deref(),
                    pending_id: None,
                    workspace: Some(&workspace),
                    provider: provider.as_deref(),
                    model: model.clone(),
                    timeout: Some(300),
                    max_tokens: None,
                });
                prepare
                    .and_then(|turn| turn.compact(&crate::cancellation::Cancellation::default()))
                    .map(|summary| println!("{summary}"))
            }
            command if command.starts_with('/') => {
                Err(io::Error::other("unknown command; type /help"))
            }
            _ => (|| {
                let mut turn = turn::Turn::prepare(turn::Request {
                    directory: &store,
                    resume: resume.as_deref(),
                    pending_id: pending_id.as_deref(),
                    workspace: Some(&workspace),
                    provider: provider.as_deref(),
                    model: model.clone(),
                    timeout: Some(3600),
                    max_tokens: None,
                })?;
                turn.reasoning_effort = effort;
                let protocol = crate::providers::Protocol::parse(turn.provider()).unwrap();
                let plan_model = turn.model.clone();
                turn.include_shell_history(&pending_shell)?;
                let id = turn.session_id().to_owned();
                let mut answer = String::new();
                let approve = |approval: turn::Approval| {
                    let title = if approval.reason.is_empty() {
                        approval.title
                    } else {
                        format!(
                            "{}\n{}",
                            approval.title,
                            crate::terminal_text(&approval.reason)
                        )
                    };
                    choose(
                        &stdin,
                        &title,
                        approval
                            .choices
                            .into_iter()
                            .map(|(key, label)| (label, key))
                            .collect(),
                        1,
                    )
                };
                let ask = |question: &str, choices: Vec<String>, _: bool| {
                    let mut rows: Vec<_> = choices
                        .into_iter()
                        .enumerate()
                        .map(|(index, text)| {
                            let mut label = crate::terminal_text(&text);
                            if index == 0 {
                                label.push(' ');
                                label.push_str(crate::questions::RECOMMENDED);
                            }
                            (label, Some(text))
                        })
                        .collect();
                    rows.push(("Write my own answer".into(), None));
                    match choose(&stdin, &crate::terminal_text(question), rows, 0)? {
                        Some(None) => {
                            print!("Your answer: ");
                            io::stdout().flush()?;
                            let mut answer = String::new();
                            stdin.read_line(&mut answer)?;
                            Ok((!answer.trim().is_empty()).then(|| answer.trim().to_owned()))
                        }
                        other => Ok(other.flatten()),
                    }
                };
                println!("Preparing request…");
                let completed = turn.execute(
                    input,
                    None,
                    &mut answer,
                    None,
                    turn::ToolUi {
                        meter: None,
                        artifacts: true,
                        mode: &mode,
                        options: turn::RunOptions {
                            sandbox_read_only: read_only,
                            ..Default::default()
                        },
                        full_access: false,
                        files: &[],
                        ask: (mode == "plan").then_some(&ask as providers::AskUser<'_>),
                        approve: Some(&approve),
                        activity: &|event| {
                            if event["activity"] == "artifact" {
                                println!(
                                    "\n⧉ {}",
                                    crate::terminal_text(
                                        event["artifact"]["title"].as_str().unwrap_or_default()
                                    )
                                );
                            }
                        },
                    },
                    |chunk| {
                        print!("{}", crate::terminal_text(chunk));
                        io::stdout().flush()
                    },
                )?;
                println!();
                pending_shell.clear();
                resume = Some(id);
                if mode == "plan"
                    && !completed.usage.truncated
                    && crate::questions::plan_ready(&answer)
                    && choose(
                        &stdin,
                        "Implement this plan?",
                        vec![
                            ("Yes, implement in Auto mode".into(), true),
                            ("No, stay in Plan mode".into(), false),
                        ],
                        1,
                    )? == Some(true)
                {
                    let config = crate::config::Config::load()?;
                    let connection = config.connection(Some(protocol.key()))?;
                    let options = crate::providers::reasoning::load(
                        protocol,
                        connection.base_url,
                        connection.api_key.as_deref(),
                        &plan_model,
                        None,
                        None,
                    )?;
                    let saved = config.reasoning_effort(protocol, &plan_model);
                    let selected = options
                        .iter()
                        .position(|o| Some(o.key.as_str()) == saved)
                        .unwrap_or_default();
                    let mut levels: Vec<_> = options
                        .into_iter()
                        .map(|o| (o.label, Some(o.key)))
                        .collect();
                    if levels.is_empty() {
                        levels.push(("Use current model setting".into(), None));
                    }
                    if let Some(level) = choose(
                        &stdin,
                        "Reasoning level for implementation",
                        levels,
                        selected,
                    )? {
                        mode = "auto".into();
                        implementation = Some(level);
                    }
                }
                Ok(())
            })(),
        };
        if let Err(error) = result {
            eprintln!("eirene: {error}");
        }
    }
    let Some(id) = resume else {
        return Ok(());
    };
    if sessions::has_conversation(&store, &id)? {
        sessions::write_resume_hint(&store, io::stdout(), &id)
    } else {
        Ok(())
    }
}

fn choose<T>(
    stdin: &io::Stdin,
    title: &str,
    choices: Vec<(String, T)>,
    selected: usize,
) -> io::Result<Option<T>> {
    println!("{title}");
    for (index, (label, _)) in choices.iter().enumerate() {
        println!("  {}. {label}", index + 1);
    }
    print!("Choose an option [{}]: ", selected + 1);
    io::stdout().flush()?;
    let mut answer = String::new();
    if stdin.read_line(&mut answer)? == 0 || answer.trim().eq_ignore_ascii_case("cancel") {
        return Ok(None);
    }
    let index = if answer.trim().is_empty() {
        selected
    } else {
        answer
            .trim()
            .parse::<usize>()
            .ok()
            .and_then(|index| index.checked_sub(1))
            .filter(|&index| index < choices.len())
            .ok_or_else(|| io::Error::other("Invalid choice"))?
    };
    Ok(choices.into_iter().nth(index).map(|(_, choice)| choice))
}
