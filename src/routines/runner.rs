use super::*;
use std::ffi::OsString;
use std::time::Instant;

pub(super) fn start(task: &Task) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut child = Command::new(std::env::current_exe()?)
        .arg("--routine-home")
        .arg(home()?)
        .arg("--task")
        .arg(&task.id)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

pub fn task_cli(args: &[OsString]) -> Option<io::Result<u8>> {
    let mut args = args.iter().peekable();
    let mut task = None;
    let mut root = None;
    let mut json_output = false;
    let mut scheduled = false;
    let mut attempt = None;
    let mut unexpected = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            // These may appear as the value of another option, including -p.
            Some(
                "-p" | "--prompt" | "--choice" | "--command-input" | "--model" | "--provider"
                | "--timeout" | "--max-tokens" | "-C" | "--directory",
            ) => {
                unexpected = Some(arg);
                args.next();
            }
            Some("--task") => task = Some(args.next().and_then(|arg| arg.to_str())),
            Some(arg) if arg.starts_with("--task=") => task = Some(Some(&arg[7..])),
            Some("--routine-home") => root = args.next().map(PathBuf::from),
            // Compatibility with registrations created by the previous Rust CLI.
            Some("--routine-python" | "--routine-source") => {
                args.next();
            }
            Some("--scheduled") => scheduled = true,
            Some("--json") => json_output = true,
            Some("--routine-attempt") => attempt = args.next().map(PathBuf::from),
            _ => unexpected = Some(arg),
        }
    }
    let id = task?;
    let result = (|| -> io::Result<u8> {
        if let Some(arg) = unexpected {
            return Err(error(format!("unexpected task argument {arg:?}")));
        }
        let id = id
            .filter(|id| name_is_safe(id))
            .ok_or_else(|| error("--task requires a valid routine ID"))?;
        if let Some(root) = root {
            if !root.is_absolute() {
                return Err(error("--routine-home requires an absolute path"));
            }
            // Entry point runs before any threads are created.
            unsafe {
                std::env::set_var("EIRENE_HOME", root);
            }
        }
        if let Some(cwd) = attempt {
            let task: Task = serde_json::from_reader(io::stdin().lock())?;
            if task.id != id {
                return Err(error("attempt does not match the routine"));
            }
            let result = execute_attempt(&task, &cwd);
            crate::write_json(&mut io::stdout().lock(), &result)?;
            return Ok(0);
        }
        let (task, _activity) = {
            let _lock = edit_lock()?;
            let task = tasks()?
                .into_iter()
                .find(|task| task.id == id)
                .ok_or_else(|| error(format!("no task '{id}'")))?;
            let active = activity(&task, true)?;
            (task, active)
        };
        let Some(result) = run(&task, scheduled)? else {
            return Ok(0);
        };
        if json_output {
            crate::write_json(&mut io::stdout().lock(), &result)?;
        } else {
            let output = result["output"].as_str().unwrap_or_default();
            if !output.is_empty() {
                println!("{}", crate::terminal_text(output));
            }
            if let Some(reason) = result["reason"].as_str() {
                eprintln!("eirene: {}", crate::terminal_text(reason));
            }
            for error in result["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                eprintln!("eirene: {}", crate::terminal_text(error));
            }
        }
        Ok(if result["ok"] == true || result["status"] == "skipped" {
            0
        } else {
            1
        })
    })();
    Some(match result {
        Err(err) if json_output => {
            let mut report = failed(err);
            report["task_id"] = json!(id);
            report["exit_code"] = json!(1);
            crate::write_json(&mut io::stdout().lock(), &report).map(|()| 1)
        }
        result => result,
    })
}

fn skipped(task: &Task, reason: &str) -> Value {
    json!({"task_id": task.id, "input": task.prompt, "status": "skipped", "reason": reason, "exit_code": 0})
}

fn failed(err: impl std::fmt::Display) -> Value {
    json!({"ok": false, "status": "failed", "errors": [err.to_string()]})
}

