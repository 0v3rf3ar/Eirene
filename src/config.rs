use crate::ollama::{DeepSeekEffort, Protocol};
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::Path;

#[derive(Default)]
pub struct Config {
    data: Value,
}

#[derive(Default)]
pub struct ConnectionDraft {
    pub key: Option<String>,
    pub base_url: Option<String>,
    pub reasoning_effort: Option<String>,
}

impl Config {
    #[cfg(unix)]
    pub fn remote_tls(&self) -> &Value {
        &self.data["remote_control"]
    }

    #[cfg(unix)]
    pub fn save_remote_address(
        mode: &str,
        domain: Option<&str>,
        proxy_port: Option<u16>,
        service_port: Option<u16>,
    ) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "remote_control", "mode")? = json!(mode);
            *section_setting(&mut config.data, "remote_control", "domain")? = json!(domain);
            *section_setting(&mut config.data, "remote_control", "proxy_port")? = json!(proxy_port);
            if let Some(port) = service_port {
                *section_setting(&mut config.data, "remote_control", "port")? = json!(port);
            }
            Ok(())
        })
    }

    #[cfg(unix)]
    pub fn save_remote_port(port: Option<u16>) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "remote_control", "port")? = json!(port);
            Ok(())
        })
    }

    #[cfg(unix)]
    pub fn save_remote_path(path: Option<&str>) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "remote_control", "path")? = json!(path);
            Ok(())
        })
    }

    pub fn load() -> io::Result<Self> {
        let path = crate::sessions::data_dir()?.join("config.json");
        Self::decode(read_optional(&path)?.as_deref())
    }

    fn decode(raw: Option<&[u8]>) -> io::Result<Self> {
        let Some(raw) = raw else {
            return Ok(Self::default());
        };
        let mut data: Value = serde_json::from_slice(raw)
            .map_err(|error| io::Error::other(format!("cannot read config: {error}")))?;
        if !data.is_object() {
            return Err(io::Error::other("config must contain a JSON object"));
        }
        let selected = data
            .get("provider")
            .unwrap_or(&data["connection"]["provider"]);
        if matches!(
            selected.as_str(),
            Some("opencode" | "opencode-zen" | "opencode-oauth")
        ) {
            *section_setting(&mut data, "connection", "provider")? = Value::Null;
            *section_setting(&mut data, "connection", "model")? = Value::Null;
        }
        Ok(Self { data })
    }

    #[cfg(unix)]
    pub fn editor_file(default_editor: Option<&str>) -> io::Result<std::path::PathBuf> {
        let path = crate::sessions::data_dir()?.join("config.json");
        if let Some(editor) = default_editor {
            Self::update(|config| {
                if config.data_editor().is_none() {
                    *section_setting(&mut config.data, "interface", "editor")? = json!(editor);
                }
                Ok(())
            })?;
        }
        Ok(path)
    }

    pub fn save_provider_model(
        provider: Option<&str>,
        model: &str,
        draft: &ConnectionDraft,
    ) -> io::Result<()> {
        Self::update(|config| {
            let provider = config
                .connection_with_draft(provider, draft)?
                .protocol
                .key();
            let data = &mut config.data;
            for (key, value) in [("provider", provider), ("model", model)] {
                *section_setting(data, "connection", key)? = json!(value);
            }
            let providers = object(
                section_setting(data, "connection", "providers")?,
                "providers",
            )?;
            let entry = object(providers.entry(provider).or_insert(Value::Null), provider)?;
            entry.insert("model".into(), json!(model));
            if let Some(key) = &draft.key {
                entry.remove("api_key_ref");
                entry.insert("api_key".into(), json!(key));
            }
            if let Some(base_url) = &draft.base_url {
                entry.insert("base_url".into(), json!(base_url));
            }
            if let Some(effort) = &draft.reasoning_effort {
                if provider == Protocol::ChatGptPlan.key() {
                    if effort != "default" && !crate::ollama::is_chatgpt_reasoning_effort(effort) {
                        return Err(io::Error::other("invalid ChatGPT reasoning level"));
                    }
                } else {
                    DeepSeekEffort::parse(effort)?;
                }
                let efforts = object(
                    entry.entry("reasoning_efforts").or_insert(Value::Null),
                    "reasoning efforts",
                )?;
                efforts.insert(model.into(), json!(effort));
            }
            Ok(())
        })
    }

    #[cfg(unix)]
    pub fn save_thinking(
        provider: Option<&str>,
        wanted: Option<bool>,
    ) -> io::Result<(Protocol, bool)> {
        let mut selected = None;
        Self::update(|config| {
            let connection = config.connection(provider)?;
            let protocol = connection.protocol;
            if !protocol.supports_local_thinking() {
                return Err(io::Error::other("only available with local Ollama"));
            }
            let state = wanted.unwrap_or(!connection.think.unwrap_or(true));
            let providers = object(
                section_setting(&mut config.data, "connection", "providers")?,
                "providers",
            )?;
            let entry = object(
                providers.entry(protocol.key()).or_insert(Value::Null),
                protocol.key(),
            )?;
            entry.insert("think".into(), json!(state));
            selected = Some((protocol, state));
            Ok(())
        })?;
        Ok(selected.expect("successful config edit selected a provider"))
    }

    #[cfg(unix)]
    pub fn has_saved_key(&self, provider: Protocol) -> bool {
        text(&self.setting("providers")[provider.key()]["api_key"]).is_some()
    }

    #[cfg(unix)]
    pub fn forget_provider(provider: Protocol) -> io::Result<()> {
        Self::update(|config| {
            let active =
                text(config.setting("provider")).and_then(Protocol::parse) == Some(provider);
            let data = &mut config.data;
            let providers = object(
                section_setting(data, "connection", "providers")?,
                "providers",
            )?;
            providers.remove(provider.key());
            if active {
                *section_setting(data, "connection", "provider")? = Value::Null;
                *section_setting(data, "connection", "model")? = Value::Null;
            }
            Ok(())
        })
    }

    pub fn set_copilot_login(login: Option<&str>) -> io::Result<()> {
        Self::update(|config| {
            let active = text(config.setting("provider")).and_then(Protocol::parse)
                == Some(Protocol::Copilot);
            let providers = object(
                section_setting(&mut config.data, "connection", "providers")?,
                "providers",
            )?;
            let entry = object(providers.entry("copilot").or_insert(Value::Null), "copilot")?;
            if let Some(login) = login {
                entry.insert("login".into(), json!(login));
            } else {
                entry.remove("login");
                if active {
                    *section_setting(&mut config.data, "connection", "provider")? = Value::Null;
                    *section_setting(&mut config.data, "connection", "model")? = Value::Null;
                }
            }
            Ok(())
        })
    }

    pub fn disconnect_chatgpt() -> io::Result<()> {
        Self::update_with_save(|config, save| {
            if text(config.setting("provider")).and_then(Protocol::parse)
                != Some(Protocol::ChatGptPlan)
            {
                return Ok(());
            }
            *section_setting(&mut config.data, "connection", "provider")? = Value::Null;
            *section_setting(&mut config.data, "connection", "model")? = Value::Null;
            save(config)
        })
    }

    #[cfg(unix)]
    pub fn trusts(&self, workspace: &Path) -> bool {
        let trusted = self
            .data
            .get("trusted_workspaces")
            .unwrap_or(&self.data["agent"]["trusted_workspaces"]);
        workspace.to_str().is_some_and(|path| {
            trusted
                .as_array()
                .is_some_and(|entries| entries.iter().any(|entry| entry.as_str() == Some(path)))
        })
    }

    #[cfg(unix)]
    pub fn trust(workspace: &Path) -> io::Result<()> {
        let path = workspace
            .to_str()
            .ok_or_else(|| io::Error::other("workspace path must be UTF-8"))?;
        Self::update(|config| {
            let trusted = section_setting(&mut config.data, "agent", "trusted_workspaces")?;
            if !trusted.is_array() {
                *trusted = json!([]);
            }
            let entries = trusted
                .as_array_mut()
                .expect("trusted workspaces is an array");
            if !entries.iter().any(|entry| entry.as_str() == Some(path)) {
                entries.push(json!(path));
            }
            Ok(())
        })
    }

    fn update(edit: impl FnOnce(&mut Self) -> io::Result<()>) -> io::Result<()> {
        Self::update_with_save(|config, save| {
            edit(config)?;
            save(config)
        })
    }

    fn update_with_save(
        edit: impl FnOnce(&mut Self, &dyn Fn(&Self) -> io::Result<()>) -> io::Result<()>,
    ) -> io::Result<()> {
        let home = crate::sessions::data_dir()?;
        fs::create_dir_all(&home)?;
        let path = home.join("config.json");
        let lock = crate::storage::private_file()
            .create(true)
            .open(home.join("config.lock"))?;
        lock.try_lock()
            .map_err(|error| io::Error::other(format!("could not lock config: {error}")))?;
        let previous = read_optional(&path)?;
        let mut config = Self::decode(previous.as_deref())?;
        if config.data.is_null() {
            config.data = json!({"version": 6});
        }
        edit(&mut config, &|config| {
            let mut bytes = serde_json::to_vec_pretty(&config.data)?;
            bytes.push(b'\n');
            crate::storage::replace(&path, &bytes, || {
                if read_optional(&path)? != previous {
                    return Err(io::Error::other("config changed while saving"));
                }
                Ok(())
            })
        })
    }

    #[cfg(unix)]
    pub fn search_api_configured(&self) -> bool {
        self.search_api()["provider"].as_str() == Some("tavily")
    }

    #[cfg(unix)]
    fn search_api(&self) -> &Value {
        self.data
            .get("search_api")
            .unwrap_or(&self.data["extensions"]["search_api"])
    }

    #[cfg(unix)]
    pub fn save_search_api(key: Option<&str>) -> Result<(), bool> {
        use crate::search_api::credential;

        let mut restore_failed = false;
        Self::update_with_save(|config, save| {
            let old_keyring = config.search_api()["api_key_ref"].as_str() == Some("keyring");
            let use_keyring = key.is_some()
                && config
                    .setting("credential_store")
                    .as_str()
                    .is_some_and(|store| store.eq_ignore_ascii_case("keyring"));
            let old_key = if old_keyring && use_keyring {
                credential("get", None)?
            } else {
                None
            };
            object(&mut config.data, "root")?.remove("search_api");
            *section_setting(&mut config.data, "extensions", "search_api")? = match key {
                Some(_) if use_keyring => json!({"provider": "tavily", "api_key_ref": "keyring"}),
                Some(key) => json!({"provider": "tavily", "api_key": key}),
                None => json!({}),
            };
            let result = if use_keyring {
                credential("set", key).and_then(|_| save(config))
            } else {
                save(config)
            };
            if result.is_err() && use_keyring {
                restore_failed = match old_key.as_deref() {
                    Some(key) => credential("set", Some(key)),
                    None => credential("delete", None),
                }
                .is_err();
            }
            result?;
            if old_keyring && !use_keyring {
                let _ = credential("delete", None);
            }
            Ok(())
        })
        .map_err(|_| restore_failed)
    }

    pub(crate) fn setting(&self, key: &str) -> &Value {
        self.data.get(key).unwrap_or(&self.data["connection"][key])
    }

    pub fn isolate_network(&self) -> bool {
        self.data
            .get("isolate_network")
            .unwrap_or(&self.data["agent"]["isolate_network"])
            != false
    }

    #[cfg(unix)]
    pub(crate) fn extension(&self, name: &str) -> &Value {
        self.data
            .get(name)
            .unwrap_or(&self.data["extensions"][name])
    }

    #[cfg(unix)]
    pub(crate) fn edit_extensions(
        edit: impl FnOnce(&mut serde_json::Map<String, Value>) -> io::Result<()>,
    ) -> io::Result<()> {
        Self::update(|config| {
            let root = object(&mut config.data, "root")?;
            let keys = [
                "skills",
                "plugins",
                "plugin_trust",
                "mcp_servers",
                "mcp_enabled",
            ];
            let legacy = keys
                .into_iter()
                .filter_map(|key| root.remove(key).map(|value| (key, value)))
                .collect::<Vec<_>>();
            let extensions = object(
                root.entry("extensions").or_insert(Value::Null),
                "extensions",
            )?;
            for (key, value) in legacy {
                extensions.insert(key.into(), value);
            }
            edit(extensions)
        })
    }

    #[cfg(unix)]
    pub fn attachment_limit(&self) -> usize {
        self.data
            .get("max_attachment_bytes")
            .unwrap_or(&self.data["agent"]["max_attachment_bytes"])
            .as_u64()
            .unwrap_or(20_000_000)
            .clamp(1, 1_000_000_000) as usize
    }

    pub fn mode(&self) -> Option<&str> {
        text(self.data.get("mode").unwrap_or(&self.data["agent"]["mode"]))
    }

    pub fn fast_mode(&self) -> bool {
        self.data
            .get("fast_mode")
            .unwrap_or(&self.data["agent"]["fast_mode"])
            .as_bool()
            .unwrap_or(false)
    }

    #[cfg(unix)]
    pub fn save_fast_mode(enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "agent", "fast_mode")? = json!(enabled);
            Ok(())
        })
    }

    #[cfg(unix)]
    pub fn save_mode(mode: &str) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "agent", "mode")? = json!(mode);
            Ok(())
        })
    }

    pub fn providers(&self, selected: Option<&str>, configured_only: bool) -> Vec<ProviderRow<'_>> {
        let active = selected.or_else(|| text(self.setting("provider")));
        let active = active.map(|key| match Protocol::parse(key) {
            Some(protocol) => protocol.key(),
            None => key,
        });
        let entries = self.setting("providers");
        PROVIDERS
            .iter()
            .filter_map(|&(provider, name)| {
                let entry = entries.get(provider);
                let configured = entry.is_some();
                if configured_only && !configured {
                    return None;
                }
                Some(ProviderRow {
                    provider,
                    name,
                    active: active == Some(provider),
                    configured,
                    model: entry.and_then(|value| text(&value["model"])),
                    supported: Protocol::parse(provider).is_some(),
                })
            })
            .collect()
    }

    #[cfg(unix)]
    pub fn save_theme(theme: &str) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "interface", "theme")? = json!(theme);
            Ok(())
        })
    }

    #[cfg(unix)]
    #[cfg(unix)]
    pub fn data_editor(&self) -> Option<&str> {
        text(
            self.data
                .get("editor")
                .unwrap_or(&self.data["interface"]["editor"]),
        )
    }

    #[cfg(unix)]
    pub fn notifications(&self) -> bool {
        self.data
            .get("notifications")
            .unwrap_or(&self.data["interface"]["notifications"])
            .as_bool()
            .unwrap_or(false)
    }

    #[cfg(unix)]
    pub fn save_after_turn(key: &str, enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "interface", key)? = json!(enabled);
            Ok(())
        })
    }

    #[cfg(unix)]
    pub fn save_notifications(enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "interface", "notifications")? = json!(enabled);
            Ok(())
        })
    }

    #[cfg(unix)]
    pub fn companion_enabled(&self) -> bool {
        self.data["version"].as_u64().unwrap_or(1) >= 5 && self.interface_flag("companion", false)
    }

    #[cfg(unix)]
    pub fn save_companion(enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "interface", "companion")? = json!(enabled);
            if config.data["version"].as_u64().unwrap_or(1) < 5 {
                config.data["version"] = json!(5);
            }
            Ok(())
        })
    }

    #[cfg(unix)]
    pub fn mouse_mode(&self) -> &str {
        text(
            self.data
                .get("mouse")
                .unwrap_or(&self.data["interface"]["mouse"]),
        )
        .unwrap_or("auto")
    }

    #[cfg(unix)]
    pub fn interface_flag(&self, key: &str, default: bool) -> bool {
        self.data
            .get(key)
            .unwrap_or(&self.data["interface"][key])
            .as_bool()
            .unwrap_or(default)
    }

    #[cfg(unix)]
    pub fn reduce_motion(&self) -> bool {
        std::env::var_os("EIRENE_REDUCE_MOTION").is_some_and(|value| !value.is_empty())
            || self
                .data
                .get("reduce_motion")
                .unwrap_or(&self.data["interface"]["reduce_motion"])
                .as_bool()
                .unwrap_or(false)
    }

    #[cfg(unix)]
    pub fn theme(&self) -> Option<&str> {
        text(
            self.data
                .get("theme")
                .unwrap_or(&self.data["interface"]["theme"]),
        )
    }

    pub fn reply_tokens(&self) -> Option<u32> {
        let value = self
            .data
            .get("max_tokens")
            .or_else(|| self.data.get("reply_tokens"))
            .unwrap_or(&self.data["agent"]["reply_tokens"]);
        value.as_u64().map(|n| n.clamp(512, 393_216) as u32)
    }

    pub fn model_cost(&self, model: &str, input: u64, output: u64, cached: u64) -> Option<f64> {
        let prices = self
            .data
            .get("model_costs")
            .or_else(|| self.data.get("costs"))
            .unwrap_or(&self.data["context"]["costs"]);
        let price = prices[model].as_object()?;
        let input_rate = price.get("input_per_million").map_or(Some(0.0), rate)?;
        let output_rate = price.get("output_per_million").map_or(Some(0.0), rate)?;
        let cached_rate = price
            .get("cached_input_per_million")
            .map_or(Some(input_rate), rate)?;
        let cached = cached.min(input);
        let cost = ((input - cached) as f64 * input_rate
            + cached as f64 * cached_rate
            + output as f64 * output_rate)
            / 1_000_000.0;
        cost.is_finite().then_some(cost)
    }

    #[cfg(unix)]
    pub fn ollama_context(&self, model: &str) -> Option<u32> {
        self.context_window("ollama-local", model)
    }

    pub fn context_window(&self, provider: &str, model: &str) -> Option<u32> {
        let entry = &self.setting("providers")[provider];
        let scoped = [&entry["window_limits"], &entry["model_context_limits"]]
            .into_iter()
            .find(|value| value.as_object().is_some_and(|map| !map.is_empty()));
        let shared = self
            .data
            .get("model_context_limits")
            .or_else(|| self.data.get("window_limits"))
            .unwrap_or(&self.data["context"]["window_limits"]);
        scoped
            .and_then(|limits| positive_tokens(&limits[model]))
            .or_else(|| positive_tokens(&shared[model]))
            .or_else(|| positive_tokens(&entry["window"]))
            .or_else(|| positive_tokens(&entry["context_limit"]))
    }

    pub fn reasoning_effort(&self, provider: Protocol, model: &str) -> Option<&str> {
        self.setting("providers")[provider.key()]["reasoning_efforts"][model].as_str()
    }

    pub fn deepseek_effort(&self, model: &str) -> io::Result<Option<DeepSeekEffort>> {
        match self.reasoning_effort(Protocol::DeepSeek, model) {
            Some(value) => DeepSeekEffort::parse(value),
            None => Ok(None),
        }
    }

    pub fn connection(&self, provider: Option<&str>) -> io::Result<Connection<'_>> {
        const EMPTY: ConnectionDraft = ConnectionDraft {
            key: None,
            base_url: None,
            reasoning_effort: None,
        };
        self.connection_with_draft(provider, &EMPTY)
    }

    pub fn connection_with_draft<'a>(
        &'a self,
        provider: Option<&str>,
        draft: &'a ConnectionDraft,
    ) -> io::Result<Connection<'a>> {
        let provider = provider
            .or_else(|| text(self.setting("provider")))
            .unwrap_or("ollama-local");
        let protocol = Protocol::parse(provider).ok_or_else(|| {
            io::Error::other(format!(
                "unsupported provider {provider:?}; use --list-providers to see Rust support"
            ))
        })?;
        let entry = &self.setting("providers")[protocol.key()];
        let variable = protocol.key_variable();
        let environment = match (protocol, std::env::var(variable)) {
            (Protocol::OpenRouter, Ok(key)) if key.is_empty() => {
                std::env::var("OPENROUTER_API_KEY")
            }
            (Protocol::OpenRouter, Err(std::env::VarError::NotPresent)) => {
                std::env::var("OPENROUTER_API_KEY")
            }
            (Protocol::Xai, Ok(key)) if key.is_empty() => std::env::var("XAI_API_KEY"),
            (Protocol::Xai, Err(std::env::VarError::NotPresent)) => std::env::var("XAI_API_KEY"),
            (Protocol::HuggingFace, Ok(key)) if key.is_empty() => std::env::var("HF_TOKEN"),
            (Protocol::HuggingFace, Err(std::env::VarError::NotPresent)) => {
                std::env::var("HF_TOKEN")
            }
            (_, environment) => environment,
        };
        let api_key = match environment {
            Ok(key) if !key.is_empty() => Some(key),
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(io::Error::other(format!("{variable} must be UTF-8")));
            }
            _ if let Some(key) = &draft.key => (!key.is_empty()).then(|| key.clone()),
            _ if entry["api_key_ref"] == "keyring" => crate::credentials::provider(protocol.key())
                .map_err(|error| {
                    io::Error::other(format!(
                        "could not read {} from the OS credential store: {error}",
                        protocol.label()
                    ))
                })?,
            _ => text(&entry["api_key"]).map(str::to_owned),
        };
        if protocol.requires_key() && api_key.is_none() {
            return Err(io::Error::other(format!(
                "{} requires an API key; set {variable}",
                protocol.label()
            )));
        }
        let base_url = draft
            .base_url
            .as_deref()
            .or_else(|| text(&entry["base_url"]));
        if protocol.needs_base_url() && base_url.is_none() {
            return Err(io::Error::other(format!(
                "set a base_url for {}",
                protocol.key()
            )));
        }
        Ok(Connection {
            protocol,
            api_key,
            model: text(&entry["model"]).or_else(|| text(self.setting("model"))),
            base_url,
            think: entry["think"].as_bool(),
        })
    }
}

fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io::Error::other(format!("cannot read config: {error}"))),
    }
}

fn object<'a>(
    value: &'a mut Value,
    key: &str,
) -> io::Result<&'a mut serde_json::Map<String, Value>> {
    if value.is_null() {
        *value = json!({});
    }
    value
        .as_object_mut()
        .ok_or_else(|| io::Error::other(format!("config {key} must be an object")))
}

fn section_setting<'a>(data: &'a mut Value, section: &str, key: &str) -> io::Result<&'a mut Value> {
    let root = object(data, "root")?;
    if root.contains_key(key) {
        return Ok(root.get_mut(key).expect("key is present"));
    }
    let settings = object(root.entry(section).or_insert(Value::Null), section)?;
    Ok(settings.entry(key).or_insert(Value::Null))
}

pub(crate) const PROVIDERS: &[(&str, &str)] = &[
    ("chatgpt-plan", "ChatGPT"),
    ("copilot", "GitHub Copilot"),
    ("chatgpt", "OpenAI (API)"),
    ("xai", "xAI (Grok)"),
    ("anthropic", "Anthropic (Claude)"),
    ("ollama", "Ollama"),
    ("ollama-local", "Ollama"),
    ("gemini", "Google (aistudio)"),
    ("omniroute", "OmniRoute"),
    ("huggingface", "Hugging Face"),
    ("openrouter", "OpenRouter"),
    ("deepseek", "Deepseek (API)"),
    ("kimi", "Kimi (Moonshot)"),
    ("perplexity", "Perplexity"),
    ("custom-openai", "Custom OpenAI-compatible"),
    ("custom-anthropic", "Custom Anthropic-compatible"),
];

