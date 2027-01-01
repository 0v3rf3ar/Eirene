use crate::providers::{DeepSeekEffort, Protocol};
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
    pub profile: Option<CustomProfile>,
    pub key: Option<String>,
    pub base_url: Option<String>,
    pub reasoning_effort: Option<String>,
}

pub enum CustomProfile {
    New,
    Saved(String, Value),
}

impl ConnectionDraft {
    pub fn entry<'a>(&'a self, config: &'a Config, protocol: Protocol) -> &'a Value {
        match &self.profile {
            Some(CustomProfile::New) => &Value::Null,
            Some(CustomProfile::Saved(_, entry)) => entry,
            None => &config.setting("providers")[protocol.key()],
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum ServerSetup {
    Remote,
    Artifacts,
}

impl ServerSetup {
    fn section(self) -> &'static str {
        match self {
            Self::Remote => "remote_control",
            Self::Artifacts => "artifact_server",
        }
    }

    pub fn settings(self, config: &Config) -> &Value {
        &config.data[self.section()]
    }

    pub fn save(self, changes: Value) -> io::Result<()> {
        Config::update(|config| {
            let root = object(&mut config.data, "root")?;
            let section = object(
                root.entry(self.section()).or_insert(Value::Null),
                self.section(),
            )?;
            for (key, value) in changes.as_object().expect("server settings object") {
                section.insert(key.clone(), value.clone());
            }
            Ok(())
        })
    }
}

pub(crate) static COMMAND_PROFILE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

impl Config {
    pub fn artifact_server(&self) -> &Value {
        &self.data["artifact_server"]
    }
    pub fn remote_tls(&self) -> &Value {
        &self.data["remote_control"]
    }

    pub fn artifacts_enabled() -> bool {
        Self::load().is_ok_and(|c| c.data["interface"]["artifacts"] == true)
    }

    pub fn save_voice(enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "interface", "voice")? = json!(enabled);
            Ok(())
        })
    }

    pub fn save_artifacts(enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "interface", "artifacts")? = json!(enabled);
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

    pub fn saved_profiles(&self, protocol: Protocol) -> Option<&serde_json::Map<String, Value>> {
        self.setting("custom_profiles")[protocol.key()].as_object()
    }

    // Keep the selected profile in providers so all existing request paths,
    // including resumed sessions and CLI commands, read the same settings.
    fn activate_profile(&mut self, protocol: Protocol, profile: &CustomProfile) -> io::Result<()> {
        let key = protocol.key();
        let previous = self.setting("providers")[key].clone();
        let profiles = object(
            section_setting(&mut self.data, "connection", "custom_profiles")?,
            "custom profiles",
        )?;
        let saved = object(profiles.entry(key).or_insert(Value::Null), key)?;
        let next = match profile {
            CustomProfile::New => json!({}),
            CustomProfile::Saved(id, entry) => {
                if saved.get(id) != Some(entry) {
                    return Err(io::Error::other(
                        "Saved connection changed. Open /connect again.",
                    ));
                }
                saved.remove(id).unwrap()
            }
        };
        if text(&previous["base_url"]).is_some() {
            saved.insert(uuid::Uuid::new_v4().to_string(), previous);
        }
        object(
            section_setting(&mut self.data, "connection", "providers")?,
            "providers",
        )?
        .insert(key.into(), next);
        Ok(())
    }

    pub fn save_provider_model(
        provider: Option<&str>,
        model: &str,
        draft: &ConnectionDraft,
    ) -> io::Result<()> {
        Self::update(|config| {
            let protocol = config.connection_with_draft(provider, draft)?.protocol;
            if let Some(profile) = &draft.profile {
                config.activate_profile(protocol, profile)?;
            }
            let provider = protocol.key();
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
                if provider == Protocol::DeepSeek.key() {
                    DeepSeekEffort::parse(effort)?;
                } else if !crate::providers::reasoning::valid(protocol, effort) {
                    return Err(io::Error::other("invalid reasoning level"));
                }
                if effort == "default" && provider != Protocol::Ollama.key() {
                    if let Some(saved) = entry
                        .get_mut("reasoning_efforts")
                        .and_then(Value::as_object_mut)
                    {
                        saved.remove(model);
                    }
                    return Ok(());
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
            let model = connection.model.map(str::to_owned);
            let per_model = model
                .as_deref()
                .and_then(|id| config.reasoning_effort(protocol, id));
            if per_model.is_some_and(|level| !matches!(level, "off" | "on" | "default")) {
                return Err(io::Error::other(
                    "choose this model's reasoning level with /model",
                ));
            }
            let state = wanted.unwrap_or(match per_model {
                Some("off") => true,
                Some("on") => false,
                _ => !connection.think.unwrap_or(true),
            });
            let override_active = per_model.is_some();
            let providers = object(
                section_setting(&mut config.data, "connection", "providers")?,
                "providers",
            )?;
            let entry = object(
                providers.entry(protocol.key()).or_insert(Value::Null),
                protocol.key(),
            )?;
            if override_active && let Some(model) = model {
                entry
                    .get_mut("reasoning_efforts")
                    .ok_or_else(|| io::Error::other("missing reasoning settings"))?[model] =
                    json!(if state { "on" } else { "off" });
            } else {
                entry.insert("think".into(), json!(state));
            }
            selected = Some((protocol, state));
            Ok(())
        })?;
        Ok(selected.expect("successful config edit selected a provider"))
    }

    pub fn has_saved_key(&self, provider: Protocol) -> bool {
        text(&self.setting("providers")[provider.key()]["api_key"]).is_some()
    }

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

    pub fn search_api_configured(&self) -> bool {
        crate::search_api::Provider::ALL
            .into_iter()
            .any(|p| self.search_configured(p))
    }

    pub fn search_configured(&self, provider: crate::search_api::Provider) -> bool {
        let search = self.search_api(provider);
        search["provider"] == provider.id()
            || search["api_key"].is_string()
            || search["api_key_ref"] == "keyring"
    }

    pub fn search_available(&self, provider: crate::search_api::Provider) -> bool {
        let search = self.search_api(provider);
        provider.env_key().is_some()
            || text(&search["api_key"]).is_some()
            || search["api_key_ref"] == "keyring"
    }

    pub fn search_tool_available(&self) -> bool {
        crate::search_api::Provider::ALL
            .into_iter()
            .any(|p| self.search_available(p))
    }

    pub fn search_api(&self, provider: crate::search_api::Provider) -> &Value {
        let search = self.extension("search_api");
        if search["providers"].is_object() {
            &search["providers"][provider.id()]
        } else if search["provider"].as_str().unwrap_or("tavily") == provider.id() {
            search
        } else {
            &Value::Null
        }
    }

    pub fn save_search_api(
        provider: crate::search_api::Provider,
        key: Option<&str>,
    ) -> Result<(), bool> {
        use crate::search_api::Provider;

        let mut restore_failed = false;
        Self::update_with_save(|config, save| {
            let old_keyring = config.search_api(provider)["api_key_ref"] == "keyring";
            let use_keyring = key.is_some()
                && config
                    .setting("credential_store")
                    .as_str()
                    .is_some_and(|store| store.eq_ignore_ascii_case("keyring"));
            let old_key = if old_keyring && use_keyring {
                provider.credential("get", None)?
            } else {
                None
            };
            let mut entries = serde_json::Map::new();
            for other in Provider::ALL {
                if other != provider && config.search_configured(other) {
                    let mut entry = config.search_api(other).clone();
                    entry["provider"] = json!(other.id());
                    entries.insert(other.id().into(), entry);
                }
            }
            if let Some(key) = key {
                let entry = if use_keyring {
                    json!({"provider": provider.id(), "api_key_ref": "keyring"})
                } else {
                    json!({"provider": provider.id(), "api_key": key})
                };
                entries.insert(provider.id().into(), entry);
            }
            object(&mut config.data, "root")?.remove("search_api");
            // Keep the original on-disk format for single-provider installations.
            *section_setting(&mut config.data, "extensions", "search_api")? = match entries.len() {
                0 => json!({}),
                1 => entries.into_iter().next().unwrap().1,
                _ => json!({"providers": entries}),
            };
            let result = if use_keyring {
                provider.credential("set", key).and_then(|_| save(config))
            } else {
                save(config)
            };
            if result.is_err() && use_keyring {
                restore_failed = match old_key.as_deref() {
                    Some(key) => provider.credential("set", Some(key)),
                    None => provider.credential("delete", None),
                }
                .is_err();
            }
            result?;
            if old_keyring && !use_keyring {
                let _ = provider.credential("delete", None);
            }
            Ok(())
        })
        .map_err(|_| restore_failed)
    }

    pub(crate) fn setting(&self, key: &str) -> &Value {
        self.data.get(key).unwrap_or(&self.data["connection"][key])
    }

    #[cfg(windows)]
    pub(crate) fn set_native(enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            config.data["sandbox_profile"] = json!(if enabled { "developer" } else { "strict" });
            config.data["windows_native_consent"] = if enabled {
                json!("current-user-v1")
            } else {
                Value::Null
            };
            Ok(())
        })
    }

    pub fn strict(&self) -> bool {
        let configured = self.setting("sandbox_profile");
        if cfg!(windows)
            && (configured != "developer"
                || self.data["windows_native_consent"] != "current-user-v1")
        {
            return true;
        }
        if !configured.is_null() && configured != "developer" {
            return true;
        }
        match COMMAND_PROFILE
            .get()
            .copied()
            .or_else(|| configured.as_str())
        {
            Some("developer") => false,
            Some(_) => true,
            None => !cfg!(target_os = "linux") && self.offline_setting() != false,
        }
    }

    fn offline_setting(&self) -> &Value {
        self.data
            .get("isolate_network")
            .unwrap_or(&self.data["agent"]["isolate_network"])
    }

    pub fn isolate_network(&self) -> bool {
        let offline = self.offline_setting();
        self.strict() || (!offline.is_null() && offline != false)
    }

    pub(crate) fn extension(&self, name: &str) -> &Value {
        self.data
            .get(name)
            .unwrap_or(&self.data["extensions"][name])
    }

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

    pub fn save_fast_mode(enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "agent", "fast_mode")? = json!(enabled);
            Ok(())
        })
    }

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

    pub fn save_theme(theme: &str) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "interface", "theme")? = json!(theme);
            Ok(())
        })
    }

    pub fn data_editor(&self) -> Option<&str> {
        text(
            self.data
                .get("editor")
                .unwrap_or(&self.data["interface"]["editor"]),
        )
    }

    pub fn notifications(&self) -> bool {
        self.data
            .get("notifications")
            .unwrap_or(&self.data["interface"]["notifications"])
            .as_bool()
            .unwrap_or(false)
    }

    pub fn save_after_turn(key: &str, enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "interface", key)? = json!(enabled);
            Ok(())
        })
    }

    pub fn save_notifications(enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "interface", "notifications")? = json!(enabled);
            Ok(())
        })
    }

    pub fn companion_enabled(&self) -> bool {
        self.data["version"].as_u64().unwrap_or(1) >= 5 && self.interface_flag("companion", false)
    }

    pub fn save_companion(enabled: bool) -> io::Result<()> {
        Self::update(|config| {
            *section_setting(&mut config.data, "interface", "companion")? = json!(enabled);
            if config.data["version"].as_u64().unwrap_or(1) < 5 {
                config.data["version"] = json!(5);
            }
            Ok(())
        })
    }

    pub fn mouse_mode(&self) -> &str {
        text(
            self.data
                .get("mouse")
                .unwrap_or(&self.data["interface"]["mouse"]),
        )
        .unwrap_or("auto")
    }

    pub fn interface_flag(&self, key: &str, default: bool) -> bool {
        self.data
            .get(key)
            .unwrap_or(&self.data["interface"][key])
            .as_bool()
            .unwrap_or(default)
    }

    pub fn reduce_motion(&self) -> bool {
        std::env::var_os("EIRENE_REDUCE_MOTION").is_some_and(|value| !value.is_empty())
            || self
                .data
                .get("reduce_motion")
                .unwrap_or(&self.data["interface"]["reduce_motion"])
                .as_bool()
                .unwrap_or(false)
    }

    pub fn theme(&self) -> Option<&str> {
        text(
            self.data
                .get("theme")
                .unwrap_or(&self.data["interface"]["theme"]),
        )
    }

    pub fn compaction_policy(&self) -> (bool, Option<u32>) {
        let context = &self.data["context"];
        let auto = self
            .data
            .get("auto_compact")
            .unwrap_or(&context["auto_compact"])
            .as_bool()
            .unwrap_or(true);
        let at = positive_tokens(
            self.data
                .get("context_warning")
                .unwrap_or(&context["compact_at"]),
        );
        (auto, at)
    }

    pub fn reply_tokens(&self) -> Option<u32> {
        let value = self
            .data
            .get("max_tokens")
            .or_else(|| self.data.get("reply_tokens"))
            .unwrap_or(&self.data["agent"]["reply_tokens"]);
        value.as_u64().map(|n| n.clamp(512, 393_216) as u32)
    }

    fn price(&self, model: &str) -> Option<&serde_json::Map<String, Value>> {
        let prices = self
            .data
            .get("model_costs")
            .or_else(|| self.data.get("costs"))
            .unwrap_or(&self.data["context"]["costs"]);
        prices[model].as_object()
    }

    pub fn model_rates(&self, model: &str) -> Option<(f64, f64, f64)> {
        let price = self.price(model)?;
        let input = rate(price.get("input_per_million")?)?;
        let output = rate(price.get("output_per_million")?)?;
        let cached = price
            .get("cached_input_per_million")
            .map_or(Some(input), rate)?;
        Some((input, output, cached))
    }

    pub fn model_cost(
        &self,
        model: &str,
        input: u64,
        output: u64,
        cached: Option<u64>,
        written: u64,
    ) -> Option<f64> {
        let price = self.price(model)?;
        let cached = cached
            .or_else(|| {
                (!price.contains_key("cached_input_per_million") || input == 0).then_some(0)
            })?
            .min(input);
        let written = written.min(input - cached);
        let cost = |tokens: u64, key: &str| {
            if tokens == 0 {
                return Some(0.0);
            }
            rate(price.get(key)?).map(|value| value * tokens as f64)
        };
        let cached_key = if price.contains_key("cached_input_per_million") {
            "cached_input_per_million"
        } else {
            "input_per_million"
        };
        let charge = (cost(input - cached - written, "input_per_million")?
            + cost(written, "cache_write_per_million")?
            + cost(cached, cached_key)?
            + cost(output, "output_per_million")?)
            / 1_000_000.0;
        charge.is_finite().then_some(charge)
    }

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
            profile: None,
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
                "unsupported provider {provider:?}; use --list-providers to see support status"
            ))
        })?;
        let entry = draft.entry(self, protocol);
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
        let profile_key = draft.key.as_deref().or_else(|| text(&entry["api_key"]));
        let api_key = match environment {
            _ if matches!(protocol, Protocol::CustomOpenAi | Protocol::CustomAnthropic)
                && profile_key.is_some() =>
            {
                profile_key.filter(|key| !key.is_empty()).map(str::to_owned)
            }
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
    ("zai", "Z.ai (GLM)"),
    ("zai-coding", "Z.ai (GLM Coding Plan)"),
    ("minimax", "MiniMax"),
    ("alibaba", "Alibaba Cloud (Qwen)"),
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
        .filter(|rate| rate.is_finite() && *rate >= 0.0)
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
    use super::{Config, ConnectionDraft, CustomProfile, Protocol};
    use serde_json::json;

    #[test]
    fn network_respects_profile_and_legacy_offline_preferences() {
        for (data, offline) in [
            (json!({}), !cfg!(target_os = "linux")),
            (json!({"sandbox_profile":"developer"}), cfg!(windows)),
            (
                json!({"sandbox_profile":"developer","windows_native_consent":"current-user-v1"}),
                false,
            ),
            (
                json!({"sandbox_profile":"developer","windows_native_consent":"current-user-v1","isolate_network":true}),
                true,
            ),
            (
                json!({"sandbox_profile":"strict","isolate_network":false}),
                true,
            ),
            (
                json!({"sandbox_profile":"developer","agent":{"isolate_network":true}}),
                true,
            ),
            (
                json!({"sandbox_profile":"developer","isolate_network":true}),
                true,
            ),
            (json!({"sandbox_profile":"unknown"}), true),
        ] {
            assert_eq!(Config { data }.isolate_network(), offline);
        }
    }

    #[test]
    fn custom_profiles_keep_credentials_and_model_settings_together() {
        let mut cfg = Config::default();
        for protocol in [Protocol::CustomOpenAi, Protocol::CustomAnthropic] {
            let key = protocol.key();
            for n in 0..128 {
                let draft = ConnectionDraft {
                    profile: Some(CustomProfile::New),
                    base_url: Some(format!("https://example.test/{n}")),
                    key: Some(format!("{key}-{n}")),
                    ..Default::default()
                };
                let conn = cfg.connection_with_draft(Some(key), &draft).unwrap();
                assert_eq!(conn.api_key, draft.key);
                cfg.activate_profile(protocol, draft.profile.as_ref().unwrap())
                    .unwrap();
                cfg.data["connection"]["providers"][key] = json!({
                    "api_key": draft.key, "base_url": draft.base_url, "model": "alias",
                    "reasoning_efforts": {"alias": format!("level-{n}")}
                });
            }
        }
        for protocol in [Protocol::CustomOpenAi, Protocol::CustomAnthropic] {
            let key = protocol.key();
            let saved = cfg.saved_profiles(protocol).unwrap();
            assert_eq!(saved.len(), 127);
            let (id, entry) = saved
                .iter()
                .find(|(_, e)| e["base_url"] == "https://example.test/0")
                .unwrap();
            let draft = ConnectionDraft {
                profile: Some(CustomProfile::Saved(id.clone(), entry.clone())),
                ..Default::default()
            };
            let preview = cfg.connection_with_draft(Some(key), &draft).unwrap();
            assert_eq!(preview.api_key, Some(format!("{key}-0")));
            assert_eq!(
                cfg.connection(Some(key)).unwrap().api_key,
                Some(format!("{key}-127"))
            );
            cfg.activate_profile(protocol, draft.profile.as_ref().unwrap())
                .unwrap();
            assert_eq!(
                cfg.connection(Some(key)).unwrap().api_key,
                Some(format!("{key}-0"))
            );
            assert_eq!(cfg.reasoning_effort(protocol, "alias"), Some("level-0"));
            assert_eq!(cfg.saved_profiles(protocol).unwrap().len(), 127);
            assert!(
                cfg.activate_profile(protocol, draft.profile.as_ref().unwrap())
                    .is_err()
            );
        }
    }

    #[test]
    fn price_only_known_disjoint_token_classes() {
        let config = Config {
            data: serde_json::json!({"context":{"costs":{
                "split":{"input_per_million":2,"output_per_million":10,"cached_input_per_million":0.2,"cache_write_per_million":3},
                "flat":{"input_per_million":1,"output_per_million":2},
                "missing":{"cached_input_per_million":1},
                "negative":{"input_per_million":-1},
                "free":{"input_per_million":0,"output_per_million":0}
            }}}),
        };
        assert_eq!(
            config.model_cost("split", 100, 5, Some(50), 20),
            Some(0.00018)
        );
        assert_eq!(config.model_cost("flat", 100, 5, None, 0), Some(0.00011));
        assert_eq!(config.model_cost("free", 100, 5, None, 0), Some(0.0));
        assert_eq!(config.model_cost("split", 100, 5, None, 0), None);
        assert_eq!(config.model_cost("missing", 100, 5, Some(50), 0), None);
        assert_eq!(config.model_cost("flat", 100, 5, Some(50), 10), None);
        assert_eq!(config.model_cost("negative", 100, 0, None, 0), None);
    }

    #[test]
    fn override_context_policy_without_changing_provider_limits() {
        let config = Config {
            data: serde_json::json!({"context":{"compact_at":12345,"auto_compact":false,"window_limits":{"model":80000}},
            "providers":{"provider":{"window_limits":{"model":90000}}}}),
        };
        assert_eq!(config.compaction_policy(), (false, Some(12345)));
        assert_eq!(config.context_window("provider", "model"), Some(90000));
        assert_eq!(config.context_window("other", "model"), Some(80000));
    }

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
