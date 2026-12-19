use super::{
    Config, Plugin, extension_map, install_bundle, plugins, toggle, trust_plugin, trusted,
    valid_name,
};
use crate::marketplace;
use serde_json::{Value, json};
use std::{ffi::OsString, fs, io, path::Path, process::ExitCode};

const HELP: &str = "Usage: eirene plugin|plugins [command]

Manage Eirene plugins

Commands:
  init|new <name>             Create a plugin in the Eirene plugins directory
  install|i <plugin>          Install name[@marketplace] or a local directory
  list [--available --json]   List installed plugins
  details <plugin>            Show installed components
  enable <plugin>             Trust and enable scripts and connectors
  disable [plugin] [--all]    Disable one or all plugins
  update <plugin>             Refresh from the original source
  uninstall|remove <plugin>   Uninstall a plugin
  validate <path> [--strict]  Check a plugin or marketplace manifest
  marketplace                 Manage marketplaces
  help [command]              Show command help

Use --json for machine-readable output. Installation requires a separate enable.";
const MARKET: &str = "Usage: eirene plugin marketplace [command]

  add <source>      Add a local directory, Git URL or owner/repository
  list              List configured marketplaces
  remove|rm <name>  Remove a marketplace
  update [name]     Refresh one or all marketplaces

Use --json for machine-readable output.";