fn run(task: &Task, scheduled: bool) -> io::Result<Option<Value>> {
    if !task.enabled {
        return Ok(Some(skipped(task, "routine is disabled")));
    }
    let _lock = if task.allow_overlap {
        None
    } else {
        match RunLock::acquire(task)? {
            Some(lock) => Some(lock),
            None => {
                if !scheduled {
                    record(
                        task,
                        "skipped",
                        json!({"reason": "previous run still active"}),
                    )?;
                }
                return Ok(Some(skipped(task, "previous run still active")));
            }
        }
    };
    if scheduled && !interval_due(task)? {
        return Ok(None);
    }

    let started = now();
    let elapsed = Instant::now();
    let run = format!(
        "{:016}-{}",
        (started * 1000.0) as u64,
        uuid::Uuid::new_v4().simple()
    );
    record(
        task,
        "started",
        json!({"run": run, "name": task.name, "cwd": task.cwd}),
    )?;
    let workspace = if task.workspace == "worktree" {
        clone_workspace(task, &run).map(|(cwd, copy, base)| (cwd, Some((copy, base))))
    } else {
        crate::sessions::resolve_workspace(task.cwd.clone()).map(|cwd| (cwd, None))
    };
    let mut attempts = 0;
    let mut kept = None;
    let mut result = match workspace {
        Ok((cwd, copy)) => {
            let mut result;
            loop {
                attempts += 1;
                result = attempt(task, &cwd).unwrap_or_else(failed);
                if result["ok"] == true || attempts > task.retries {
                    break;
                }
                record(
                    task,
                    "retry",
                    json!({"run": run, "attempt": attempts, "exit_code": 1}),
                )?;
                std::thread::sleep(Duration::from_secs(task.retry_delay.into()));
            }
            if let Some((path, base)) = copy {
                let unchanged = git(&path, &["status", "--porcelain", "--untracked-files=all"])
                    .is_ok_and(|status| status.is_empty())
                    && git(&path, &["rev-parse", "HEAD"]).is_ok_and(|head| head == base);
                if !unchanged || fs::remove_dir_all(&path).is_err() {
                    kept = Some(path);
                }
            }
            result
        }
        Err(error) => failed(error),
    };
    let code = if result["ok"] == true { 0 } else { 1 };
    let seconds = elapsed.elapsed().as_secs_f64();
    result["task_id"] = json!(task.id);
    result["input"] = json!(task.prompt);
    result["run"] = json!(run);
    result["worktree"] = json!(kept);
    result["started"] = json!(started);
    result["seconds"] = json!(seconds);
    result["attempts"] = json!(attempts);
    result["exit_code"] = json!(code);
    let summary = result["output"]
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(240)
        .collect::<String>();
    let output_saved = save_output(task, &run, &result);
    record(
        task,
        "finished",
        json!({
            "run": run, "exit_code": code, "ok": code == 0, "seconds": seconds,
            "attempts": attempts, "status": result["status"], "summary": summary,
            "errors": result["errors"], "session": result["session"], "worktree": kept,
        }),
    )?;
    output_saved?;
    Ok(Some(result))
}

fn interval_due(task: &Task) -> io::Result<bool> {
    if task.schedule.kind != "interval" {
        return Ok(true);
    }
    let _lock = edit_lock()?;
    let dir = home()?.join("task-scripts");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.stamp", task.unit()));
    let last = match fs::read_to_string(&path) {
        Ok(text) => text.trim().parse::<f64>().unwrap_or(task.created),
        Err(err) if err.kind() == io::ErrorKind::NotFound => task.created,
        Err(err) => return Err(err),
    };
    let now = now();
    if now >= last && now - last < f64::from(task.schedule.minutes * 60 - 30) {
        return Ok(false);
    }
    crate::storage::replace(&path, now.to_string().as_bytes(), || Ok(()))?;
    Ok(true)
}

fn attempt(task: &Task, cwd: &Path) -> io::Result<Value> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--routine-home")
        .arg(home()?)
        .arg("--task")
        .arg(&task.id)
        .arg("--routine-attempt")
        .arg(cwd)
        .current_dir(cwd)
        .envs(&task.env);
    use std::io::{Seek, SeekFrom};
    let path = home()?.join(format!(".routine-attempt-{}", uuid::Uuid::new_v4()));
    let mut snapshot = crate::storage::private_file()
        .create_new(true)
        .open(&path)?;
    fs::remove_file(path)?;
    serde_json::to_writer(&mut snapshot, task)?;
    snapshot.seek(SeekFrom::Start(0))?;
    let stdout = scheduler::checked_with_input(
        &mut command,
        Duration::from_secs(task.timeout.into()) + Duration::from_secs(3),
        std::process::Stdio::from(snapshot),
    )?;
    Ok(serde_json::from_str(&stdout)?)
}