#[derive(serde::Serialize)]
pub struct ProviderRow<'a> {
    pub provider: &'static str,
    pub name: &'static str,
    pub configured: bool,
    pub active: bool,
    pub model: Option<&'a str>,
    pub supported: bool,
}

pub struct Connection<'a> {
    pub protocol: Protocol,
    pub api_key: Option<String>,
    pub model: Option<&'a str>,
    pub base_url: Option<&'a str>,
    pub think: Option<bool>,
}

fn rate(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|rate| rate.is_finite())
}

pub fn round_cost(cost: f64) -> f64 {
    let scaled = cost * 1_000_000.0;
    if scaled.is_finite() {
        scaled.round_ties_even() / 1_000_000.0
    } else {
        cost
    }
}

fn positive_tokens(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
}

fn text(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::Config;

    #[test]
    fn local_connection_prefers_flat_overrides_and_provider_model() {
        let cfg = Config {
            data: serde_json::json!({
                "provider": "local-ollama",
                "model": "flat",
                "connection": {
                    "provider": "other",
                    "model": "sectioned",
                    "providers": {"ollama-local": {"model": "scoped", "base_url": "http://localhost:1234"}}
                }
            }),
        };
        let local = cfg.connection(None).unwrap();
        assert_eq!(local.model, Some("scoped"));
        assert_eq!(local.base_url, Some("http://localhost:1234"));
        assert!(cfg.connection(Some("ollama")).is_err());
    }
}