pub fn dispatch(args: &[OsString]) -> ExitCode {
    let json = args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--json");
    let args = args
        .iter()
        .map(|a| {
            a.to_str()
                .ok_or_else(|| io::Error::other("expected UTF-8 arguments"))
        })
        .collect::<io::Result<Vec<_>>>();
    match args.and_then(|a| run(&a, json)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if json {
                println!(
                    "{}",
                    json!({"outcome":"error","success":false,"message":e.to_string()})
                );
            } else {
                eprintln!("eirene plugin: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(mut args: &[&str], json: bool) -> io::Result<()> {
    let market = args.first() == Some(&"marketplace");
    if market {
        args = &args[1..];
    }
    let help = args.first() == Some(&"help");
    if help {
        args = &args[1..];
    }
    let usage = if market { MARKET } else { HELP };
    let Some((&cmd, rest)) = args.split_first() else {
        if help {
            println!("{usage}");
            return Ok(());
        }
        return Err(io::Error::other(usage));
    };
    if matches!(cmd, "--help" | "-h") {
        println!("{usage}");
        return Ok(());
    }
    let cmd = match (market, cmd) {
        (true, "rm") => "remove",
        (false, "remove") => "uninstall",
        (false, "new") => "init",
        (false, "i") => "install",
        _ => cmd,
    };
    let syntax = match (market, cmd) {
        (true, "add") => "<source> [--scope user]",
        (true, "remove") => "<name>",
        (true, "update") => "[name]",
        (true, "list") => "",
        (false, "list") => "[--available]",
        (false, "install") => "<plugin> [--marketplace <source>] [-s, --scope user]",
        (false, "disable") => "[plugin] [-a, --all] [-s, --scope user]",
        (false, "enable" | "update" | "uninstall") => "<plugin> [-s, --scope user]",
        (false, "init") => {
            "<name> [--description <text>] [--author <name>] [--author-email <email>]"
        }
        (false, "details") => "<plugin>",
        (false, "validate") => "<path> [--strict]",
        (false, "marketplace") if help => {
            println!("{MARKET}");
            return Ok(());
        }
        _ => {
            return Err(io::Error::other(format!(
                "unknown command '{cmd}'\n{usage}"
            )));
        }
    };
    if help
        || rest
            .iter()
            .take_while(|a| **a != "--")
            .any(|a| matches!(*a, "--help" | "-h"))
    {
        println!(
            "Usage: eirene plugin {}{cmd} {syntax} [--json]",
            if market { "marketplace " } else { "" }
        );
        return Ok(());
    }
    let mut target = None;
    let mut all = false;
    let mut available = false;
    let mut strict = false;
    let mut manifest = json!({"version":"0.1.0"});
    let mut source = None;
    let mut options = true;
    let mut iter = rest.iter().copied();
    while let Some(a) = iter.next() {
        if options && a.starts_with('-') {
            let (key, value) = a.split_once('=').map_or((a, None), |(k, v)| (k, Some(v)));
            let mut parameter = || {
                value
                    .or_else(|| iter.next())
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| io::Error::other(format!("{key} requires a value")))
            };
            match key {
                "--" if value.is_none() => options = false,
                "--json" if value.is_none() => (),
                "--scope" | "-s"
                    if matches!(
                        (market, cmd),
                        (true, "add")
                            | (
                                false,
                                "install" | "disable" | "enable" | "update" | "uninstall"
                            )
                    ) =>
                {
                    if parameter()? != "user" {
                        return Err(io::Error::other("Eirene supports only user scope"));
                    }
                }
                "--description" if cmd == "init" => manifest["description"] = json!(parameter()?),
                "--author" if cmd == "init" => manifest["author"]["name"] = json!(parameter()?),
                "--author-email" if cmd == "init" => {
                    manifest["author"]["email"] = json!(parameter()?)
                }
                "--marketplace" if cmd == "install" => source = Some(parameter()?),
                "--available" if !market && cmd == "list" && value.is_none() => available = true,
                "--strict" if cmd == "validate" && value.is_none() => strict = true,
                "--all" | "-a" if cmd == "disable" && value.is_none() => all = true,
                _ => return Err(io::Error::other(format!("unknown option '{a}'"))),
            }
        } else if a.is_empty() || target.replace(a).is_some() {
            return Err(io::Error::other("expected one nonempty argument"));
        }
    }
    if (cmd == "list" || all) && target.is_some()
        || target.is_none() && !(cmd == "list" || all || market && cmd == "update")
    {
        return Err(io::Error::other(format!("expected {cmd} {syntax}")));
    }
    let target = target.unwrap_or_default();
    if market {
        if cmd == "list" {
            if json {
                println!("{:#}", marketplace::list_json()?)
            } else {
                println!("{}", marketplace::list()?)
            }
            return Ok(());
        }
        let (name, message) = if cmd == "add" {
            let (name, count) = marketplace::add(target)?;
            let message = format!("added marketplace {name} · {count} plugins");
            (name, message)
        } else {
            (target.to_owned(), marketplace::manage(cmd, target)?)
        };
        report(
            json,
            json!({"command":format!("marketplace-{cmd}"),"marketplace":name,"message":message}),
        );
        return Ok(());
    }
    if cmd == "init" {
        if !valid_name(target) {
            return Err(io::Error::other("invalid plugin name"));
        }
        if plugins()?.contains_key(target) {
            return Err(io::Error::other("plugin already installed"));
        }
        manifest["name"] = json!(target);
        let dir = crate::sessions::data_dir()?.join("plugins");
        fs::create_dir_all(&dir)?;
        let root = dir.join(target);
        fs::create_dir(&root)?;
        let result = (|| -> io::Result<()> {
            toggle("plugin_trust", target, false)?;
            fs::create_dir(root.join(".claude-plugin"))?;
            fs::write(
                root.join(".claude-plugin/plugin.json"),
                serde_json::to_vec_pretty(&manifest)?,
            )
        })();
        if let Err(e) = result {
            let _ = fs::remove_dir_all(&root);
            return Err(e);
        }
        report(
            json,
            json!({"command":"init","path":root,"message":format!("Created plugin at {}",root.display())}),
        );
        return Ok(());
    }
    if cmd == "validate" {
        return validate(Path::new(target), strict, json);
    }
    if cmd == "list" {
        return list(json, available);
    }
    if all {
        let installed = plugins()?;
        Config::edit_extensions(|ext| {
            let switches = extension_map(ext, "plugins")?;
            for name in installed.keys() {
                switches.insert(name.clone(), json!(false));
            }
            Ok(())
        })?;
        report(
            json,
            json!({"command":"disable","message":"Disabled all plugins"}),
        );
        return Ok(());
    }
    let mut selected = target.to_owned();
    if let Some(source) = source {
        if !valid_name(target) {
            return Err(io::Error::other(
                "--marketplace requires a bare plugin name",
            ));
        }
        let market = marketplace::find_or_add(source)?;
        selected = format!("{target}@{market}");
    }
    let name = if cmd == "install" {
        install_bundle(&selected, false, None)?.0
    } else {
        target.split('@').next().unwrap().to_owned()
    };
    let plugin = plugins()?
        .remove(&name)
        .filter(|p| cmd == "install" || target == name || id(&name, p) == target)
        .ok_or_else(|| io::Error::other(format!("plugin '{target}' is not installed")))?;
    let plugin_id = id(&name, &plugin);
    let verb = match cmd {
        "install" => "installed",
        "enable" => {
            trust_plugin(&name, true)?;
            "enabled"
        }
        "disable" => {
            toggle("plugins", &name, false)?;
            "disabled"
        }
        "uninstall" => {
            toggle("plugin_trust", &name, false)?;
            fs::remove_dir_all(&plugin.root)?;
            "uninstalled"
        }
        "update" => {
            let source = plugin.manifest["install_source"]
                .as_str()
                .ok_or_else(|| io::Error::other("no saved install source"))?;
            if install_bundle(source, false, Some(&name))?.1 {
                "updated"
            } else {
                "checked"
            }
        }
        "details" => {
            if json {
                println!("{:#}", plugin.manifest)
            } else {
                println!(
                    "{plugin_id}\n{}\n{:#}",
                    plugin.root.display(),
                    plugin.manifest
                )
            }
            return Ok(());
        }
        _ => unreachable!(),
    };
    let mut message = format!("Successfully {verb} plugin: {target} (scope: user)");
    if matches!(verb, "installed" | "updated") {
        message.push_str(&format!(
            ". Run eirene plugin enable {name} to trust and activate it."
        ))
    }
    report(
        json,
        json!({"command":cmd,"plugin":target,"pluginId":plugin_id,"scope":"user","message":message}),
    );
    Ok(())
}

fn id<'a>(name: &'a str, p: &'a Plugin) -> &'a str {
    p.manifest["install_source"]
        .as_str()
        .filter(|s| {
            s.split_once('@')
                .is_some_and(|(n, m)| n == name && valid_name(m))
        })
        .unwrap_or(name)
}

fn report(json: bool, mut result: Value) {
    result["outcome"] = json!("ok");
    if json {
        println!("{result}")
    } else {
        println!("{}", result["message"].as_str().unwrap())
    }
}

fn list(json: bool, available: bool) -> io::Result<()> {
    if available && !json {
        return Err(io::Error::other("--available requires --json"));
    }
    let config = Config::load()?;
    let mut rows = Vec::new();
    for (name, p) in plugins()? {
        let id = id(&name, &p);
        let version = p.manifest["version"].as_str().unwrap_or("unknown");
        let enabled = trusted(&config, &name);
        if !json {
            println!(
                "{id}  {version}  {}",
                if enabled {
                    "enabled"
                } else if config.extension("plugin_trust")[&name] == true {
                    "disabled"
                } else {
                    "untrusted"
                }
            )
        }
        rows.push(json!({"id":id,"version":version,"scope":"user","enabled":enabled,"installPath":p.root}));
    }
    if available {
        let available = marketplace::entries()?
            .into_iter()
            .filter(|(id, _)| !rows.iter().any(|r| r["id"] == *id))
            .map(|(id, description)| json!({"pluginId":id,"description":description}))
            .collect::<Vec<_>>();
        println!("{:#}", json!({"installed":rows,"available":available}));
    } else if json {
        println!("{:#}", Value::Array(rows))
    } else if rows.is_empty() {
        println!("No plugins installed.")
    }
    Ok(())
}

fn validate(path: &Path, strict: bool, json: bool) -> io::Result<()> {
    let path = path.canonicalize()?;
    let file = if path.is_dir() {
        [
            ".claude-plugin/marketplace.json",
            ".agents/plugins/marketplace.json",
            ".codex-plugin/marketplace.json",
            ".github/plugin/marketplace.json",
            "marketplace.json",
            ".eirene-plugin.json",
            "plugin.json",
            ".claude-plugin/plugin.json",
            ".codex-plugin/plugin.json",
        ]
        .into_iter()
        .map(|f| path.join(f))
        .find(|p| p.is_file())
        .ok_or_else(|| io::Error::other("no manifest found"))?
    } else {
        path.clone()
    };
    let manifest: Value = serde_json::from_slice(&fs::read(&file)?)?;
    let market = file.ends_with("marketplace.json");
    let mut warnings = Vec::new();
    if !manifest["name"].as_str().is_some_and(valid_name) {
        return Err(io::Error::other("invalid manifest name"));
    }
    if market {
        let entries = manifest["plugins"]
            .as_array()
            .ok_or_else(|| io::Error::other("missing plugins array"))?;
        let mut names = std::collections::HashSet::new();
        for entry in entries {
            if !entry["name"]
                .as_str()
                .is_some_and(|n| valid_name(n) && names.insert(n))
                || entry["source"].is_null()
            {
                return Err(io::Error::other("invalid or duplicate marketplace entry"));
            }
        }
        if !manifest["owner"]["name"].is_string() {
            warnings.push("missing owner.name")
        }
    } else {
        if !manifest["version"].is_string() {
            warnings.push("missing version")
        }
        if !manifest["description"].is_string() {
            warnings.push("missing description")
        }
    }
    if strict && !warnings.is_empty() {
        return Err(io::Error::other(warnings.join(", ")));
    }
    if json {
        println!(
            "{:#}",
            json!({"success":true,"strict":strict,"target":path,"manifest":{"file":file,"type":if market{"marketplace"}else{"plugin"},"errors":[],"warnings":warnings}})
        )
    } else {
        for warning in warnings {
            println!("Warning: {warning}")
        }
        println!("Valid manifest: {}", file.display())
    }
    Ok(())
}