fn execute_attempt(task: &Task, cwd: &Path) -> Value {
    let result = (|| -> io::Result<Value> {
        let cwd = cwd.canonicalize()?;
        let turn = crate::turn::Turn::prepare(crate::turn::Request {
            directory: &home()?.join("sessions"),
            resume: None,
            pending_id: None,
            workspace: Some(&cwd),
            provider: Some(task.provider.as_str()).filter(|s| !s.is_empty()),
            model: Some(task.model.clone()).filter(|s| !s.is_empty()),
            timeout: Some(task.timeout),
            max_tokens: None,
        })?;
        let mut report =
            json!({"session": turn.session_id(), "provider": turn.provider(), "model": turn.model});
        let deadline = Instant::now() + Duration::from_secs(task.timeout.into());
        let session = turn.session_id().to_owned();
        let network = !crate::config::Config::load()?.isolate_network();
        // The dispatcher below checks every tool, including native calls,
        // against this run's session before invoking it.
        let tools =
            native_tools::Tools::with_deadline(task, &cwd, deadline, network).reviewed(&session);
        let mcp = std::cell::RefCell::new(extensions::Mcp::open(task, &cwd, deadline)?);
        let mut specs = tools.specs();
        let agent_task = Task {
            provider: turn.provider().into(),
            model: turn.model.clone(),
            ..task.clone()
        };
        if task.tools.iter().any(|group| group == "agents") {
            specs.push(super::delegation::live_spec());
        }
        specs.extend(mcp.borrow().specs.iter().cloned());
        let skills = extensions::Skills::new(task.skills.as_deref(), false)?;
        skills.declare(&mut specs);
        let mut output = String::new();
        let result = turn.execute_routine(
            &task.prompt,
            &specs,
            &|name, params| {
                use super::permissions::{Decision, check};
                if !matches!(
                    check(&cwd, task, &session, name, params)?,
                    Decision::Default | Decision::Allow
                ) {
                    return Err(error(
                        "User permission required or denied for unattended tool",
                    ));
                }
                if name == "load_skill" {
                    return Ok(skills.load(params));
                }
                if name == "manage_agent" {
                    return Ok(
                        match super::delegation::live_call(
                            &cwd,
                            &session,
                            &agent_task,
                            params,
                            deadline,
                            None,
                        ) {
                            Ok(output) => crate::providers::ToolResult {
                                output,
                                error: false,
                                image: None,
                            },
                            Err(err) => crate::providers::ToolResult {
                                output: err.to_string(),
                                error: true,
                                image: None,
                            },
                        },
                    );
                }
                Ok(mcp
                    .borrow_mut()
                    .call(name, params, deadline)
                    .unwrap_or_else(|| tools.call(name, params)))
            },
            &skills.prompt,
            &mut output,
        );
        super::delegation::stop_live(&cwd, &session);
        crate::process_menu::stop_all()?;
        #[cfg(unix)]
        crate::sandbox::runtime::release(&cwd, &session);
        match result {
            Ok(usage) => {
                report["ok"] = json!(true);
                report["status"] = json!("completed");
                report
                    .as_object_mut()
                    .unwrap()
                    .append(crate::sessions::counters(&usage).as_object_mut().unwrap());
            }
            Err(err) => {
                report["ok"] = json!(false);
                report["status"] = json!("failed");
                report["errors"] = json!([err.to_string()]);
            }
        }
        if let Some((index, _)) = output.char_indices().nth(200_000) {
            output.truncate(index);
            output.push_str("\n… output truncated");
        }
        report["output"] = json!(output);
        Ok(report)
    })();
    result.unwrap_or_else(failed)
}

fn save_output(task: &Task, run: &str, value: &Value) -> io::Result<()> {
    let _lock = edit_lock()?;
    let dir = outputs(task)?;
    fs::create_dir_all(&dir)?;
    crate::storage::replace(
        &dir.join(format!("{run}.json")),
        &serde_json::to_vec(value)?,
        || Ok(()),
    )?;
    let mut files = fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .collect::<Vec<_>>();
    files.sort_by_key(|entry| entry.metadata().and_then(|meta| meta.modified()).ok());
    let excess = files.len().saturating_sub(50);
    for file in files.into_iter().take(excess) {
        remove_file(&file.path())?;
    }
    Ok(())
}
