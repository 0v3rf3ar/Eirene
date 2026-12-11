use crate::LOGO as STARTUP_ART;
use crate::after_turn::{self, Feature};
use crate::aside_markup::CopyText;
use crate::tui_companion::{Companion, Placement};
use crate::tui_effects::{Effect, Snow};
use crate::tui_image_preview::{self, DraftImages, ImagePlacement};
use crate::tui_marquee::{Marquee, Region};
use crate::tui_rain::Thunderstorm;
use crate::tui_snow::{self, FlakePlacement, SnowSprites};
use crate::tui_theme::{self, Palette};
use crate::{
    cancellation::Cancellation,
    composer::{Composer, Draft},
    config, git_diff, ollama, sessions, turn, workspace_path,
};
use crate::{terminal_cells, terminal_paste};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, MouseButton,
    MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::style::{
    Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
};
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{execute, queue};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

fn open_external(target: &std::ffi::OsStr) -> io::Result<()> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    spawn_link_opener(std::process::Command::new(opener).arg(target))
}

fn spawn_link_opener(command: &mut std::process::Command) -> io::Result<()> {
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn open_chat_link(target: &str, workspace: &std::path::Path) -> io::Result<()> {
    if crate::chat_markdown::external_link(target) {
        return open_external(target.as_ref());
    }
    let (path, line, column) = resolve_chat_file(target, workspace)?;
    if let Some(line) = line
        && let Some(editor) = config::Config::load()?.data_editor()
        && let Some(args) = editor_arguments(editor)
        && let Some((program, flags)) = args.split_first()
        && std::path::Path::new(program)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, "code" | "codium" | "code-insiders"))
    {
        return spawn_link_opener(
            std::process::Command::new(program)
                .args(flags)
                .arg("--goto")
                .arg(format!(
                    "{}:{line}:{}",
                    path.display(),
                    column.unwrap_or("1")
                )),
        );
    }
    open_external(path.as_os_str())
}

fn resolve_chat_file<'a>(
    target: &'a str,
    workspace: &std::path::Path,
) -> io::Result<(PathBuf, Option<&'a str>, Option<&'a str>)> {
    use std::{os::unix::ffi::OsStringExt, os::unix::fs::PermissionsExt};
    let invalid = || io::Error::other("unsupported file link");
    let target = if let Some(uri) = target.strip_prefix("file://") {
        let uri = uri.strip_prefix("localhost").unwrap_or(uri);
        if !uri.starts_with('/') {
            return Err(invalid());
        }
        uri
    } else {
        target
    };
    let numeric = |value: &str| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
    let (mut path, mut line, mut column) = (target, None, None);
    if let Some((file, anchor)) = target.rsplit_once("#L")
        && numeric(anchor)
    {
        (path, line) = (file, Some(anchor));
    } else if let Some((file, suffix)) = target.rsplit_once(':')
        && numeric(suffix)
    {
        (path, line) = (file, Some(suffix));
        if let Some((file, previous)) = file.rsplit_once(':')
            && numeric(previous)
        {
            (path, line, column) = (file, Some(previous), Some(suffix));
        }
    }
    if path.is_empty()
        || path.starts_with("//")
        || path
            .split('/')
            .next()
            .is_some_and(|first| first.contains(':'))
    {
        return Err(invalid());
    }
    let mut bytes = path.bytes();
    let mut decoded = Vec::new();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = bytes
                .next()
                .and_then(|b| char::from(b).to_digit(16))
                .ok_or_else(invalid)?;
            let low = bytes
                .next()
                .and_then(|b| char::from(b).to_digit(16))
                .ok_or_else(invalid)?;
            decoded.push((high * 16 + low) as u8);
        } else {
            decoded.push(byte);
        }
    }
    if decoded.iter().any(u8::is_ascii_control) {
        return Err(invalid());
    }
    let path = workspace
        .join(sessions::expand_home(PathBuf::from(
            std::ffi::OsString::from_vec(decoded),
        ))?)
        .canonicalize()?;
    let metadata = path.metadata()?;
    if !metadata.is_file()
        || metadata.permissions().mode() & 0o111 != 0
        || path.extension().is_some_and(|suffix| {
            suffix.eq_ignore_ascii_case("desktop") || suffix.eq_ignore_ascii_case("appimage")
        })
    {
        return Err(invalid());
    }
    Ok((path, line, column))
}

struct Screen {
    native_paste: bool,
}

impl Screen {
    fn open(output: &mut impl Write) -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let screen = Self {
            native_paste: false,
        };
        execute!(
            output,
            EnterAlternateScreen,
            EnableBracketedPaste,
            Hide,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        Ok(screen)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        if self.native_paste {
            let _ = execute!(io::stdout(), Print(terminal_paste::DISABLE));
        }
        let _ = execute!(
            io::stdout(),
            ResetColor,
            Show,
            DisableBracketedPaste,
            DisableMouseCapture,
            PopKeyboardEnhancementFlags,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

struct FinishedTurn {
    id: String,
    exchange: (String, String),
    name_session: bool,
    model: String,
    workspace: String,
    provider: &'static str,
    note: Option<String>,
    usage: ollama::Usage,
}

enum Update {
    AccountUsage(ollama::Protocol, &'static str, Vec<String>),
    Text(String),
    Tool(serde_json::Value),
    Approval(turn::Approval, mpsc::Sender<Option<String>>),
    Question {
        question: String,
        choices: Vec<String>,
        freeform: bool,
        plan: bool,
        answer: mpsc::Sender<Option<String>>,
    },
    Finished(io::Result<FinishedTurn>),
    SessionSaved(String),
    ShellOutput(String),
    ShellFinished {
        command: String,
        result: crate::user_shell::Result,
        saved: io::Result<String>,
    },
    Models {
        result: io::Result<ModelCatalog>,
        checking: Option<ollama::Protocol>,
    },
    ReasoningOptions {
        provider: ollama::Protocol,
        model: String,
        draft: config::ConnectionDraft,
        options: io::Result<Vec<ollama::ReasoningOption>>,
    },
    CopilotAccount(io::Result<Option<String>>),
    ChatGptSignedIn(io::Result<()>),
    ChatGptSignedOut(io::Result<bool>),
    Mcp(crate::mcp::Event),
    McpFinished(io::Result<()>),
    FastChecked {
        action: String,
        provider: ollama::Protocol,
        model: String,
        result: io::Result<Option<ollama::FastTier>>,
    },
    SearchKeyChecked {
        key: String,
        attempts_left: u8,
        result: Result<&'static str, crate::search_api::CheckError>,
    },
    NotificationTest(io::Result<()>),
    ReviewReady(io::Result<Option<(String, String)>>),
    Compacted(io::Result<(String, String)>),
}

struct ActiveTurn<T = Update> {
    receiver: Receiver<T>,
    cancellation: Arc<Cancellation>,
}

impl<T> Drop for ActiveTurn<T> {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

struct ModelCatalog {
    provider: ollama::Protocol,
    preferred: Option<String>,
    models: Vec<String>,
    metadata: Option<serde_json::Value>,
    draft: config::ConnectionDraft,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Auto,
    Manual,
    Accept,
    Plan,
}

impl Mode {
    const OPTIONS: [Self; 4] = [Self::Auto, Self::Manual, Self::Accept, Self::Plan];

    fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::Accept => "accept",
            Self::Plan => "plan",
        }
    }

    fn from_prefix(value: &str) -> Option<Self> {
        if value.starts_with("acc") || value.starts_with("too") {
            return Some(Self::Accept);
        }
        Self::OPTIONS
            .into_iter()
            .find(|mode| mode.key().starts_with(value))
    }

    fn from_config(config: &config::Config) -> Self {
        config
            .mode()
            .and_then(Self::from_prefix)
            .unwrap_or(Self::Manual)
    }

    fn next(self) -> Self {
        match self {
            Self::Manual => Self::Accept,
            Self::Accept => Self::Auto,
            Self::Auto => Self::Plan,
            Self::Plan => Self::Manual,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Auto => "↯",
            Self::Manual => "Ⅱ",
            Self::Accept => "»",
            Self::Plan => "≡",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Auto => "acts without asking inside the sandbox",
            Self::Manual => "asks before each tool call",
            Self::Accept => "runs commands freely; asks before using file edit tools",
            Self::Plan => "reads only; makes no changes",
        }
    }
}

enum PickKind {
    Approval {
        reason: String,
        tool: String,
        answer: mpsc::Sender<Option<String>>,
    },
    Question(Option<mpsc::Sender<Option<String>>>),
    Mode,
    Session,
    Model {
        provider: ollama::Protocol,
        draft: config::ConnectionDraft,
        metadata: Option<serde_json::Value>,
    },
    Theme,
    RemoteDomain,
    RemotePort,
    RemotePath,
    RemoteLink,
    RemotePair(String),
    Provider(HashMap<String, String>),
    ChatGptAccount(Vec<crate::chatgpt_auth::AccountAction>),
    CopilotAccount(Vec<crate::copilot::AccountAction>),
    SavedKey(ollama::Protocol),
    SearchProvider(bool),
    SearchAction,
    AfterTurnSwitch {
        feature: Feature,
        hints: HashMap<String, String>,
        details: HashMap<String, String>,
        footer: String,
    },
    Mcp {
        hints: HashMap<String, String>,
        details: HashMap<String, String>,
        footer: String,
    },
    ReasoningEffort {
        provider: ollama::Protocol,
        model: String,
        draft: config::ConnectionDraft,
        hints: HashMap<String, String>,
    },
    Clear,
    ClearPlan,
    Artifacts,
    ArtifactActions,
    ArtifactRevisions,
    ClearMemory,
    Processes,
    Fast {
        provider: ollama::Protocol,
        model: String,
        current: bool,
    },
}
impl PickKind {
    fn is_inline(&self) -> bool {
        matches!(
            self,
            PickKind::Theme
                | PickKind::RemoteDomain
                | PickKind::RemotePort
                | PickKind::RemotePath
                | PickKind::RemoteLink
                | PickKind::RemotePair(_)
                | PickKind::Artifacts
                | PickKind::ArtifactActions
                | PickKind::ArtifactRevisions
                | PickKind::Approval { .. }
                | PickKind::Question(_)
                | PickKind::Mode
                | PickKind::Provider(_)
                | PickKind::ChatGptAccount(_)
                | PickKind::CopilotAccount(_)
                | PickKind::SavedKey(_)
                | PickKind::SearchProvider(_)
                | PickKind::SearchAction
                | PickKind::Mcp { .. }
                | PickKind::AfterTurnSwitch { .. }
                | PickKind::Model { .. }
                | PickKind::ReasoningEffort { .. }
                | PickKind::Fast { .. }
        )
    }
}

fn deepseek_reasoning_options(levels: &[&str]) -> Vec<ollama::ReasoningOption> {
    [
        ("model default — use the server's default", "default"),
        ("off — answer without thinking mode", "none"),
    ]
    .into_iter()
    .chain(levels.iter().map(|level| (*level, *level)))
    .map(|(label, key)| ollama::ReasoningOption {
        key: key.into(),
        label: label.into(),
        hint: String::new(),
    })
    .collect()
}

fn fast_model_label(provider: ollama::Protocol, model: &str) -> String {
    let name = provider.label();
    format!(
        "{}({model})",
        name.split_once(" (").map_or(name, |(name, _)| name)
    )
}

fn approval_icon(tool: &str, accessible: bool) -> &'static str {
    let (glyph, ascii) = match tool {
        "MCP" => ("⚙︎", "K"),
        name if name.starts_with("mcp_") => ("⚙︎", "K"),
        "request_full_access" => ("⚿", "K"),
        "run_command" | "start_process" | "stop_process" | "execution" | "Bash" => ("⌘", "$"),
        "write_file" | "edit_file" | "edit_files" => ("✎", "E"),
        "web_fetch" | "web_search" | "WebFetch" | "WebSearch" | "http_request"
        | "browser_inspect" | "browser_interact" | "browser_screenshot" => ("ᯤ", "@"),
        _ => ("ⓘ", "i"),
    };
    if accessible { ascii } else { glyph }
}

fn approval_key(tool: &str) -> &str {
    match tool {
        "write_file" | "edit_file" | "edit_files" | "apply_patch" => "session_edits",
        _ => tool,
    }
}

struct Picker {
    kind: PickKind,
    title: String,
    results: Vec<(String, String)>,
    selected: usize,
    filter: String,
}

impl Picker {
    fn visible(&self) -> impl Iterator<Item = &(String, String)> {
        let needle = self.filter.to_lowercase();
        self.results.iter().filter(move |(label, id)| {
            needle.is_empty()
                || label.to_lowercase().contains(&needle)
                || id.to_lowercase().contains(&needle)
        })
    }
}

struct McpPrompt {
    title: String,
    secret: bool,
    input: Composer,
}

struct ConnectionPrompt {
    provider: Option<ollama::Protocol>,
    draft: config::ConnectionDraft,
    input: String,
    attempts_left: u8,
    entering_url: bool,
    default_url: Option<String>,
    placeholder_rows: usize,
}

impl ConnectionPrompt {
    fn base_url(&self) -> Result<String, &'static str> {
        let input = self.input.trim();
        let value = if input.is_empty() {
            self.default_url.as_deref().unwrap_or_default()
        } else {
            input
        }
        .trim_end_matches('/');
        if value.is_empty() {
            return Err("base URL is empty");
        }
        let authority = value
            .strip_prefix("http://")
            .or_else(|| value.strip_prefix("https://"))
            .ok_or("base URL must start with http:// or https://")?
            .split('/')
            .next()
            .unwrap_or_default();
        if value.contains(' ') {
            return Err("base URL contains a space");
        }
        if value.chars().count() > 300 {
            return Err("base URL is too long");
        }
        if authority.is_empty()
            || authority.contains('@')
            || value.contains(['?', '#'])
            || value
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err(
                "Enter an HTTP or HTTPS base URL without credentials, a query, or a fragment",
            );
        }
        Ok(value.to_owned())
    }

    fn key(&self) -> Result<String, &'static str> {
        let Some(provider) = self.provider else {
            return crate::search_api::validate_key(&self.input).map(str::to_owned);
        };
        let key: String = self
            .input
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        if key.is_empty() {
            return if provider.requires_key() {
                Err("key is empty")
            } else {
                Ok(key)
            };
        }
        let length = key.chars().count();
        if length < 8 {
            return Err("key is too short to be valid");
        }
        if length > 512 {
            return Err("key is unusually long; check what you pasted");
        }
        Ok(key)
    }

    fn placeholder(&self) -> String {
        use ollama::Protocol;
        let Some(provider) = self.provider else {
            return "Enter your API key".into();
        };
        let label = provider.label();
        if self.entering_url {
            let hint = self.default_url.as_deref().map_or_else(
                || "https://host/v1".to_owned(),
                |url| format!("Enter for {url}"),
            );
            return format!("{label} base URL ({hint})");
        }
        let hint = match provider {
            Protocol::OpenAi | Protocol::Kimi | Protocol::DeepSeek => "starts with 'sk-'",
            Protocol::Anthropic => "starts with 'sk-ant-'",
            Protocol::OllamaCloud => "from ollama.com/settings/keys",
            Protocol::Perplexity => "starts with 'pplx-'",
            Protocol::Gemini => "Google AI Studio key",
            Protocol::Xai => "from console.x.ai",
            Protocol::OpenRouter => "from openrouter.ai/settings/keys",
            Protocol::HuggingFace => {
                "from huggingface.co/settings/tokens (Inference Providers permission)"
            }
            Protocol::OmniRoute => {
                "from OmniRoute Dashboard → Endpoints; leave empty if auth is disabled"
            }
            Protocol::CustomOpenAi | Protocol::CustomAnthropic => "whatever your endpoint expects",
            Protocol::Ollama | Protocol::ChatGptPlan | Protocol::Copilot => {
                return format!("{label} API key");
            }
        };
        format!("{label} API key ({hint})")
    }
}

const DIFF_DOCK_MIN_WIDTH: u16 = 100;

const HELP_COLUMN: usize = "/security-review".len() + 3;
const REMOTE_COMMANDS: &[&str] = &[
    "/btw",
    "/compact",
    "/diff",
    "/goal",
    "/help",
    "/keybindings",
    "/plan",
    "/pwd",
    "/usage",
];
const HELP_SECTIONS: &[(&str, &[(&str, &str)])] = &[
    (
        "Conversation",
        &[
            ("/btw", "ask a side question"),
            ("/clear", "wipe the session"),
            ("/compact", "summarise the chat"),
            ("/plan", "show or clear the plan"),
            ("/artifacts", "browse saved interactive artifacts"),
            ("/sessions", "switch, search, import, export"),
            ("/usage", "tokens used this session"),
        ],
    ),
    (
        "Model & provider",
        &[
            ("/connect", "sign in or switch provider"),
            ("/model", "pick a model"),
            ("/fast", "request faster provider serving or routing"),
            ("/think", "local thinking on/off"),
            ("/prompt-suggest", "follow-up suggestions on/off"),
            ("/recap", "session recaps on/off"),
        ],
    ),
    (
        "Modes & access",
        &[("/agents", "change mode or list specialists")],
    ),
    (
        "Interface",
        &[
            ("/theme", "choose a theme"),
            ("/diff", "toggle the Git changes panel"),
            ("/review", "review Git changes"),
            (
                "/security-review",
                "review Git changes for security defects",
            ),
            ("/undo", "restore files changed by the last recorded turn"),
            ("/companion", "toggle the companion"),
            ("/notification", "desktop notifications on/off"),
            ("/keybindings", "show keyboard shortcuts"),
            ("/config", "open the config file"),
            ("/remote-control", "pair a phone with this session"),
            ("/rc", "alias for /remote-control"),
            (
                "/remote-control-setup",
                "configure the phone access address and port",
            ),
        ],
    ),
    (
        "Eirene",
        &[
            ("/pwd", "show the working directory"),
            ("/help", "this menu"),
            (
                "/bg",
                "close this window and keep running in the background",
            ),
            ("/ps", "view and stop background commands"),
            ("/subagents", "browse linked agent sessions"),
            ("/sandbox", "show kernel sandbox status"),
            (
                "/goal",
                "start, inspect, pause, resume, or clear a session goal",
            ),
            ("/permissions", "change execution restrictions"),
            ("/update", "check for or install a new version"),
            ("/restart", "reopen this session in a new Eirene process"),
            ("/exit", "leave Eirene"),
        ],
    ),
    (
        "Other",
        &[
            ("/memory", "list or edit workspace notes"),
            ("/skills", "enable, disable, or add skills"),
            ("/plugins", "discover and manage plugins and marketplaces"),
            ("/mcp", "add, connect, and manage MCP servers"),
            ("/search-api", "configure a search API"),
            ("/schedule", "schedule a routine with the system scheduler"),
            ("/routines", "review scheduled routines, runs and outputs"),
            ("/snow", "toggle snowfall"),
        ],
    ),
];

pub(crate) fn builtin_slash(name: &str) -> bool {
    matches!(name, "/rain" | "/quit")
        || HELP_SECTIONS
            .iter()
            .flat_map(|(_, rows)| rows.iter())
            .any(|(syntax, _)| syntax.split_whitespace().next() == Some(name))
}

const EDITING_KEYS: &[(&str, &str)] = &[
    ("F1", "Open the command menu"),
    ("Ctrl + K", "Show keybindings"),
    ("Ctrl + O", "Expand or collapse the latest Auto activity"),
    ("Ctrl + B", "View or stop running commands"),
    ("F2", "Choose a model"),
    ("F3", "Switch sessions"),
    ("F4", "Switch mouse: Eirene or terminal selection"),
    ("Ctrl + T", "Choose a theme"),
    ("Ctrl + P", "Toggle prompt suggestions"),
    ("shift + tab", "Cycle manual / accept / auto / plan"),
    ("esc", "Close a popup, leave shell mode or stop work"),
    ("! first", "Run a shell command; the model sees it"),
    ("ctrl + e", "Jump to the latest output"),
    (
        if cfg!(target_os = "macos") {
            "cmd + c / ctrl + c / ctrl + shift + c"
        } else {
            "ctrl + c / ctrl + shift + c"
        },
        "Copy selected text",
    ),
    (
        "ctrl + v / alt + v",
        "Paste a picture from the clipboard as a file",
    ),
    ("ctrl + d", "Exit"),
    ("up / down", "Recall prompt history"),
    ("Tab / →", "Copy a suggestion into empty input"),
    ("\\ then Enter / Alt + Enter", "Insert a new line"),
    (
        "Shift + arrows / F7",
        "Select text / select the whole draft",
    ),
];

#[derive(PartialEq)]
struct MenuOverlay {
    left: u16,
    top: u16,
    width: u16,
    background: Color,
    foreground: Color,
    detail: Color,
    dim_detail: bool,
    heading: Color,
    border: Color,
    body: Vec<String>,
    bold: Vec<Vec<std::ops::Range<usize>>>,
    scrollbar: Option<Scrollbar>,
    aside_colors: Option<(Color, usize, bool)>,
    aside_markup: Vec<crate::aside_markup::Line>,
}

struct ReferencePopup {
    title: String,
    body: String,
    offset: usize,
    position: Option<(i32, i32)>,
    drag: Option<(u16, u16, u16, u16)>,
}

impl ReferencePopup {
    fn new(shortcuts_only: bool, companion_supported: bool) -> Self {
        let mut lines = Vec::new();
        if shortcuts_only {
            lines.extend(
                EDITING_KEYS
                    .iter()
                    .map(|(label, description)| format!("{label:<18}{description}")),
            );
        } else {
            for (title, rows) in HELP_SECTIONS
                .iter()
                .copied()
                .chain([("Keys", EDITING_KEYS)])
            {
                lines.push(String::new());
                lines.push(format!(" {title}"));
                lines.extend(
                    rows.iter()
                        .filter(|(label, _)| companion_supported || *label != "/companion")
                        .map(|(label, description)| {
                            let column = HELP_COLUMN.max(label.len() + 2);
                            format!("  {label:<column$}{description}")
                        }),
                );
            }
            lines.extend([
                String::new(),
                " Tips".to_owned(),
                "  Type / to filter commands; Tab fills one in with its options.".to_owned(),
                "  Send a follow-up while working to queue it.".to_owned(),
            ]);
        }
        Self {
            title: if shortcuts_only {
                "Keybindings".into()
            } else {
                "Help".into()
            },
            body: lines.join("\n"),
            offset: 0,
            position: None,
            drag: None,
        }
    }

    fn overlay_width(&self, width: u16) -> usize {
        self.body
            .lines()
            .map(|line| line.chars().map(terminal_cells::width).sum::<usize>())
            .max()
            .unwrap_or(0)
            .saturating_add(4)
            .clamp(24, 100)
            .min(usize::from(width))
    }

    fn overlay_lines(&self, width: u16) -> Vec<(String, Vec<std::ops::Range<usize>>)> {
        let heading = match self.title.as_str() {
            "Usage" => "↓ Usage",
            "Help" => "ⓘ Help",
            _ => self.title.as_str(),
        };
        let inner = self.overlay_width(width).saturating_sub(4).max(1);
        let mut lines = vec![heading.to_owned()];
        if self.title == "Keybindings" {
            lines.push(String::new());
        }
        lines.extend(self.body.split('\n').map(str::to_owned));
        let mut result = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let bold: Vec<std::ops::Range<usize>> = if index == 0
                || line.ends_with(" API rate limits")
                || matches!(
                    line.as_str(),
                    "Models"
                        | "DeepSeek account"
                        | "Kimi account"
                        | "Ollama Cloud account"
                        | "OpenRouter account"
                ) {
                std::iter::once(0..line.len()).collect()
            } else if self.title == "Usage"
                && let Some((name, counts)) = line.split_once("  ")
                && counts.ends_with(" out")
                && !name.starts_with('━')
                && !name.starts_with('╸')
            {
                std::iter::once(0..name.len() + 2).collect()
            } else if self.title == "Keybindings" && index >= 2 {
                let key = EDITING_KEYS[index - 2].0;
                std::iter::once(
                    0..line
                        .char_indices()
                        .nth(key.chars().count().max(18))
                        .map_or(line.len(), |(at, _)| at),
                )
                .collect()
            } else if self.title == "Help" {
                let end = if let Some(row) = line.strip_prefix("  ") {
                    row.find("  ").map_or(0, |end| end + 2)
                } else {
                    line.len()
                };
                (end > 0).then_some(0..end).into_iter().collect()
            } else if line.ends_with(" left") {
                Vec::new()
            } else {
                line.split("  ·  ")
                    .scan(0, |offset, part| {
                        let end = *offset + part.len();
                        let span = [
                            "Input ",
                            "Output ",
                            "Total ",
                            "Turns ",
                            "Context ",
                            "Open for ",
                            "Cached input ",
                            "Estimated cost ",
                        ]
                        .into_iter()
                        .find(|label| part.starts_with(label))
                        .map(|label| *offset + label.len()..end);
                        *offset = end + "  ·  ".len();
                        Some(span)
                    })
                    .flatten()
                    .filter(|_| !line.starts_with("Session ") && !line.starts_with("nothing "))
                    .collect()
            };
            let mut cursor = 0;
            for fragment in wrap_notice(line, inner) {
                let start = line[cursor..]
                    .find(&fragment)
                    .map_or(cursor, |offset| cursor + offset);
                let end = start + fragment.len();
                let spans = bold
                    .iter()
                    .filter_map(|span| {
                        let from = span.start.max(start);
                        let to = span.end.min(end);
                        (from < to).then(|| from - start..to - start)
                    })
                    .collect();
                result.push((fragment, spans));
                cursor = end;
            }
        }
        result
    }

    fn overlay(&self, width: u16, height: u16, palette: Palette) -> MenuOverlay {
        let width_used = self.overlay_width(width);
        let lines = self.overlay_lines(width);
        let room = (usize::from(height) * 7 / 10).min(usize::from(height - 2));
        let length = lines.len();
        let first = self.offset.min(length.saturating_sub(room));
        let (body, bold): (Vec<_>, Vec<_>) = lines.into_iter().skip(first).take(room).unzip();
        let plain = palette.background == Color::Reset;
        let max_x = i32::from(width - width_used as u16);
        let max_y = i32::from(height - body.len() as u16 - 2);
        let (left, top) = self.position.unwrap_or((max_x / 2, max_y / 2));
        MenuOverlay {
            left: left.clamp(0, max_x) as u16,
            top: top.clamp(0, max_y) as u16,
            width: width_used as u16,
            background: palette.background,
            foreground: palette.foreground,
            detail: if plain {
                palette.foreground
            } else if self.title == "Usage" {
                palette.detail
            } else {
                palette.dim_text()
            },
            dim_detail: plain,
            heading: if plain || self.title != "Usage" {
                palette.foreground
            } else {
                palette.accent
            },
            border: if plain {
                Color::Reset
            } else {
                palette.working_color(0)
            },
            body,
            bold,
            scrollbar: Scrollbar::new(
                left.clamp(0, max_x) as u16 + width_used as u16 - 2,
                top.clamp(0, max_y) as u16 + 1,
                room,
                length,
                first,
                palette.foreground,
                palette.rule,
            ),
            aside_colors: None,
            aside_markup: Vec::new(),
        }
    }

    fn overflows(&self, width: u16, height: u16) -> bool {
        self.overlay_lines(width).len() > usize::from(height) * 7 / 10
    }

    fn scroll(&mut self, key: KeyCode, width: u16, height: u16) {
        let room = (usize::from(height) * 7 / 10)
            .min(usize::from(height.saturating_sub(2)))
            .max(1);
        let count = self.overlay_lines(width).len();
        let end = count.saturating_sub(room);
        self.offset = match key {
            KeyCode::Up => self.offset.saturating_sub(1),
            KeyCode::Down => self.offset.saturating_add(1),
            KeyCode::PageUp => self.offset.saturating_sub(room),
            KeyCode::PageDown => self.offset.saturating_add(room),
            KeyCode::Home => 0,
            KeyCode::End => end,
            _ => self.offset,
        }
        .min(end);
    }
}

enum AsideUpdate {
    Text(String),
    Finished(io::Result<()>),
}

struct Aside {
    question: String,
    answer: String,
    asking: bool,
    position: Option<(i32, i32)>,
    drag: Option<(u16, u16, u16, u16)>,
    offset: usize,
}

impl Aside {
    fn layout(
        &self,
        width: u16,
        height: u16,
        palette: Palette,
        theme: &str,
        accessible: bool,
    ) -> (MenuOverlay, usize) {
        let outer = ((u32::from(width) * 4 / 5) as u16)
            .clamp(24, 100)
            .min(width);
        let inner = usize::from(outer.saturating_sub(4).max(1));
        let prefix = if accessible { "? btw  " } else { "✦ btw  " };
        let question = format!("{prefix}{}", crate::aside_markup::clean(&self.question));
        let limit = inner.saturating_sub(5).max(4);
        let (head, cells) = terminal_cells::clip(&question, limit);
        let mut lines = vec![if head.len() == question.len() {
            head.to_owned()
        } else {
            let (before, _) = terminal_cells::clip(&head, cells.min(limit - 1));
            format!("{before}…")
        }];
        if self.asking {
            lines.push("  asking…".into());
        }
        let answer = crate::aside_markup::clean(&self.answer);
        let mut markup = Vec::new();
        markup.resize_with(lines.len(), crate::aside_markup::Line::default);
        markup.extend(crate::aside_markup::render(
            answer.trim_end(),
            inner,
            wrap_notice,
        ));
        lines.extend(markup.iter().skip(lines.len()).map(|row| row.text.clone()));
        let room = usize::from(height.saturating_sub(2))
            .min(usize::from(height) * 7 / 10)
            .max(1);
        let overflow = lines.len().saturating_sub(room);
        let offset = self.offset.min(overflow);
        let body: Vec<_> = lines.into_iter().skip(offset).take(room).collect();
        let max_x = i32::from(width - outer);
        let max_y = i32::from(height.saturating_sub(body.len() as u16 + 2));
        let (x, y) = self.position.unwrap_or((max_x / 2, max_y / 2));
        let plain = palette.background == Color::Reset;
        let foreground = palette.foreground;
        let bold = body
            .iter()
            .enumerate()
            .map(|(index, line)| {
                if index + offset == 0 {
                    std::iter::once(0..prefix.len().min(line.len())).collect()
                } else {
                    Vec::new()
                }
            })
            .collect();
        let question_color = tui_theme::aside_question(theme, plain);
        (
            MenuOverlay {
                left: x.clamp(0, max_x) as u16,
                top: y.clamp(0, max_y) as u16,
                width: outer,
                foreground,
                heading: foreground,
                detail: foreground,
                dim_detail: false,
                background: palette.background,
                border: if plain {
                    Color::Reset
                } else {
                    palette.working_color(0)
                },
                scrollbar: Scrollbar::new(
                    x.clamp(0, max_x) as u16 + outer - 2,
                    y.clamp(0, max_y) as u16 + 1,
                    room,
                    room + overflow,
                    offset,
                    foreground,
                    palette.rule,
                ),
                aside_colors: Some((question_color, offset, self.asking)),
                aside_markup: markup.into_iter().skip(offset).take(room).collect(),
                body,
                bold,
            },
            overflow,
        )
    }
}

struct TranscriptScroll {
    entries: usize,
    answer_tail: Option<(usize, usize)>,
    rows_back: usize,
    unread_message: bool,
}

struct TranscriptWindow {
    lines: VecDeque<TranscriptLine>,
    rows_back: usize,
    history_rows: usize,
    pinned: Option<(String, usize)>,
}

struct RenderedMarkdown {
    source_len: usize,
    width: usize,
    palette: Palette,
    lines: std::rc::Rc<[crate::aside_markup::Line]>,
}

struct TranscriptLine {
    text: String,
    tool: Option<usize>,
    tool_detail: bool,
    diff_row: Option<usize>,
    inset: u16,
    user: bool,
    warning: bool,
    recap: bool,
    markdown: Vec<(std::ops::Range<usize>, crate::aside_markup::Style)>,
    copy: CopyText,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TextPoint {
    row: usize,
    column: usize,
}

struct SelectionLine {
    column: usize,
    text: String,
    copy: CopyText,
}

struct ChatSelection {
    top: usize,
    lines: Vec<SelectionLine>,
    anchor: TextPoint,
    end: TextPoint,
    dragging: bool,
    moved: bool,
}

impl ChatSelection {
    fn start(frame: &Frame, row: u16, column: u16) -> Option<Self> {
        let row = usize::from(row);
        let top = frame.transcript_top;
        let bottom = (top + frame.transcript_rows).min(frame.rows.len());
        let target = frame.rows.get(row)?.as_ref()?;
        if !(top..bottom).contains(&row)
            || target.text.trim().is_empty()
            || frame.dock_start.is_some_and(|start| column >= start)
        {
            return None;
        }
        let lines = frame.rows[top..bottom]
            .iter()
            .map(|line| SelectionLine {
                column: line.as_ref().map_or(0, |row| usize::from(row.column)),
                text: line
                    .as_ref()
                    .map_or_else(String::new, |row| row.text.clone()),
                copy: line.as_ref().map_or(CopyText::All, |row| row.copy),
            })
            .collect();
        let anchor = TextPoint {
            row,
            column: usize::from(column),
        };
        Some(Self {
            top,
            lines,
            anchor,
            end: anchor,
            dragging: true,
            moved: false,
        })
    }

    fn extend(&mut self, row: u16, column: u16) {
        let row = usize::from(row);
        let bottom = self.top + self.lines.len() - 1;
        let column = match row {
            row if row < self.top => 0,
            row if row > bottom => usize::MAX,
            _ => usize::from(column),
        };
        self.end = TextPoint {
            row: row.clamp(self.top, bottom),
            column,
        };
        self.moved |= self.end != self.anchor;
    }

    fn range(&self, row: usize) -> Option<std::ops::Range<usize>> {
        let (start, end) = if self.anchor <= self.end {
            (self.anchor, self.end)
        } else {
            (self.end, self.anchor)
        };
        if start == end || !(start.row..=end.row).contains(&row) {
            return None;
        }
        let line = &self.lines[row - self.top];
        let first = if start.row == row {
            line.byte_at(start.column.saturating_sub(line.column))
        } else {
            0
        };
        let last = if end.row == row && end.column >= line.column {
            line.byte_after(end.column.saturating_sub(line.column))
        } else if end.row == row {
            0
        } else {
            line.text.len()
        };
        match line.copy {
            CopyText::Decoration => None,
            CopyText::All => (first <= last).then_some(first..last),
            CopyText::Code { start, end, .. } => {
                let first = first.max(start);
                let last = last.min(end);
                (first < last || (start == end && first == last)).then_some(first..last)
            }
        }
    }

    fn text(&self) -> String {
        let mut text = String::new();
        let mut previous_row = None;
        for (index, line) in self.lines.iter().enumerate() {
            if let Some(range) = self.range(self.top + index) {
                let continuation = matches!(
                    line.copy,
                    CopyText::Code {
                        continuation: true,
                        ..
                    }
                );
                if previous_row.is_some_and(|row| !continuation || row + 1 != index) {
                    text.push('\n');
                }
                text.push_str(&line.text[range]);
                previous_row = Some(index);
            }
        }
        text
    }

    fn apply(&self, frame: &mut Frame) {
        for (index, line) in self.lines.iter().enumerate() {
            let row = self.top + index;
            if let Some(range) = self.range(row).filter(|range| !range.is_empty())
                && let Some(view) = frame.rows.get_mut(row).and_then(Option::as_mut)
                && usize::from(view.column) == line.column
                && view.text == line.text
            {
                view.selection = Some(range);
            }
        }
    }
}

impl SelectionLine {
    fn byte_at(&self, column: usize) -> usize {
        let mut cells = 0;
        for (offset, ch) in self.text.char_indices() {
            let width = terminal_cells::width(ch);
            if cells + width > column {
                return offset;
            }
            cells += width;
        }
        self.text.len()
    }
    fn byte_after(&self, column: usize) -> usize {
        let start = self.byte_at(column);
        let glyph_width = self.text[start..]
            .chars()
            .next()
            .map_or(0, terminal_cells::width);
        let cell_start: usize = self.text[..start].chars().map(terminal_cells::width).sum();
        self.byte_at(cell_start + glyph_width)
    }
}

pub(crate) fn safe_paste(text: &str) -> String {
    static ESCAPES: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?s)(?:\x1b\]|\u{9d})[^\x07\x1b]*(?:\x07|\x1b\\|$)|\x1b[PX^_].*?(?:\x1b\\|$)|(?:\x1b\[|\u{9b})[0-?]*[ -/]*[@-~]|\x1b[@-_]").expect("terminal escapes")
    });
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    ESCAPES
        .replace_all(&text, "")
        .chars()
        .filter(|ch| {
            matches!(ch, '\n' | '\t')
                || !ch.is_control()
                    && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
}

fn copy_chat_text(output: &mut impl Write, text: String) -> io::Result<()> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let sequence = format!("\x1b]52;c;{}\x07", STANDARD.encode(&text));
    if std::env::var_os("TMUX").is_some() {
        let escaped = sequence.replace('\x1b', "\x1b\x1b");
        write!(output, "{sequence}\x1bPtmux;{escaped}\x1b\\")?;
    } else if std::env::var_os("STY").is_some() {
        for chunk in sequence.as_bytes().chunks(700) {
            output.write_all(b"\x1bP")?;
            output.write_all(chunk)?;
            output.write_all(b"\x1b\\")?;
        }
    } else {
        output.write_all(sequence.as_bytes())?;
    }
    output.flush()?;

    if !["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        std::thread::spawn(move || {
            use std::process::{Command, Stdio};
            let mut helpers = Vec::<(&str, &[&str])>::new();
            if cfg!(target_os = "macos") {
                helpers.push(("pbcopy", &[]));
            }
            if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                helpers.push(("wl-copy", &[]));
            }
            if std::env::var_os("DISPLAY").is_some() {
                helpers.push(("xclip", &["-selection", "clipboard"]));
                helpers.push(("xsel", &["--clipboard", "--input"]));
            }
            for (name, args) in helpers {
                let Ok(mut child) = Command::new(name)
                    .args(args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                else {
                    continue;
                };
                let written = child
                    .stdin
                    .take()
                    .is_some_and(|mut input| input.write_all(text.as_bytes()).is_ok());
                if child.wait().is_ok_and(|status| status.success()) && written {
                    break;
                }
            }
        });
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
struct ComposerView {
    top: u16,
    rows: u16,
    first: usize,
    width: usize,
}

impl ComposerView {
    fn hit(self, row: u16, column: u16) -> bool {
        (self.top..self.top + self.rows).contains(&row) && usize::from(column) < self.width + 3
    }

    fn point(self, input: &Composer, row: u16, column: u16) -> usize {
        let row = row
            .saturating_sub(self.top)
            .min(self.rows.saturating_sub(1));
        input.point_at(
            self.width,
            self.first,
            usize::from(row),
            usize::from(column.saturating_sub(3)),
        )
    }
}

struct PendingPaste {
    receiver: Receiver<io::Result<serde_json::Value>>,
    fallback: Option<String>,
    deadline: Instant,
}

#[derive(Clone, Copy)]
enum MouseMode {
    Auto,
    Eirene,
    Terminal,
}

impl MouseMode {
    fn from_config(config: &config::Config) -> Self {
        match config.mouse_mode() {
            "terminal" => Self::Terminal,
            "eirene" => Self::Eirene,
            _ => Self::Auto,
        }
    }
}

const STARTUP_TIPS: &[&str] = &[
    "Use /sessions search TEXT to find saved conversations in the current workspace.",
    "Use /btw for a quick side question without changing the main conversation.",
    "Press F2 to choose a model without clearing your draft.",
    "Press F3 to pick an earlier session.",
    "Press ctrl+t to preview and choose a theme.",
    "Use /usage to check token counts and session timing.",
    "Use /connect to configure a provider and /model to choose one of its models.",
    "Send a follow-up while working to queue the next step.",
];

const WORKING_VERBS: &[&str] = &[
    "Pollinating",
    "Percolating",
    "Untangling",
    "Rummaging",
    "Marinating",
    "Whittling",
    "Tinkering",
    "Conjuring",
    "Simmering",
    "Wrangling",
    "Noodling",
    "Sifting",
    "Puzzling",
    "Distilling",
    "Cogitating",
    "Pondering",
    "Musing",
    "Brewing",
    "Weaving",
    "Mulling",
    "Sketching",
    "Composing",
    "Forging",
    "Polishing",
    "Kneading",
    "Stitching",
    "Tending",
    "Charting",
    "Sculpting",
    "Steeping",
    "Foraging",
    "Mapping",
    "Fermenting",
    "Crafting",
    "Gathering",
    "Harmonizing",
    "Orchestrating",
    "Spelunking",
    "Deciphering",
    "Assembling",
    "Enchanting",
    "Bamboozling",
    "Shenaniganing",
    "Discombobulating",
    "Flibbertigibbeting",
    "Hornswoggling",
    "Lollygagging",
    "Befuddling",
    "Kerfuffling",
    "Dillydallying",
    "Snacking",
    "Caffeinating",
    "Overthinking",
    "Daydreaming",
    "Procrastinating",
    "Moseying",
];

struct CardText {
    collapsed: String,
    expanded: Option<String>,
}

impl CardText {
    fn from_event(event: &serde_json::Value) -> Option<Self> {
        Some(Self {
            collapsed: event["collapsed"].as_str()?.to_owned(),
            expanded: event["expanded"].as_str().map(str::to_owned),
        })
    }

    fn text(&self, open: bool) -> &str {
        if open {
            self.expanded.as_deref().unwrap_or(&self.collapsed)
        } else {
            &self.collapsed
        }
    }
}

#[derive(serde::Deserialize)]
struct ChangeRow {
    sign: char,
    spans: Vec<(usize, usize, Option<u32>, String)>,
}

struct ToolCard {
    standalone: CardText,
    diff_rows: Vec<ChangeRow>,
    first: Option<CardText>,
    following: Option<CardText>,
    group: Option<usize>,
    kind: String,
    open: bool,
    completed: bool,
    pending: bool,
    failed: bool,
}

#[derive(Default)]
struct ToolGroup {
    auto: bool,
    rows: Vec<usize>,
    open: bool,
}

impl ToolGroup {
    fn hidden(&self) -> usize {
        if self.auto && !self.open {
            self.rows.len()
        } else if self.open || self.rows.len() <= 6 {
            0
        } else {
            self.rows.len() - 5
        }
    }

    fn title(&self, cards: &HashMap<usize, ToolCard>, accessible: bool) -> String {
        if self.auto {
            let arrow = match (accessible, self.open) {
                (true, true) => "v",
                (true, false) => ">",
                (false, true) => "▾",
                (false, false) => "▸",
            };
            let tool = if self.rows.len() == 1 {
                "tool call"
            } else {
                "tool calls"
            };
            return format!("{arrow} Activity · {} {tool}", self.rows.len());
        }
        let kinds = [
            ("files", "file", "files"),
            ("searches", "search", "searches"),
            ("folders", "folder", "folders"),
            ("web", "web lookup", "web lookups"),
            ("other", "lookup", "lookups"),
        ];
        let count = |kind| {
            self.rows
                .iter()
                .filter(|row| cards[*row].kind == kind)
                .count()
        };
        let working = self.rows.iter().any(|row| !cards[row].completed);
        let verb = match (count("web") == self.rows.len(), working) {
            (true, true) => "Researching",
            (true, false) => "Researched",
            (false, true) => "Exploring",
            (false, false) => "Explored",
        };
        let details = kinds
            .iter()
            .filter_map(|(kind, one, many)| {
                let count = count(*kind);
                (count > 0).then(|| format!("{count} {}", if count == 1 { one } else { many }))
            })
            .collect::<Vec<_>>()
            .join(", ");
        let bullet = if accessible { "*" } else { "•" };
        let mut title = format!("{bullet} {verb}  {details}");
        let hidden = self.hidden();
        if hidden > 0 {
            title.push_str(&format!("  ▸ {hidden} earlier"));
        } else if self.open {
            title.push_str("  ▾ fold");
        }
        title
    }
}

const SLASH_SCROLL_DELAY: Duration = Duration::from_secs(1);
const SLASH_SCROLL_STEP: Duration = Duration::from_millis(170);

#[derive(Clone, PartialEq, Eq)]
struct SlashScrollTarget {
    name: String,
    max_offset: usize,
    graphic: Option<(Region, String)>,
}

struct SlashScroll {
    target: SlashScrollTarget,
    offset: usize,
    next_step: Instant,
    marquee: Option<Marquee>,
}

impl SlashScroll {
    fn new(target: SlashScrollTarget) -> Self {
        let marquee = target
            .graphic
            .as_ref()
            .and_then(|(region, text)| Marquee::new(region.clone(), text));
        Self {
            target,
            offset: 0,
            next_step: Instant::now() + SLASH_SCROLL_DELAY,
            marquee,
        }
    }

    fn pixels_per_cell(&self) -> u32 {
        self.marquee.as_ref().map_or(1, Marquee::pixels_per_cell)
    }

    fn scrolling(&self) -> bool {
        self.offset < self.target.max_offset * self.pixels_per_cell() as usize
    }
}

struct Chat {
    startup_seed: usize,
    fixture_seed: Option<usize>,
    working_verb: &'static str,
    preparing_prompt: bool,
    art_effect: Option<Effect>,
    art_started: Option<Instant>,
    snow: Option<Snow>,
    rain_requested: bool,
    storm: Option<Thunderstorm>,
    snow_sprites: SnowSprites,
    companion: Companion,
    snow_override: Option<bool>,
    seasonal_effects: bool,
    accessible_icons: bool,
    directory: PathBuf,
    workspace: PathBuf,
    resume: Option<String>,
    pending_id: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    active_model: Option<String>,
    turn_note: Option<String>,
    session_opened: Instant,
    previous_turns: u64,
    live_usage: sessions::SessionUsage,
    rate_limits: HashMap<(&'static str, String), (Instant, Vec<String>)>,
    prompt_started: Instant,
    prompt_activity: Instant,
    reduce_motion: bool,
    force_reduce_motion: bool,
    mode: Mode,
    active_provider: Option<&'static str>,
    history: Vec<(String, String)>,
    tool_output: HashMap<usize, String>,
    active_tools: HashMap<String, usize>,
    live_tool_cards: HashMap<usize, ToolCard>,
    live_tool_groups: HashMap<usize, ToolGroup>,
    approved_tools: std::collections::HashSet<String>,
    full_access: bool,
    sandbox_read_only: bool,
    transcript_scroll: Option<TranscriptScroll>,
    scrollbar_drag: Option<ScrollbarDrag>,
    chat_selection: Option<ChatSelection>,
    markdown: std::cell::RefCell<HashMap<usize, RenderedMarkdown>>,
    input: Composer,
    slash_index: usize,
    slash_hidden: bool,
    slash_scroll: Option<SlashScroll>,
    connection_prompt: Option<ConnectionPrompt>,
    mcp_input: Option<McpPrompt>,
    fast_badge: Option<((ollama::Protocol, String), ollama::FastTier)>,
    fast_enabled: bool,
    skill_prompt: Option<(String, String)>,
    skill_catalog: Option<Vec<(String, String)>>,
    mcp_control: Option<mpsc::Sender<serde_json::Value>>,
    cancelled_prompt_rows: usize,
    updates: Option<ActiveTurn>,
    answer_row: Option<usize>,
    shell_row: Option<usize>,
    copilot_account: Option<crate::copilot::AccountAction>,
    terminal_shell: Option<(String, sessions::PromptSession)>,
    shell_report: Option<ActiveTurn<io::Result<String>>>,
    freeform_answer: Option<mpsc::Sender<Option<String>>>,
    question_options: Option<ActiveTurn<(String, Vec<String>)>>,
    follow_ups: VecDeque<Draft>,
    artifacts: Vec<crate::artifacts::Artifact>,
    artifact_library_indicator: bool,
    goal_next: Option<Draft>,
    goal_footer: Option<String>,
    goal_running: bool,
    paste: Option<PendingPaste>,
    clipboard: String,
    copy_feedback: Option<(usize, Instant)>,
    draft_images: DraftImages,
    composer_drag: bool,
    recap_enabled: bool,
    recap_marks: HashMap<String, usize>,
    recap_pending: bool,
    recap_task: Option<(usize, ActiveTurn<io::Result<String>>)>,
    suggestion_enabled: bool,
    suggestion_status: &'static str,
    suggestion: String,
    title_sender: mpsc::Sender<(String, String)>,
    title_results: Receiver<(String, String)>,
    suggestion_task: Option<ActiveTurn<io::Result<String>>>,
    suggestion_exchange: Option<(String, String, String)>,
    picker: Option<Picker>,
    clear_deadline: Option<Instant>,
    aside: Option<Aside>,
    aside_updates: Option<ActiveTurn<AsideUpdate>>,
    reference: Option<ReferencePopup>,
    diff: Option<git_diff::Snapshot>,
    diff_offset: usize,
    diff_viewing: bool,
    diff_read: Option<ActiveTurn<io::Result<git_diff::Snapshot>>>,
    diff_refresh: Option<Instant>,
    edit_config: bool,
    detach_requested: bool,
    restart_requested: bool,
    update: Option<mpsc::Receiver<io::Result<crate::update::Status>>>,
    domain_setup: Option<(bool, mpsc::Receiver<io::Result<String>>)>,
    entering_remote_domain: bool,
    entering_remote_port: bool,
    entering_remote_path: bool,
    remote_scroll: Option<TranscriptScroll>,
    remote_overlay_offset: usize,
    remote_aside_offset: usize,
    remote_diff_offset: usize,
    remote: Option<crate::remote_control::Remote>,
    remote_prompt: Option<uuid::Uuid>,
    remote_device: Option<String>,
    remote_size: (u16, u16),
    remote_notice: Option<&'static str>,
    process_view: Option<crate::process_menu::View>,
    process_summary: Option<String>,
    background_idle: bool,
    mouse_mode: MouseMode,
    notifications: bool,
    palette: Palette,
    theme: String,
}

pub fn choose_resume(
    mut output: impl Write,
    workspace: &std::path::Path,
    sessions: Vec<sessions::Session>,
) -> io::Result<Option<String>> {
    let config = config::Config::load()?;
    let theme = config
        .theme()
        .and_then(tui_theme::resolve)
        .unwrap_or("default");
    let palette = Palette::named(theme);
    let plain = palette.background == Color::Reset;
    let muted_attribute = if plain {
        Attribute::Dim
    } else {
        Attribute::Reset
    };
    let border = if plain {
        Color::Reset
    } else {
        palette.working_color(0)
    };
    let mouse = !matches!(MouseMode::from_config(&config), MouseMode::Terminal);
    let accessible = config.interface_flag("accessible_icons", false);
    let _locale = terminal_cells::Utf8Locale::enter().ok();
    let single_line = |text: &str| {
        text.chars()
            .filter_map(|ch| match ch {
                '\r' | '\n' | '\t' => Some(' '),
                ch if ch.is_control() => None,
                ch => Some(ch),
            })
            .collect::<String>()
    };
    let count = sessions.len();
    let now = std::time::SystemTime::now();
    let names = sessions
        .iter()
        .map(|session| {
            let name = single_line(&session.name);
            if name.trim().is_empty() {
                "untitled".to_owned()
            } else {
                name
            }
        })
        .collect::<Vec<_>>();
    let name_width = names
        .iter()
        .map(|name| name.chars().map(terminal_cells::width).sum::<usize>())
        .max()
        .unwrap_or(0)
        .min(36);
    let options = sessions
        .into_iter()
        .zip(names)
        .map(|(session, title)| {
            let (label, cells) = terminal_cells::clip(&title, name_width);
            let label = format!("{label}{}", " ".repeat(name_width - cells));
            let short_id = session.id.chars().take(8).collect::<String>();
            let stamp = crate::local_time::session_stamp(
                session.modified.unwrap_or(std::time::UNIX_EPOCH),
                now,
            )?;
            let hint = format!("{stamp:<15}  {short_id:<8}  {:>3} turns", session.turns);
            Ok::<_, io::Error>((label, session.id, hint))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let folder_icon = if accessible { "D" } else { "▰" };
    let folder = format!(
        "{folder_icon} {}",
        single_line(&workspace.to_string_lossy())
    );
    let _screen = Screen::open(&mut output)?;
    if mouse {
        execute!(output, EnableMouseCapture)?;
    } else {
        execute!(output, DisableMouseCapture, Print("\x1b[?1007l"))?;
    }
    let mut previous = None;
    let mut filter = String::new();
    let mut selected = 0_usize;
    loop {
        let needle = filter.to_lowercase();
        let visible = options
            .iter()
            .filter(|(label, id, _)| {
                needle.is_empty()
                    || label.to_lowercase().contains(&needle)
                    || id.to_lowercase().contains(&needle)
            })
            .collect::<Vec<_>>();
        let (width, height) = terminal::size()?;
        let mut frame = Frame::new(width, height, palette.background);
        let mut picker_bounds = 0..0;
        if width >= 6 && height >= 5 {
            let outer = usize::from(width);
            let inner = outer - 4;
            let header_lines = wrap_notice(&folder, outer - 2);
            let header_room = usize::from(height.saturating_sub(8)).min(header_lines.len());
            for (index, line) in header_lines.iter().take(header_room).enumerate() {
                let row = index as u16 + 1;
                frame.line(row, line, outer - 2, palette.foreground);
                if let Some(line) = &mut frame.rows[usize::from(row)] {
                    line.text_attribute = Attribute::Bold;
                    if index == 0 && line.text.starts_with(folder_icon) {
                        let icon = if plain || palette.accent == palette.foreground {
                            palette.artifact_colors().0
                        } else {
                            palette.accent
                        };
                        line.add_span(0..folder_icon.len(), icon, Attribute::Bold);
                    }
                }
            }
            if header_room > 0 {
                let row = header_room as u16 + 1;
                frame.line(
                    row,
                    &format!("{count} saved sessions here"),
                    outer - 2,
                    palette.dim_text(),
                );
                if let Some(line) = &mut frame.rows[usize::from(row)] {
                    line.text_attribute = muted_attribute;
                }
            }
            let top = if header_room > 0 {
                header_room as u16 + 3
            } else {
                0
            };
            let room = usize::from(height - top - 3)
                .saturating_sub(usize::from(!filter.is_empty()))
                .clamp(1, 10);
            let first = selected
                .saturating_sub(room / 2)
                .min(visible.len().saturating_sub(room));
            let rule = "─".repeat(outer - 2);
            frame.line_at(top, 0, &format!("╭{rule}╮"), outer, border);
            let mut rows = vec![(
                format!(
                    "{} continue which session?",
                    if accessible { "i" } else { "ⓘ" }
                ),
                Attribute::Bold,
                false,
                None,
            )];
            for (index, (label, _, hint)) in visible.iter().enumerate().skip(first).take(room) {
                let active = index == selected;
                let mark = if !active {
                    " "
                } else if accessible {
                    "->"
                } else {
                    "→"
                };
                let head = format!(" {mark} {label}  ");
                let hint_start = head.len();
                rows.push((
                    format!("{head}{hint}"),
                    Attribute::Reset,
                    active,
                    Some(hint_start),
                ));
            }
            if visible.is_empty() {
                rows.push((
                    format!("  no match for '{filter}'"),
                    Attribute::Dim,
                    false,
                    None,
                ));
            }
            if !filter.is_empty() {
                rows.push((format!("  Filter: {filter}"), Attribute::Dim, false, None));
            }
            let mut row = top + 1;
            for (text, attribute, active, hint_start) in rows {
                let color = if attribute == Attribute::Dim {
                    palette.dim_text()
                } else {
                    palette.foreground
                };
                frame.line_at(row, 2, &text, inner, color);
                if let Some(body) = &mut frame.rows[usize::from(row)] {
                    body.menu_border = Some((width - 1, border));
                    body.text_attribute = if attribute == Attribute::Dim {
                        muted_attribute
                    } else {
                        attribute
                    };
                    if !active
                        && let Some(start) = hint_start.filter(|start| *start < body.text.len())
                    {
                        body.add_span(start..body.text.len(), palette.dim_text(), muted_attribute);
                    }
                }
                if active {
                    frame.highlight(row, inner);
                }
                row += 1;
            }
            frame.line_at(row, 0, &format!("╰{rule}╯"), outer, border);
            picker_bounds = top..row + 1;
        }
        frame.paint(previous.as_ref(), &mut output)?;
        output.flush()?;
        previous = Some(frame);
        let step = match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => match (key.code, key.modifiers)
            {
                (KeyCode::Esc, _) | (KeyCode::Char('d'), KeyModifiers::CONTROL) => return Ok(None),
                (KeyCode::Enter, _) if !visible.is_empty() => {
                    return Ok(Some(visible[selected].1.clone()));
                }
                (KeyCode::Up, _) => -1,
                (KeyCode::Down, _) => 1,
                (KeyCode::Backspace, _) => {
                    filter.pop();
                    selected = 0;
                    0
                }
                (KeyCode::Char(ch), modifiers)
                    if !ch.is_control()
                        && !modifiers.intersects(
                            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                        ) =>
                {
                    filter.push(ch);
                    selected = 0;
                    0
                }
                _ => 0,
            },
            Event::Mouse(event) if mouse && picker_bounds.contains(&event.row) => {
                match event.kind {
                    MouseEventKind::ScrollUp => -1,
                    MouseEventKind::ScrollDown => 1,
                    _ => 0,
                }
            }
            _ => 0,
        };
        if step != 0 && !visible.is_empty() {
            selected = (selected as isize + step).rem_euclid(visible.len() as isize) as usize;
        }
    }
}

pub fn run(
    mut output: impl Write,
    workspace: Option<PathBuf>,
    resume: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    force_reduce_motion: bool,
    mut background: crate::background::Background,
) -> io::Result<()> {
    let directory = sessions::data_dir()?.join("sessions");
    let transcript = resume
        .as_deref()
        .map(|id| sessions::transcript(&directory, id))
        .transpose()?;
    let workspace = workspace
        .or_else(|| {
            transcript
                .as_ref()
                .map(|row| PathBuf::from(&row.session.sandbox))
                .filter(|path| path.is_dir())
        })
        .map_or_else(std::env::current_dir, Ok)?
        .canonicalize()?;
    let config = config::Config::load()?;
    let (active_provider, active_model) =
        active_connection(&config, provider.as_deref(), transcript.as_ref());
    let mut tool_output = HashMap::new();
    let mut live_tool_cards = HashMap::new();
    let mut live_tool_groups = HashMap::new();
    let previous_turns = transcript.as_ref().map_or(0, |row| row.previous_turns);
    let turn_note = transcript.as_ref().and_then(|row| row.turn_note.clone());
    let mut history = transcript.map_or_else(Vec::new, |row| {
        transcript_history(
            row,
            &mut tool_output,
            &mut live_tool_cards,
            &mut live_tool_groups,
            config.interface_flag("accessible_icons", false),
        )
    });
    if resume.is_none()
        && provider.is_none()
        && config
            .setting("provider")
            .as_str()
            .is_none_or(str::is_empty)
    {
        history.push((
            "ⓘ ".into(),
            "no provider yet - run /connect to add an API key".into(),
        ));
    }
    let mut input = Composer::default();
    seed_prompt_history(&mut input, &history);
    let theme = config
        .theme()
        .and_then(tui_theme::resolve)
        .unwrap_or("default");
    let pending_id = resume.is_none().then(|| uuid::Uuid::new_v4().to_string());
    let goal_footer = resume
        .as_deref()
        .and_then(|id| crate::goal::load(&workspace, id).ok().flatten())
        .and_then(|goal| goal.footer());
    let fixture_seed = std::env::var("EIRENE_STARTUP_SEED")
        .ok()
        .and_then(|seed| seed.parse().ok());
    let startup_seed = fixture_seed.unwrap_or_else(|| uuid::Uuid::new_v4().as_u128() as usize);
    let _locale = terminal_cells::Utf8Locale::enter().ok();
    let _process_menu = crate::process_menu::Directory::open().ok();
    let mut screen = Screen::open(&mut output)?;
    let accessible_icons = config.interface_flag("accessible_icons", false);
    let companion = Companion::new(&mut output, accessible_icons, config.companion_enabled())?;
    let (title_sender, title_results) = mpsc::channel();
    let mut chat = Chat {
        companion,
        startup_seed,
        fixture_seed,
        working_verb: WORKING_VERBS[0],
        preparing_prompt: false,
        art_effect: None,
        art_started: None,
        snow: None,
        rain_requested: false,
        storm: None,
        snow_sprites: SnowSprites::default(),
        snow_override: None,
        seasonal_effects: config.interface_flag("seasonal_effects", true),
        accessible_icons,
        directory,
        workspace,
        resume,
        pending_id,
        provider: provider.clone(),
        model,
        active_model,
        turn_note,
        session_opened: Instant::now(),
        previous_turns,
        live_usage: sessions::SessionUsage::default(),
        rate_limits: HashMap::new(),
        prompt_started: Instant::now(),
        prompt_activity: Instant::now(),
        reduce_motion: force_reduce_motion || config.reduce_motion(),
        force_reduce_motion,
        mode: Mode::from_config(&config),
        active_provider,
        history,
        tool_output,
        active_tools: HashMap::new(),
        live_tool_cards,
        live_tool_groups,
        approved_tools: Default::default(),
        full_access: false,
        sandbox_read_only: false,
        transcript_scroll: None,
        scrollbar_drag: None,
        chat_selection: None,
        markdown: Default::default(),
        input,
        slash_index: 0,
        slash_hidden: false,
        slash_scroll: None,
        connection_prompt: None,
        mcp_input: None,
        mcp_control: None,
        skill_prompt: None,
        skill_catalog: None,
        fast_badge: None,
        fast_enabled: config.fast_mode(),
        cancelled_prompt_rows: 0,
        updates: None,
        answer_row: None,
        shell_row: None,
        copilot_account: None,
        terminal_shell: None,
        shell_report: None,
        freeform_answer: None,
        question_options: None,
        follow_ups: VecDeque::new(),
        artifacts: crate::artifacts::list(None, "").unwrap_or_default(),
        artifact_library_indicator: false,
        goal_next: None,
        goal_footer,
        goal_running: false,
        paste: None,
        clipboard: String::new(),
        copy_feedback: None,
        draft_images: DraftImages::default(),
        composer_drag: false,
        recap_enabled: config.interface_flag("recap", true),
        recap_marks: HashMap::new(),
        recap_pending: false,
        recap_task: None,
        suggestion_enabled: config.interface_flag("prompt_suggest", false),
        suggestion_status: "Waiting for a completed reply",
        suggestion: String::new(),
        title_sender,
        title_results,
        suggestion_task: None,
        suggestion_exchange: None,
        picker: None,
        clear_deadline: None,
        aside: None,
        aside_updates: None,
        reference: None,
        diff: None,
        diff_offset: 0,
        diff_viewing: false,
        diff_read: None,
        diff_refresh: None,
        edit_config: false,
        detach_requested: false,
        restart_requested: false,
        update: None,
        domain_setup: None,
        entering_remote_domain: false,
        entering_remote_port: false,
        entering_remote_path: false,
        remote_scroll: None,
        remote_overlay_offset: 0,
        remote_aside_offset: 0,
        remote_diff_offset: 0,
        remote: None,
        remote_prompt: None,
        remote_device: None,
        remote_size: (80, 24),
        remote_notice: None,
        process_view: None,
        process_summary: None,
        background_idle: false,
        mouse_mode: MouseMode::from_config(&config),
        notifications: config.notifications(),
        palette: Palette::named(theme),
        theme: theme.to_owned(),
    };
    chat.refresh_fast_badge(&config);
    if !config.trusts(&chat.workspace) && !confirm_workspace(&mut output, &chat.workspace)? {
        return Ok(());
    }
    screen.native_paste = terminal_paste::supported_terminal();
    if screen.native_paste {
        execute!(output, Print(terminal_paste::ENABLE))?;
    }
    let mut screen = Some(screen);
    let mut native_paste = terminal_paste::Paste::default();
    let mut attachment_limit = config.attachment_limit();
    let skill_catalog = sessions::data_dir()
        .ok()
        .filter(|home| home.join("skills").is_dir() || home.join("plugins").is_dir())
        .map(|_| {
            let (send, receiver) = mpsc::channel();
            let workspace = chat.workspace.clone();
            std::thread::spawn(move || {
                let _ = send.send(crate::mcp::Bridge::skill_catalog(&workspace));
            });
            receiver
        });
    let mut frame = None;
    let mut mouse_captured = None;
    let mut working_tick = None;
    let mut shell_lighting = None;
    let mut pending_events = VecDeque::new();
    let mut process_refresh = Instant::now();
    let mut next_certificate_check = Instant::now();
    let mut next_remote_snapshot = Instant::now();
    chat.draw(&mut output, &mut frame, &mut mouse_captured)?;
    loop {
        if background.lost_terminal() {
            drop(chat.storm.take());
            let _ = chat.clear_slash_scroll(&mut output);
            let _ = chat.snow_sprites.clear(&mut output);
            let _ = chat.draft_images.clear(&mut output);
            drop(screen.take());
            background.detach()?;
        }
        let attached = background.poll()?;
        if attached {
            let mut current = Screen::open(&mut output)?;
            chat.companion
                .refresh_kitty(&mut output, chat.accessible_icons)?;
            current.native_paste = terminal_paste::supported_terminal();
            if current.native_paste {
                execute!(output, Print(terminal_paste::ENABLE))?;
            }
            screen = Some(current);
            frame = None;
            mouse_captured = None;
        }
        let mut repaint = attached
            | chat.receive()
            | chat.receive_question_options()
            | chat.receive_aside()
            | chat.poll_diff()
            | chat.poll_after_turn()
            | chat.poll_shell_report()
            | chat.poll_paste();
        if chat.remote.is_some() {
            let refresh = Instant::now() >= next_remote_snapshot;
            if refresh {
                next_remote_snapshot = Instant::now() + Duration::from_millis(350);
            }
            repaint |= chat.poll_remote(refresh);
        }
        if chat
            .copy_feedback
            .is_some_and(|(_, expires)| Instant::now() >= expires)
        {
            chat.copy_feedback = None;
            repaint = true;
        }
        if let Some(catalog) = &skill_catalog
            && let Ok(entries) = catalog.try_recv()
            && chat.skill_catalog.is_none()
        {
            chat.skill_catalog = Some(entries);
            repaint = true;
        }
        if native_paste.expire() {
            chat.history
                .push(("! ".into(), "Terminal clipboard request timed out".into()));
            repaint = true;
        }
        if chat.updates.is_none() {
            for (id, title) in chat.title_results.try_iter() {
                if sessions::name_untitled(&chat.directory, &id, &title).is_ok()
                    && let Some(remote) = &mut chat.remote
                    && remote.session == id
                    && let Ok(saved) = sessions::transcript(&chat.directory, &id)
                {
                    remote.title = saved.session.name;
                }
            }
        }
        if let Some(deadline) = chat.clear_deadline {
            if chat.updates.is_none() {
                chat.clear_deadline = None;
                chat.clear_session();
                repaint = true;
            } else if Instant::now() >= deadline {
                chat.clear_deadline = None;
                chat.history.push((
                    "ⓘ ".into(),
                    "it did not stop in time - press esc, then /clear again".into(),
                ));
                repaint = true;
            }
        }
        if chat.updates.is_none()
            && chat.picker.is_none()
            && let Some(prompt) = chat
                .goal_next
                .take()
                .or_else(|| chat.follow_ups.pop_front())
        {
            chat.start_prompt(prompt);
            repaint = true;
        }
        let snowfall = !chat.reduce_motion
            && chat.snow_override.unwrap_or_else(|| {
                chat.seasonal_effects
                    && chat.updates.is_none()
                    && crate::local_time::date(std::time::SystemTime::now())
                        .is_ok_and(|date| date.get(5..7) == Some("12"))
            });
        if snowfall != chat.snow.is_some() {
            chat.snow = snowfall.then(Snow::new);
            repaint = true;
        }
        let wait = if chat.updates.is_some() || chat.aside_updates.is_some() {
            Duration::from_millis(16)
        } else if chat.remote_device.is_some() {
            Duration::from_millis(25)
        } else if chat.art_started.is_some()
            || chat.suggestion_task.is_some()
            || chat.recap_task.is_some()
            || chat.shell_report.is_some()
            || chat.paste.is_some()
        {
            Duration::from_millis(41)
        } else if chat.snow.is_some() || chat.storm.is_some() {
            Duration::from_nanos(1_000_000_000 / 60)
        } else {
            Duration::from_millis(250)
        };
        let wait = chat.slash_scroll.as_ref().map_or(wait, |scroll| {
            if scroll.scrolling() {
                wait.min(scroll.next_step.saturating_duration_since(Instant::now()))
            } else {
                wait
            }
        });
        if Instant::now() >= process_refresh {
            let summary = crate::process_menu::summary();
            repaint |= chat.process_summary != summary;
            chat.process_summary = summary;
            process_refresh = Instant::now() + Duration::from_secs(1);
        }
        if let Some(view) = &mut chat.process_view {
            repaint |= view.refresh();
        }
        let event = if background.is_detached() {
            std::thread::sleep(wait);
            continue;
        } else if chat.paste.is_none() && !native_paste.reading() && !pending_events.is_empty() {
            pending_events.pop_front()
        } else if event::poll(wait)? {
            Some(event::read()?)
        } else {
            None
        };
        if let Some(mut event) = event {
            if screen.as_ref().is_some_and(|screen| screen.native_paste) {
                let images = chat.mcp_input.is_none()
                    && chat.connection_prompt.is_none()
                    && chat.picker.is_none()
                    && chat.freeform_answer.is_none();
                match native_paste.event(&event, images, attachment_limit) {
                    terminal_paste::Action::Pass => {}
                    terminal_paste::Action::Consumed => continue,
                    terminal_paste::Action::Request(request) => {
                        execute!(output, Print(request))?;
                        continue;
                    }
                    terminal_paste::Action::Text(text) => event = Event::Paste(text),
                    terminal_paste::Action::Image {
                        mime,
                        extension,
                        bytes,
                    } => {
                        let outcome = if chat.input.file_count() >= 10 {
                            Err(io::Error::other("attach up to 10 files per message"))
                        } else {
                            terminal_paste::store_image(mime, extension, &bytes)
                        };
                        match outcome {
                            Ok(file) => {
                                chat.input.attach(file);
                                chat.clear_suggestion();
                                chat.slash_hidden = false;
                            }
                            Err(error) => chat.history.push(("! ".into(), error.to_string())),
                        }
                        chat.draw(&mut output, &mut frame, &mut mouse_captured)?;
                        continue;
                    }
                    terminal_paste::Action::Warning(warning) => {
                        chat.history.push(("! ".into(), warning.into()));
                        chat.draw(&mut output, &mut frame, &mut mouse_captured)?;
                        continue;
                    }
                }
            }
            if (chat.paste.is_some() || native_paste.reading())
                && matches!(event, Event::Key(_) | Event::Paste(_) | Event::Mouse(_))
            {
                if matches!(&event, Event::Key(key) if key.code == KeyCode::Esc && key.kind != KeyEventKind::Release)
                {
                    chat.paste = None;
                    native_paste = terminal_paste::Paste::default();
                    pending_events.clear();
                } else {
                    pending_events.push_back(event);
                }
                continue;
            }
            if matches!(&event, Event::Paste(_))
                || matches!(&event, Event::Mouse(mouse) if matches!(mouse.kind, MouseEventKind::Down(_)))
                || matches!(&event, Event::Key(key) if key.kind != KeyEventKind::Release)
            {
                chat.companion.wake();
            }
            if matches!(&event, Event::Resize(..) | Event::Paste(_))
                || matches!(&event, Event::Key(key) if key.kind != KeyEventKind::Release)
            {
                repaint |= std::mem::take(&mut chat.cancelled_prompt_rows) > 1;
            }
            if matches!(&event, Event::Paste(_))
                || matches!(&event, Event::Mouse(event) if matches!(event.kind, MouseEventKind::Down(_)))
            {
                repaint |= chat.chat_selection.take().is_some();
            }
            let mut transcript_click = false;
            if let Event::Mouse(mouse) = &event
                && let Some(selection) = chat
                    .chat_selection
                    .as_mut()
                    .filter(|selection| selection.dragging)
                && matches!(
                    mouse.kind,
                    MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
                )
            {
                selection.extend(mouse.row, mouse.column);
                selection.dragging = matches!(mouse.kind, MouseEventKind::Drag(_));
                if selection.moved {
                    chat.draw(&mut output, &mut frame, &mut mouse_captured)?;
                    continue;
                }
                if !selection.dragging {
                    transcript_click = true;
                    chat.chat_selection = None;
                }
            }
            if mouse_captured == Some(true)
                && let Event::Mouse(mouse) = &event
                && let Some(view) = &frame
                && chat.scrollbar_mouse(view, mouse)
            {
                chat.draw(&mut output, &mut frame, &mut mouse_captured)?;
                continue;
            }
            if matches!(event, Event::Resize(..)) {
                chat.clear_slash_scroll(&mut output)?;
            }
            match event {
                Event::Key(key)
                    if key.kind != KeyEventKind::Release
                        && (matches!(key.code, KeyCode::Char('c' | 'C'))
                            && (key.modifiers.contains(KeyModifiers::CONTROL)
                                || cfg!(target_os = "macos")
                                    && key.modifiers.contains(KeyModifiers::SUPER))
                            || key.code == KeyCode::Insert
                                && key.modifiers == KeyModifiers::CONTROL)
                        && let Some(text) = chat.copy_selection() =>
                {
                    chat.copy_text(&mut output, text)?;
                    chat.chat_selection = None;
                    chat.input.clear_selection();
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release
                        && matches!(key.code, KeyCode::Char('c' | 'C'))
                        && key
                            .modifiers
                            .contains(KeyModifiers::CONTROL | KeyModifiers::SHIFT) => {}
                Event::Key(key)
                    if key.kind != KeyEventKind::Release
                        && key.code == KeyCode::Esc
                        && chat.chat_selection.take().is_some() =>
                {
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind == KeyEventKind::Press
                        && key.code == KeyCode::F(4)
                        && key.modifiers.is_empty() =>
                {
                    chat.chat_selection = None;
                    chat.scrollbar_drag = None;
                    let notice = if matches!(chat.mouse_mode, MouseMode::Terminal) {
                        chat.mouse_mode = MouseMode::Eirene;
                        "Mouse: Eirene. Drag to select and use Ctrl+C or Ctrl+Shift+C to copy. Hold Shift for terminal selection."
                    } else {
                        chat.mouse_mode = MouseMode::Terminal;
                        "Mouse: terminal selection. PageUp/PageDown scroll. F4 switches back."
                    };
                    chat.history.push(("ⓘ ".into(), notice.into()));
                    repaint = true;
                }
                Event::Mouse(mouse)
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && chat.picker.is_none()
                        && let Some((row, columns, id)) =
                            frame.as_ref().and_then(|view| view.artifact_hit.as_ref())
                        && mouse.row == *row
                        && columns.contains(&mouse.column) =>
                {
                    if let Some(id) = id {
                        chat.artifact_panel(id);
                    } else {
                        chat.artifact_command("");
                    }
                    repaint = true;
                }
                Event::Mouse(mouse)
                    if mouse_captured == Some(true)
                        && matches!(
                            mouse.kind,
                            MouseEventKind::Down(MouseButton::Left)
                                | MouseEventKind::Up(MouseButton::Left)
                        )
                        && let Some(view) = &frame
                        && view.overlay.is_none()
                        && view
                            .bottom_link
                            .as_ref()
                            .is_some_and(|link| link.hits(mouse.row, mouse.column)) =>
                {
                    if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                        chat.scroll_transcript(KeyCode::Char('e'), 0);
                        repaint = true;
                    }
                }
                Event::Mouse(mouse)
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && frame
                            .as_ref()
                            .is_some_and(|view| view.process_bar == Some(mouse.row))
                        && chat.picker.is_none() =>
                {
                    chat.open_processes();
                    repaint = true;
                }
                Event::Mouse(mouse)
                    if mouse_captured == Some(true)
                        && chat.picker.is_none()
                        && chat.reference.is_none()
                        && let Some(view) =
                            frame.as_ref().and_then(|frame| frame.composer_view)
                        && (mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && view.hit(mouse.row, mouse.column)
                            || chat.composer_drag
                                && matches!(
                                    mouse.kind,
                                    MouseEventKind::Drag(MouseButton::Left)
                                        | MouseEventKind::Up(MouseButton::Left)
                                )) =>
                {
                    let starting = mouse.kind == MouseEventKind::Down(MouseButton::Left);
                    chat.input.move_mouse(
                        view.point(&chat.input, mouse.row, mouse.column),
                        !starting || mouse.modifiers.contains(KeyModifiers::SHIFT),
                    );
                    chat.composer_drag = !matches!(mouse.kind, MouseEventKind::Up(_));
                    repaint = true;
                }
                Event::Mouse(mouse)
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                        && chat.companion.poke(
                            frame.as_ref().and_then(|view| view.companion),
                            mouse.column,
                            mouse.row,
                        ) =>
                {
                    repaint = true;
                }
                Event::Mouse(mouse)
                    if mouse_captured == Some(true)
                        && let Some(aside) = &mut chat.aside
                        && let Some(overlay) =
                            frame.as_ref().and_then(|view| view.overlay.as_ref())
                        && overlay.aside_colors.is_some()
                        && (aside.drag.is_some()
                            || ((overlay.top..overlay.top + overlay.body.len() as u16 + 2)
                                .contains(&mouse.row)
                                && (overlay.left..overlay.left + overlay.width)
                                    .contains(&mouse.column))) =>
                {
                    let close = mouse.row == overlay.top + 1
                        && (overlay.left + overlay.width - 5..overlay.left + overlay.width - 2)
                            .contains(&mouse.column);
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left)
                            if mouse.row <= overlay.top + 1 && !close =>
                        {
                            aside.drag = Some((mouse.column, mouse.row, overlay.left, overlay.top));
                        }
                        MouseEventKind::Drag(MouseButton::Left)
                        | MouseEventKind::Up(MouseButton::Left)
                            if let Some((x, y, left, top)) = aside.drag =>
                        {
                            aside.position = Some((
                                i32::from(left) + i32::from(mouse.column) - i32::from(x),
                                i32::from(top) + i32::from(mouse.row) - i32::from(y),
                            ));
                            if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                                aside.drag = None;
                            }
                        }
                        MouseEventKind::Up(MouseButton::Left) if close => chat.aside = None,
                        MouseEventKind::ScrollUp => {
                            chat.scroll_aside(KeyCode::Up)?;
                        }
                        MouseEventKind::ScrollDown => {
                            chat.scroll_aside(KeyCode::Down)?;
                        }
                        _ => {}
                    }
                    repaint = true;
                }
                Event::Mouse(mouse)
                    if mouse_captured == Some(true)
                        && let Some(overlay) =
                            frame.as_ref().and_then(|view| view.overlay.as_ref())
                        && (chat
                            .reference
                            .as_ref()
                            .is_some_and(|popup| popup.drag.is_some())
                            || (mouse.row >= overlay.top
                                && mouse.row < overlay.top + overlay.body.len() as u16 + 2
                                && (overlay.left..overlay.left + overlay.width)
                                    .contains(&mouse.column))) =>
                {
                    let close = mouse.row == overlay.top + 1
                        && (overlay.left + overlay.width - 5..overlay.left + overlay.width - 2)
                            .contains(&mouse.column);
                    if let Some(popup) = &mut chat.reference {
                        match mouse.kind {
                            MouseEventKind::Down(MouseButton::Left)
                                if mouse.row <= overlay.top + 1 && !close =>
                            {
                                popup.drag =
                                    Some((mouse.column, mouse.row, overlay.left, overlay.top));
                            }
                            MouseEventKind::Drag(MouseButton::Left)
                            | MouseEventKind::Up(MouseButton::Left)
                                if let Some((x, y, left, top)) = popup.drag =>
                            {
                                popup.position = Some((
                                    i32::from(left) + i32::from(mouse.column) - i32::from(x),
                                    i32::from(top) + i32::from(mouse.row) - i32::from(y),
                                ));
                                if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                                    popup.drag = None;
                                }
                                repaint = true;
                            }
                            MouseEventKind::Up(MouseButton::Left) if close => {
                                chat.reference = None;
                                repaint = true;
                            }
                            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                                let key = if mouse.kind == MouseEventKind::ScrollUp {
                                    KeyCode::Up
                                } else {
                                    KeyCode::Down
                                };
                                let (width, height) = terminal::size()?;
                                popup.scroll(key, width, height);
                                repaint = true;
                            }
                            _ => {}
                        }
                    }
                }
                Event::Mouse(mouse)
                    if mouse_captured == Some(true)
                        && let Some(view) = &frame
                        && view.diff_hit(mouse.column, mouse.row) =>
                {
                    if mouse.row == 0 {
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                            chat.diff_viewing = !chat.diff_viewing;
                        }
                    } else {
                        match mouse.kind {
                            MouseEventKind::ScrollUp => chat.scroll_diff(KeyCode::Up, 3, view),
                            MouseEventKind::ScrollDown => chat.scroll_diff(KeyCode::Down, 3, view),
                            MouseEventKind::Down(MouseButton::Left)
                                if mouse.column >= view.diff_controls =>
                            {
                                if mouse.row == 1 && mouse.column == view.width - 2 {
                                    chat.close_diff();
                                } else if let Some(path) = view.diff_ask.get(&mouse.row) {
                                    chat.ask_diff(path);
                                }
                            }
                            _ => {}
                        }
                    }
                    repaint = true;
                }
                Event::Mouse(mouse) if mouse_captured == Some(true) && chat.picker.is_some() => {
                    let key = match mouse.kind {
                        MouseEventKind::ScrollUp => Some(KeyCode::Up),
                        MouseEventKind::ScrollDown => Some(KeyCode::Down),
                        MouseEventKind::Up(MouseButton::Left) => {
                            if let Some((top, first, count)) =
                                frame.as_ref().and_then(|view| view.picker_options)
                                && let Some(index) = mouse
                                    .row
                                    .checked_sub(top)
                                    .map(usize::from)
                                    .filter(|index| *index < count)
                                && let Some(picker) = &mut chat.picker
                            {
                                picker.selected = first + index;
                                Some(KeyCode::Enter)
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    if let Some(key) = key {
                        chat.pick(key, mouse.modifiers);
                        repaint = true;
                    }
                }
                Event::Mouse(mouse)
                    if mouse_captured == Some(true)
                        && let Some(frame) = &frame =>
                {
                    if mouse.kind == MouseEventKind::Up(MouseButton::Left)
                        && frame.art.is_some_and(|(start, picture)| {
                            mouse
                                .row
                                .checked_sub(start)
                                .and_then(|row| picture.lines().nth(usize::from(row)))
                                .and_then(|line| {
                                    mouse
                                        .column
                                        .checked_sub(1)
                                        .and_then(|column| line.chars().nth(usize::from(column)))
                                })
                                .is_some_and(|glyph| glyph != ' ')
                        })
                    {
                        chat.art_effect = Some(chat.art_effect.map_or(Effect::Scan, Effect::next));
                        chat.art_started = Some(Instant::now());
                        continue;
                    }
                    let row = usize::from(mouse.row);
                    let in_transcript = (frame.transcript_top
                        ..frame.transcript_top + frame.transcript_rows)
                        .contains(&row);
                    if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                        chat.chat_selection = ChatSelection::start(frame, mouse.row, mouse.column);
                        repaint = true;
                    }
                    let action = match mouse.kind {
                        MouseEventKind::ScrollUp if in_transcript => Some(KeyCode::PageUp),
                        MouseEventKind::ScrollDown if in_transcript => Some(KeyCode::PageDown),
                        MouseEventKind::Up(MouseButton::Left)
                            if transcript_click
                                && let Some(target) =
                                    frame.markdown_link(mouse.row, mouse.column) =>
                        {
                            if let Err(error) = open_chat_link(target, &chat.workspace) {
                                chat.history
                                    .push(("ⓘ ".into(), format!("Could not open link: {error}")));
                            }
                            repaint = true;
                            None
                        }
                        MouseEventKind::Up(MouseButton::Left)
                            if row == frame.transcript_top
                                && let Some(target) = frame.prompt_jump
                                && let Some(scroll) = &mut chat.transcript_scroll =>
                        {
                            scroll.rows_back = target;
                            repaint = true;
                            None
                        }
                        MouseEventKind::Up(MouseButton::Left)
                            if let Some(index) = frame.tool_links.get(&row)
                                && let Some(group) = chat.live_tool_groups.get_mut(index) =>
                        {
                            if group.auto || group.rows.len() > 6 {
                                group.open = !group.open;
                                repaint = true;
                            }
                            None
                        }
                        MouseEventKind::Up(MouseButton::Left)
                            if let Some(index) = frame.tool_links.get(&row)
                                && let Some(card) = chat.live_tool_cards.get_mut(index) =>
                        {
                            if card.standalone.expanded.is_some() {
                                card.open = !card.open;
                                repaint = true;
                            }
                            None
                        }
                        MouseEventKind::Up(MouseButton::Left)
                            if let Some(index) = frame.tool_links.get(&row)
                                && let Some(output) = chat.tool_output.get(index) =>
                        {
                            chat.reference = Some(ReferencePopup {
                                title: "Tool output".into(),
                                body: if output.is_empty() {
                                    "No output".into()
                                } else {
                                    output.clone()
                                },
                                offset: 0,
                                position: None,
                                drag: None,
                            });
                            repaint = true;
                            None
                        }
                        _ => None,
                    };
                    if let Some(action) = action {
                        chat.scroll_transcript(action, 2);
                        repaint = true;
                    }
                }
                Event::Resize(_, _) => {
                    chat.companion.resized();
                    chat.chat_selection = None;
                    chat.composer_drag = false;
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release
                        && (key.code == KeyCode::BackTab
                            || key.code == KeyCode::Tab
                                && key.modifiers == KeyModifiers::SHIFT) =>
                {
                    chat.set_mode(chat.mode.next());
                    repaint = true;
                }
                Event::Paste(text) if chat.mcp_input.is_some() => {
                    let prompt = chat.mcp_input.as_mut().expect("MCP prompt is open");
                    let text = text.replace("\r\n", "\n").replace('\r', "\n");
                    prompt.input.insert(crate::terminal_text(&text).chars());
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release && chat.mcp_input.is_some() =>
                {
                    chat.edit_mcp_input(key.code, key.modifiers);
                    repaint = true;
                }
                Event::Paste(text) if chat.connection_prompt.is_some() => {
                    if let Some(prompt) = &mut chat.connection_prompt {
                        if prompt.provider.is_none() {
                            let text = text.replace("\r\n", "\n").replace('\r', "\n");
                            prompt.input.extend(
                                text.chars()
                                    .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t')),
                            );
                        } else if !text.chars().any(char::is_control) {
                            prompt.input.push_str(&text);
                        }
                    }
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release && chat.connection_prompt.is_some() =>
                {
                    chat.edit_connection(key.code, key.modifiers);
                    repaint = true;
                }
                Event::Paste(text) if chat.picker.is_some() => {
                    if let Some(picker) = &mut chat.picker {
                        picker
                            .filter
                            .extend(text.chars().filter(|ch| !ch.is_control()));
                        picker.selected = 0;
                    }
                    chat.preview_picker();
                    repaint = true;
                }
                Event::Paste(text)
                    if chat.picker.is_none()
                        && !frame.as_ref().is_some_and(|view| view.diff_full) =>
                {
                    if chat.freeform_answer.is_some() {
                        chat.input.insert(safe_paste(&text).chars());
                    } else {
                        chat.paste_input(Some(text));
                    }
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release
                        && key.code == KeyCode::Esc
                        && chat.aside.is_some() =>
                {
                    chat.aside = None;
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release
                        && matches!(key.code, KeyCode::Up | KeyCode::Down)
                        && chat.scroll_aside(key.code)? =>
                {
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release
                        && let Some(popup) = chat.reference.as_ref()
                        && (key.code == KeyCode::Esc
                            || matches!(
                                key.code,
                                KeyCode::Up
                                    | KeyCode::Down
                                    | KeyCode::PageUp
                                    | KeyCode::PageDown
                                    | KeyCode::Home
                                    | KeyCode::End
                            ) && frame.as_ref().is_some_and(|view| {
                                popup.overflows(view.width, view.rows.len() as u16)
                            })) =>
                {
                    if key.code == KeyCode::Esc {
                        chat.reference = None;
                    } else if let Some(popup) = &mut chat.reference {
                        let (width, height) = terminal::size()?;
                        popup.scroll(key.code, width, height);
                    }
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release
                        && key.code == KeyCode::F(5)
                        && frame
                            .as_ref()
                            .is_some_and(|view| view.diff_toggle.is_some()) =>
                {
                    chat.diff_viewing = !chat.diff_viewing;
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release
                        && let Some(view) = &frame
                        && view.diff_full =>
                {
                    match key.code {
                        KeyCode::Esc => chat.diff_viewing = false,
                        KeyCode::Enter => {
                            if let Some((_, path)) =
                                view.diff_ask.iter().min_by_key(|(row, _)| *row)
                            {
                                chat.ask_diff(path);
                            }
                        }
                        code => chat.scroll_diff(code, 1, view),
                    }
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release && chat.process_view.is_some() =>
                {
                    if key.code == KeyCode::Esc {
                        chat.process_view = None;
                    } else if let Some(view) = &mut chat.process_view {
                        view.key(key.code);
                    }
                    repaint = true;
                }
                Event::Key(key)
                    if key.kind != KeyEventKind::Release
                        && key.code == KeyCode::Char('e')
                        && key.modifiers == KeyModifiers::CONTROL
                        && chat.transcript_scroll.is_some() =>
                {
                    chat.scroll_transcript(key.code, 0);
                    repaint = true;
                }
                Event::Key(key) if key.kind != KeyEventKind::Release && chat.picker.is_some() => {
                    chat.pick(key.code, key.modifiers);
                    repaint = true;
                }
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    chat.chat_selection = None;
                    match (key.code, key.modifiers) {
                        (KeyCode::F(1), KeyModifiers::NONE) => {
                            chat.open_help();
                        }
                        (KeyCode::Char('p'), KeyModifiers::CONTROL)
                            if chat.mcp_control.is_none()
                                && chat.reference.is_none()
                                && chat.aside.is_none() =>
                        {
                            chat.set_after_turn(
                                Feature::Suggestion,
                                !chat.suggestion_enabled,
                                true,
                            );
                        }
                        (KeyCode::Char('k'), KeyModifiers::CONTROL) => {
                            chat.reference = Some(ReferencePopup::new(true, false));
                        }
                        (KeyCode::Char('o'), KeyModifiers::CONTROL) => {
                            if let Some((_, group)) = chat
                                .live_tool_groups
                                .iter_mut()
                                .filter(|(_, group)| group.auto)
                                .max_by_key(|(row, _)| *row)
                            {
                                group.open = !group.open;
                            }
                        }
                        (KeyCode::F(2), KeyModifiers::NONE) if chat.updates.is_none() => {
                            chat.open_models();
                        }
                        (KeyCode::F(3), KeyModifiers::NONE) if chat.updates.is_none() => {
                            chat.open_sessions("");
                        }
                        (KeyCode::Char('t'), KeyModifiers::CONTROL)
                            if chat.mcp_control.is_none() =>
                        {
                            chat.open_themes()
                        }
                        (KeyCode::Char('d' | 'c'), KeyModifiers::CONTROL)
                            if chat.updates.is_none() =>
                        {
                            break;
                        }
                        (KeyCode::Esc, _)
                            if chat.entering_remote_domain
                                || chat.entering_remote_port
                                || chat.entering_remote_path =>
                        {
                            chat.entering_remote_domain = false;
                            chat.entering_remote_port = false;
                            chat.entering_remote_path = false;
                            chat.input.take();
                        }
                        (KeyCode::Esc, _) if chat.freeform_answer.is_some() => {
                            chat.freeform_answer = None;
                            chat.companion.asked = false;
                        }
                        (KeyCode::Esc, _) if chat.input.is_shell() => chat.input.leave_shell(),
                        (KeyCode::Esc, _) if !chat.slash_choices().is_empty() => {
                            chat.slash_hidden = true;
                        }
                        (KeyCode::Esc, _)
                            if chat.diff.is_none()
                                && chat.diff_read.is_some()
                                && chat.updates.is_none() =>
                        {
                            chat.close_diff();
                        }
                        (KeyCode::Esc, _) if chat.input.clear_selection() => {}
                        (KeyCode::Esc, _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                            if chat.mcp_control.is_some() {
                                chat.send_mcp(serde_json::json!({"cancel": true}));
                            } else if let Some(active) = &chat.updates {
                                active.cancellation.cancel();
                            }
                        }
                        (KeyCode::Enter, KeyModifiers::SHIFT | KeyModifiers::ALT) => {
                            chat.input.insert(['\n'])
                        }
                        (KeyCode::Enter, KeyModifiers::NONE)
                            if chat.input.newline_after_backslash() => {}
                        (KeyCode::Char('v' | 'V'), modifiers)
                            if chat.freeform_answer.is_none()
                                && modifiers.intersects(
                                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                                ) =>
                        {
                            chat.paste_input(None);
                        }
                        (KeyCode::Char('x'), KeyModifiers::CONTROL) => {
                            if let Some(text) = chat.input.selected_text() {
                                chat.copy_text(&mut output, text)?;
                                chat.input.delete();
                            }
                        }
                        (KeyCode::Enter, _) if chat.freeform_answer.is_some() => {
                            let text = chat.input.take();
                            if !text.trim().is_empty()
                                && let Some(answer) = chat.freeform_answer.take()
                            {
                                chat.companion.asked = false;
                                let _ = answer.send(Some(text));
                            }
                        }
                        (KeyCode::Tab | KeyCode::Right, KeyModifiers::NONE)
                            if chat.input.is_empty()
                                && chat.mcp_control.is_none()
                                && !chat.suggestion.is_empty() =>
                        {
                            let suggestion = std::mem::take(&mut chat.suggestion);
                            chat.input.insert(suggestion.chars());
                            chat.suggestion_status = "Copied to input";
                        }
                        (KeyCode::Tab, _) if chat.complete_slash() => {}
                        (KeyCode::Enter, _)
                            if chat.mcp_control.is_none() && chat.input.is_command("/rain") =>
                        {
                            chat.submit();
                        }
                        (KeyCode::Enter, _) if chat.input.is_command("/btw") => {
                            chat.complete_slash();
                        }
                        (KeyCode::Enter, _) if chat.input.starts_with_command("/btw") => {
                            chat.submit();
                        }
                        (KeyCode::Enter, _) if chat.selected_slash() == Some("/btw") => {
                            chat.complete_slash();
                        }
                        (KeyCode::Enter, _)
                            if chat.mcp_control.is_none()
                                && (chat.input.is_command("/agents")
                                    || chat.input.starts_with_command("/agents")
                                    || chat.selected_slash() == Some("/agents")
                                    || ["/bg", "/ps", "/remote-control", "/rc"]
                                        .into_iter()
                                        .any(|command| {
                                            chat.input.is_command(command)
                                                || chat.input.starts_with_command(command)
                                                || chat.selected_slash() == Some(command)
                                        })
                                    || chat.input.is_command("/companion")
                                    || chat.input.starts_with_command("/companion")
                                    || chat.selected_slash() == Some("/companion")) =>
                        {
                            chat.complete_slash();
                            chat.submit();
                        }
                        (KeyCode::Enter, _)
                            if chat.mcp_control.is_none()
                                && chat.updates.is_some()
                                && (chat.input.is_command("/permissions")
                                    || chat.input.starts_with_command("/permissions")
                                    || chat.selected_slash() == Some("/permissions")) =>
                        {
                            chat.input.take();
                            chat.history.push((
                                "! ".into(),
                                "stop the current turn before changing permissions".into(),
                            ));
                        }
                        (KeyCode::Enter, _)
                            if chat.mcp_control.is_none()
                                && chat.updates.is_some()
                                && (chat.input.is_command("/mcp")
                                    || chat.input.starts_with_command("/mcp")) =>
                        {
                            chat.input.take();
                            chat.history.push((
                                "! ".into(),
                                "finish or stop the current turn before changing MCP servers"
                                    .into(),
                            ));
                        }
                        (KeyCode::Enter, _) if chat.input.is_shell() => {
                            chat.submit_shell();
                        }
                        (KeyCode::Enter, _)
                            if chat.input.is_command("/goal")
                                || chat.input.starts_with_command("/goal") =>
                        {
                            let input = chat.input.take_draft().text;
                            if let Some(args) = crate::goal::args(input.trim()) {
                                chat.goal(args);
                            }
                        }
                        (KeyCode::Enter, _) if chat.updates.is_none() => {
                            chat.complete_slash();
                            if !chat.submit() {
                                break;
                            }
                        }
                        (KeyCode::Enter, _)
                            if chat.mcp_control.is_none()
                                && chat.input.is_command("/clear")
                                && chat.clear_deadline.is_none() =>
                        {
                            chat.input.take();
                            chat.input.remember("/clear");
                            chat.request_clear();
                        }
                        (KeyCode::Enter, _)
                            if chat.answer_row.is_some()
                                && chat.clear_deadline.is_none()
                                && chat.input.is_plain_prompt() =>
                        {
                            let prompt = chat.input.take_draft();
                            chat.input.remember(&prompt.text);
                            chat.follow_ups.push_back(prompt);
                        }
                        (key @ (KeyCode::Backspace | KeyCode::Delete), modifiers) => {
                            chat.slash_hidden = false;
                            chat.input.erase(
                                if key == KeyCode::Backspace { -1 } else { 1 },
                                modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT),
                            );
                        }
                        (key @ (KeyCode::Left | KeyCode::Right), modifiers) => {
                            chat.input.horizontal(
                                if key == KeyCode::Left { -1 } else { 1 },
                                modifiers.contains(KeyModifiers::SHIFT),
                                modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT),
                            );
                        }
                        (KeyCode::Up, KeyModifiers::NONE) if chat.move_slash(-1) => {}
                        (KeyCode::Down, KeyModifiers::NONE) if chat.move_slash(1) => {}
                        (key @ (KeyCode::Up | KeyCode::Down), modifiers) => {
                            let (width, _) = terminal::size()?;
                            let width = frame
                                .as_ref()
                                .and_then(|view| view.dock_start)
                                .unwrap_or(width);
                            let delta = if key == KeyCode::Up { -1 } else { 1 };
                            chat.slash_hidden |= if modifiers.contains(KeyModifiers::SHIFT) {
                                chat.input.vertical(composer_width(width), delta, true)
                            } else {
                                chat.input.move_vertical(composer_width(width), delta)
                            };
                        }
                        (KeyCode::PageUp | KeyCode::PageDown | KeyCode::Char('e'), _)
                            if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown)
                                || key.modifiers == KeyModifiers::CONTROL =>
                        {
                            let page = frame
                                .as_ref()
                                .map_or(1, |frame| frame.transcript_rows.saturating_sub(2).max(1));
                            chat.scroll_transcript(key.code, page);
                        }
                        (key @ (KeyCode::Home | KeyCode::End), modifiers) => {
                            chat.input.line_edge(
                                key == KeyCode::End,
                                modifiers.contains(KeyModifiers::SHIFT),
                            );
                        }
                        (KeyCode::Char('a'), KeyModifiers::CONTROL) => chat.input.home(),
                        (KeyCode::Char('w'), KeyModifiers::CONTROL) => chat.input.erase(-1, true),
                        (KeyCode::F(6), KeyModifiers::NONE) => chat.input.select_line(),
                        (KeyCode::F(7), KeyModifiers::NONE) => chat.input.select_all(),
                        (KeyCode::Char(ch), modifiers)
                            if !ch.is_control()
                                && !modifiers
                                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            chat.slash_hidden = false;
                            chat.input.insert([ch]);
                        }
                        _ => {}
                    }
                    repaint = true;
                }
                _ => {}
            }
        }
        if !chat.input.is_empty() && (!chat.suggestion.is_empty() || chat.suggestion_task.is_some())
        {
            chat.clear_suggestion();
            repaint = true;
        }
        if chat.restart_requested {
            break;
        }
        if let Some(update) = &chat.update {
            match update.try_recv() {
                Ok(result) => {
                    let entry = match result {
                        Ok(crate::update::Status::Message(message)) => ("ⓘ ".into(), message),
                        Err(error) => ("! ".into(), format!("/update: {error}")),
                    };
                    chat.history.push(entry);
                    chat.update = None;
                    repaint = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    chat.history
                        .push(("! ".into(), "/update stopped unexpectedly".into()));
                    chat.update = None;
                    repaint = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some((_, setup)) = &chat.domain_setup {
            match setup.try_recv() {
                Ok(result) => {
                    if let Err(error) = &result {
                        chat.history.push(("! ".into(), error.to_string()));
                    } else if let Ok(message) = result
                        && !message.is_empty()
                    {
                        chat.history.push(("ⓘ ".into(), message));
                    }
                    chat.domain_setup = None;
                    repaint = true;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    chat.domain_setup = None;
                    chat.history
                        .push(("! ".into(), "Certificate check stopped unexpectedly".into()));
                    repaint = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if chat.domain_setup.is_none() && Instant::now() >= next_certificate_check {
            next_certificate_check = Instant::now() + Duration::from_secs(24 * 60 * 60);
            let (send, receive) = mpsc::channel();
            chat.domain_setup = Some((false, receive));
            std::thread::spawn(move || {
                let result = crate::remote_tls::renew().map(|_| String::new());
                let _ = send.send(result);
            });
        }
        if std::mem::take(&mut chat.detach_requested) {
            let result = (|| {
                let id = chat
                    .resume
                    .as_ref()
                    .or(chat.pending_id.as_ref())
                    .ok_or_else(|| io::Error::other("no session to detach"))?;
                if chat.resume.is_none() && chat.updates.is_none() {
                    sessions::PromptSession::ensure_saved(&chat.directory, id, &chat.workspace)?;
                    chat.resume = chat.pending_id.take();
                }
                let id = chat.resume.as_ref().or(chat.pending_id.as_ref()).unwrap();
                background.prepare(id)?;
                chat.clear_slash_scroll(&mut output)?;
                chat.draft_images.clear(&mut output)?;
                chat.companion.clear(&mut output)?;
                chat.snow_sprites.clear(&mut output)?;
                drop(screen.take());
                if let Some(id) = chat.resume.as_ref().or(chat.pending_id.as_ref()) {
                    let _ = sessions::write_resume_hint(&mut output, id);
                }
                if let Err(error) = background.detach() {
                    screen = Some(Screen::open(&mut output)?);
                    return Err(error);
                }
                native_paste = terminal_paste::Paste::default();
                pending_events.clear();
                frame = None;
                mouse_captured = None;
                Ok::<(), io::Error>(())
            })();
            match result {
                Ok(()) => continue,
                Err(error) => {
                    chat.history.push(("! ".into(), error.to_string()));
                    repaint = true;
                }
            }
        }
        if let Some((command, session)) = chat.terminal_shell.take() {
            chat.clear_slash_scroll(&mut output)?;
            chat.draft_images.clear(&mut output)?;
            chat.companion.clear(&mut output)?;
            chat.snow_sprites.clear(&mut output)?;
            drop(screen.take());
            let mut terminal_output = io::stdout();
            writeln!(terminal_output, "$ {command}")?;
            let result =
                crate::user_shell::run_in_terminal(&command, &chat.workspace, &mut terminal_output);
            let mut current = Screen::open(&mut output)?;
            current.native_paste = terminal_paste::supported_terminal();
            if current.native_paste {
                execute!(output, Print(terminal_paste::ENABLE))?;
            }
            screen = Some(current);
            native_paste = terminal_paste::Paste::default();
            frame = None;
            mouse_captured = None;
            let saved = session.save_user_shell(&command, &result);
            chat.finish_shell(&command, result, saved);
            repaint = true;
        }
        if let Some(action) = chat.copilot_account.take() {
            let needs_terminal = !matches!(action, crate::copilot::AccountAction::Use(_));
            let result = if needs_terminal {
                chat.clear_slash_scroll(&mut output)?;
                chat.draft_images.clear(&mut output)?;
                chat.companion.clear(&mut output)?;
                chat.snow_sprites.clear(&mut output)?;
                drop(screen.take());
                let result = action.run();
                let mut current = Screen::open(&mut output)?;
                current.native_paste = terminal_paste::supported_terminal();
                if current.native_paste {
                    execute!(output, Print(terminal_paste::ENABLE))?;
                }
                screen = Some(current);
                native_paste = terminal_paste::Paste::default();
                frame = None;
                mouse_captured = None;
                result
            } else {
                action.run()
            };
            match result {
                Ok(true) => {
                    chat.open_models_for(Some("copilot".into()), config::ConnectionDraft::default())
                }
                Ok(false) => {
                    if chat
                        .provider
                        .as_deref()
                        .and_then(ollama::Protocol::parse)
                        .or_else(|| chat.active_provider.and_then(ollama::Protocol::parse))
                        == Some(ollama::Protocol::Copilot)
                    {
                        chat.provider = Some("ollama-local".into());
                        chat.active_provider = None;
                        chat.model = None;
                        chat.active_model = None;
                    }
                    if let Ok(config) = config::Config::load() {
                        chat.refresh_fast_badge(&config);
                    }
                    chat.history.push((
                        "ⓘ ".into(),
                        "signed out of the active GitHub Copilot account".into(),
                    ));
                }
                Err(error) => chat.history.push(("! ".into(), error.to_string())),
            }
            repaint = true;
        }
        if std::mem::take(&mut chat.edit_config) {
            chat.clear_slash_scroll(&mut output)?;
            chat.snow_sprites.clear(&mut output)?;
            if screen.as_ref().is_some_and(|screen| screen.native_paste) {
                execute!(output, Print(terminal_paste::DISABLE))?;
            }
            if chat.open_config_editor(&mut output)? {
                frame = None;
                mouse_captured = None;
            }
            if screen.as_ref().is_some_and(|screen| screen.native_paste) {
                execute!(output, Print(terminal_paste::ENABLE))?;
                if let Ok(config) = config::Config::load() {
                    attachment_limit = config.attachment_limit();
                }
            }
            repaint = true;
        }
        if let Some(started) = chat.art_started {
            if chat
                .art_effect
                .is_some_and(|effect| effect_tick(started) > effect.span())
            {
                chat.art_started = None;
            }
            repaint = true;
        }
        if let Some(scroll) = &mut chat.slash_scroll
            && scroll.scrolling()
            && Instant::now() >= scroll.next_step
        {
            scroll.offset += 1;
            scroll.next_step = Instant::now() + SLASH_SCROLL_STEP / scroll.pixels_per_cell();
            repaint = true;
        }
        if let Some(storm) = &mut chat.storm {
            if let Some(status) = storm.status()? {
                if !status.success() {
                    chat.history.push((
                        "! ".into(),
                        format!("Thunderstorm renderer exited with {status}"),
                    ));
                }
                chat.storm = None;
                repaint = true;
            } else {
                repaint |= storm.refresh();
            }
        }
        repaint |= chat.snow.is_some();
        if chat.companion.supported() && !chat.accessible_icons {
            repaint |= chat.draft_images.sync(&chat.input.image_ids());
        }
        let tick = chat.answer_row.map(|_| chat.working_tick());
        repaint |= working_tick != tick;
        working_tick = tick;
        let lighting = chat.shell_lighting();
        repaint |= shell_lighting != lighting;
        shell_lighting = lighting;
        let (width, height) = terminal::size()?;
        if let Some(view) = &frame {
            repaint |=
                chat.companion_placement(width, height, view.composer_border) != view.companion;
        }
        if repaint
            || frame
                .as_ref()
                .is_some_and(|view| (view.width, view.rows.len()) != (width, usize::from(height)))
        {
            chat.draw(&mut output, &mut frame, &mut mouse_captured)?;
        }
    }
    chat.clear_slash_scroll(&mut output)?;
    chat.snow_sprites.clear(&mut output)?;
    chat.draft_images.clear(&mut output)?;
    chat.companion.clear(&mut output)?;
    if chat.restart_requested {
        drop(screen.take());
        drop(background);
        crate::process_menu::stop_all()?;
        return crate::update::restart(
            &chat.workspace,
            chat.resume.as_deref(),
            chat.provider.as_deref(),
            chat.model.as_deref(),
            chat.force_reduce_motion,
        );
    }
    if screen.take().is_some() {
        let id = match (&chat.resume, &chat.pending_id) {
            (Some(id), _) => id,
            (None, Some(id)) => {
                sessions::PromptSession::ensure_saved(&chat.directory, id, &chat.workspace)?;
                id
            }
            (None, None) => return Ok(()),
        };
        sessions::write_resume_hint(&mut output, id)?;
    }
    Ok(())
}

fn draw_trust_portrait(frame: &mut Frame, width: u16, height: u16) {
    const PIXELS: &[u8; 256 * 256] = include_bytes!("trust-portrait.gray");
    let columns = usize::from(width.saturating_sub(4).min(height.saturating_mul(2)));
    if columns == 0 {
        return;
    }
    let rows = usize::from(height).min(columns.div_ceil(2));
    let contour = |row: &[u8]| {
        let start = row.iter().position(|&pixel| pixel != 0).unwrap_or(256);
        let end = row
            .iter()
            .rposition(|&pixel| pixel != 0)
            .map_or(0, |index| index + 1);
        start..end
    };
    for y in 0..rows {
        let top = &PIXELS[(y * 256 / rows) * 256..][..256];
        let bottom = &PIXELS[((2 * y + 1) * 256 / (2 * rows)) * 256..][..256];
        let top_contour = contour(top);
        let bottom_contour = contour(bottom);
        let mut text = String::new();
        let mut foregrounds = Vec::with_capacity(columns);
        for x in 0..columns {
            let x = x * 256 / columns;
            let pixel = match (top_contour.contains(&x), bottom_contour.contains(&x)) {
                (true, true) => Some(('█', top[x].midpoint(bottom[x]))),
                (true, false) => Some(('▀', top[x])),
                (false, true) => Some(('▄', bottom[x])),
                (false, false) => None,
            };
            let (glyph, color) = pixel.map_or((' ', Color::Reset), |(glyph, gray)| {
                (
                    glyph,
                    Color::Rgb {
                        r: gray,
                        g: gray,
                        b: gray,
                    },
                )
            });
            text.push(glyph);
            foregrounds.push(color);
        }
        let row = (usize::from(height) - rows) / 2 + y;
        frame.line_at(
            row as u16,
            (width - columns as u16) / 2,
            &text,
            columns,
            Color::Reset,
        );
        frame.rows[row].as_mut().expect("portrait row").foregrounds = foregrounds;
    }
}

fn confirm_workspace(output: &mut impl Write, workspace: &std::path::Path) -> io::Result<bool> {
    let mut previous = None;
    let mut accept = true;
    loop {
        let (width, height) = terminal::size()?;
        let mut frame = Frame::new(width, height, Color::Reset);
        if width >= 8 && height >= 12 {
            let columns = usize::from(width - 2);
            let picker_top = height - 6;
            let explanation = wrap_notice(
                "Eirene can read and edit files and run commands here. Only continue if you trust this workspace. Your choice is remembered for this path on future launches.",
                columns,
            );
            let visible = explanation
                .len()
                .min(usize::from(picker_top.saturating_sub(6)));
            let portrait_height = picker_top.saturating_sub(visible as u16 + 6);
            draw_trust_portrait(&mut frame, width, portrait_height);
            for (row, label) in [
                (portrait_height + 1, "Trust this workspace?".into()),
                (portrait_height + 3, workspace.to_string_lossy()),
            ] {
                frame.line(row, &label, columns, Color::Reset);
                frame.rows[usize::from(row)]
                    .as_mut()
                    .expect("trust label")
                    .text_attribute = Attribute::Bold;
            }
            for (index, line) in explanation.iter().take(visible).enumerate() {
                let row = portrait_height + index as u16 + 5;
                frame.line(row, line, columns, Color::Reset);
                frame.rows[usize::from(row)]
                    .as_mut()
                    .expect("trust explanation")
                    .text_attribute = Attribute::Bold;
            }
            let border = "─".repeat(columns);
            frame.line_at(
                picker_top,
                0,
                &format!("╭{border}╮"),
                usize::from(width),
                Color::Reset,
            );
            frame.line_at(
                height - 2,
                0,
                &format!("╰{border}╯"),
                usize::from(width),
                Color::Reset,
            );
            let inner = columns.saturating_sub(2);
            let yes = if accept {
                " → Yes, trust this workspace  continue"
            } else {
                "   Yes, trust this workspace  continue"
            };
            let no = if accept {
                "   No, exit Eirene"
            } else {
                " → No, exit Eirene"
            };
            for (index, text) in ["ⓘ Continue?", yes, no].into_iter().enumerate() {
                let row = picker_top + 1 + index as u16;
                frame.line_at(row, 2, text, inner, Color::Reset);
                let body = frame.rows[usize::from(row)].as_mut().expect("trust choice");
                body.menu_border = Some((width - 1, Color::Reset));
                if index == 0 {
                    body.text_attribute = Attribute::Bold;
                } else if (index == 1) == accept {
                    frame.highlight(row, inner);
                }
            }
        } else if width >= 8 && height >= 6 {
            let columns = usize::from(width - 2);
            frame.line(1, "Trust this workspace?", columns, Color::Reset);
            frame.line(2, &workspace.to_string_lossy(), columns, Color::Reset);
            frame.line(
                height - 3,
                "Yes, trust this workspace",
                columns,
                Color::Reset,
            );
            frame.line(height - 2, "No, exit Eirene", columns, Color::Reset);
            frame.highlight(if accept { height - 3 } else { height - 2 }, columns);
        }
        frame.paint(previous.as_ref(), &mut *output)?;
        execute!(output, MoveTo(0, 0))?;
        previous = Some(frame);
        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            match (key.code, key.modifiers) {
                (KeyCode::Up | KeyCode::Home, _) => accept = true,
                (KeyCode::Down | KeyCode::End, _) => accept = false,
                (KeyCode::Enter, _) if accept => {
                    config::Config::trust(workspace)?;
                    return Ok(true);
                }
                (KeyCode::Enter | KeyCode::Esc, _)
                | (KeyCode::Char('c' | 'd'), KeyModifiers::CONTROL) => return Ok(false),
                _ => {}
            }
        }
    }
}

impl Chat {
    fn show_question(
        &mut self,
        title: String,
        choices: Vec<String>,
        freeform: bool,
        answer: Option<mpsc::Sender<Option<String>>>,
        plan_question: bool,
    ) {
        let mut results: Vec<_> = choices
            .into_iter()
            .enumerate()
            .map(|(index, choice)| {
                let key = if plan_question && index == 0 {
                    "recommended".into()
                } else {
                    index.to_string()
                };
                (choice, key)
            })
            .collect();
        if freeform || plan_question {
            let label = if plan_question {
                "Write my own answer"
            } else {
                "chat about this"
            };
            results.push((label.into(), "freeform".into()));
        }
        if !results.is_empty() {
            self.clear_suggestion();
            self.companion.wake();
            self.companion.asked = true;
            self.picker = Some(Picker {
                kind: PickKind::Question(answer),
                title,
                results,
                selected: 0,
                filter: String::new(),
            });
        }
    }

    fn offer_question_options(&mut self, provider: &'static str) {
        if self.mode == Mode::Auto
            || !self.follow_ups.is_empty()
            || !self.input.is_empty()
            || self.picker.is_some()
            || self.clear_deadline.is_some()
        {
            return;
        }
        let Some(reply) = self
            .answer_row
            .map(|row| self.history[row].1.as_str())
            .filter(|reply| crate::questions::wants_an_answer(reply))
        else {
            return;
        };
        let choices = crate::questions::offered_options(reply);
        if choices.len() >= 2 {
            self.show_question(crate::questions::title(reply), choices, true, None, false);
            return;
        }
        let Some(model) = self.active_model.clone() else {
            return;
        };
        let title = crate::questions::title(reply);
        let reply = reply.to_owned();
        let (send, receiver) = mpsc::channel();
        let cancellation = Arc::new(Cancellation::default());
        self.question_options = Some(ActiveTurn {
            receiver,
            cancellation: Arc::clone(&cancellation),
        });
        std::thread::spawn(move || {
            let options = turn::Turn::question_options(provider, &model, &reply, &cancellation)
                .unwrap_or_default();
            let _ = send.send((title, options));
        });
    }

    fn receive_question_options(&mut self) -> bool {
        let Some(pending) = &self.question_options else {
            return false;
        };
        match pending.receiver.try_recv() {
            Ok((title, choices)) => {
                self.question_options = None;
                if choices.len() >= 2
                    && self.mode != Mode::Auto
                    && self.updates.is_none()
                    && self.picker.is_none()
                    && self.input.is_empty()
                {
                    self.show_question(title, choices, true, None, false);
                    return true;
                }
            }
            Err(TryRecvError::Disconnected) => self.question_options = None,
            Err(TryRecvError::Empty) => {}
        }
        false
    }

    fn receive(&mut self) -> bool {
        let Some(updates) = &self.updates else {
            return false;
        };
        let mut repaint = false;
        loop {
            let update = match updates.receiver.try_recv() {
                Ok(update) => update,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.history
                        .push(("ⓘ ".into(), "Turn ended unexpectedly".into()));
                    self.companion.wake();
                    self.updates = None;
                    self.answer_row = None;
                    self.shell_row = None;
                    self.follow_ups.clear();
                    return true;
                }
            };
            repaint = true;
            match update {
                Update::AccountUsage(provider, title, rows) => {
                    let active = updates.cancellation.check().is_ok();
                    self.updates = None;
                    if active
                        && self.active_provider == Some(provider.key())
                        && let Some(popup) = self
                            .reference
                            .as_mut()
                            .filter(|popup| popup.title == "Usage")
                    {
                        popup.body.push_str(&format!("\n\n{title}\n"));
                        popup.body.push_str(&rows.join("\n"));
                    }
                    return true;
                }

                Update::ShellOutput(text) => {
                    if let Some(row) = self.shell_row {
                        self.history[row].1.push_str(&text);
                    }
                }
                Update::ShellFinished {
                    command,
                    result,
                    saved,
                } => {
                    self.updates = None;
                    self.finish_shell(&command, result, saved);
                    return true;
                }
                Update::Text(text) => {
                    self.prompt_activity = Instant::now();
                    if let Some(row) = self.answer_row {
                        if !text.trim().is_empty()
                            && let Some(scroll) = &mut self.transcript_scroll
                        {
                            scroll.unread_message = true;
                        }
                        self.history[row].1.push_str(&text);
                    }
                }
                Update::Tool(event) => {
                    self.prompt_activity = Instant::now();
                    let kind = event["activity"].as_str().unwrap_or_default();
                    if kind == "model_pending" {
                        self.preparing_prompt = false;
                        continue;
                    }
                    if kind == "artifact" {
                        if let Ok(row) = serde_json::from_value::<crate::artifacts::Artifact>(
                            event["artifact"].clone(),
                        ) {
                            self.artifacts.retain(|saved| saved.id != row.id);
                            self.artifacts.insert(0, row);
                            self.artifact_library_indicator = false;
                        }
                        continue;
                    }
                    if kind == "background_idle" {
                        self.background_idle = event["idle"] == true;
                        continue;
                    }
                    if event["auto_group"] != true
                        && event["name"]
                            .as_str()
                            .is_some_and(crate::tool_cards::hidden)
                    {
                        continue;
                    }
                    let id = event["id"].as_str().unwrap_or_default();
                    let existing = self.active_tools.get(id).copied();
                    if kind == "notice"
                        || (matches!(kind, "requested" | "finished") && existing.is_none())
                    {
                        if self
                            .history
                            .last()
                            .is_some_and(|(prefix, text)| prefix.is_empty() && text.is_empty())
                        {
                            self.history.pop();
                        }
                        if kind == "notice" {
                            self.history.push((
                                "ⓘ ".into(),
                                event["text"].as_str().unwrap_or_default().to_owned(),
                            ));
                        } else if let Some(row) = update_tool_card(
                            &mut self.history,
                            &mut self.live_tool_cards,
                            &mut self.live_tool_groups,
                            None,
                            &event,
                            kind == "finished",
                            self.accessible_icons,
                        ) {
                            self.active_tools.insert(id.to_owned(), row);
                        }
                        self.answer_row = Some(self.history.len());
                        self.history.push((String::new(), String::new()));
                    } else if existing.is_some() {
                        update_tool_card(
                            &mut self.history,
                            &mut self.live_tool_cards,
                            &mut self.live_tool_groups,
                            existing,
                            &event,
                            kind == "finished",
                            self.accessible_icons,
                        );
                    }
                }

                Update::SessionSaved(id) => {
                    self.resume = Some(id);
                    self.pending_id = None;
                }
                Update::Approval(approval, answer) => {
                    let key = approval_key(&approval.tool);
                    if self.approved_tools.contains(key) {
                        let _ = answer.send(Some("always".into()));
                        continue;
                    }
                    self.companion.wake();
                    self.companion.asked = true;
                    self.remote_prompt = Some(uuid::Uuid::new_v4());
                    self.picker = Some(Picker {
                        kind: PickKind::Approval {
                            reason: approval.reason,
                            tool: approval.tool,
                            answer,
                        },
                        title: approval.title,
                        results: approval
                            .choices
                            .into_iter()
                            .map(|(key, label)| (label, key))
                            .collect(),
                        selected: 0,
                        filter: String::new(),
                    });
                    return true;
                }
                Update::Question {
                    question,
                    choices,
                    freeform,
                    plan,
                    answer,
                } => {
                    if updates.cancellation.check().is_ok() {
                        self.remote_prompt = Some(uuid::Uuid::new_v4());
                        self.show_question(question, choices, freeform, Some(answer), plan);
                    }
                    return true;
                }
                Update::ReviewReady(result) => {
                    self.updates = None;
                    match result {
                        Ok(Some((text, instruction))) => self.start_prompt_as(
                            Draft {
                                text,
                                files: Vec::new(),
                            },
                            Some(instruction),
                            Some("plan"),
                        ),
                        Ok(None) => self.history.push(("ⓘ ".into(), "Nothing to review".into())),
                        Err(err) => self.history.push(("! ".into(), err.to_string())),
                    }
                    return true;
                }
                Update::Compacted(result) => {
                    self.updates = None;
                    match result {
                        Ok((id, summary)) => {
                            self.resume = Some(id);
                            self.pending_id = None;
                            let preview: String = summary
                                .lines()
                                .take(3)
                                .collect::<Vec<_>>()
                                .join(" ")
                                .chars()
                                .take(200)
                                .collect();
                            self.history
                                .push(("ⓘ ".into(), format!("Context compacted\n{preview}")));
                        }
                        Err(error) => self.history.push(("ⓘ ".into(), error.to_string())),
                    }
                    return true;
                }
                Update::CopilotAccount(result) => {
                    self.updates = None;
                    match result {
                        Ok(login) => {
                            let (results, actions) = crate::copilot::account_choices(login)
                                .into_iter()
                                .enumerate()
                                .map(|(index, (label, action))| {
                                    ((label, index.to_string()), action)
                                })
                                .unzip();
                            self.picker = Some(Picker {
                                kind: PickKind::CopilotAccount(actions),
                                title: "GitHub Copilot account".into(),
                                results,
                                selected: 0,
                                filter: String::new(),
                            });
                        }
                        Err(error) => self.history.push(("! ".into(), error.to_string())),
                    }
                    return true;
                }
                Update::ChatGptSignedIn(result) => {
                    self.updates = None;
                    match result {
                        Ok(()) => self.open_models_for(
                            Some("chatgpt-plan".into()),
                            config::ConnectionDraft::default(),
                        ),
                        Err(error) => self.history.push(("! ".into(), error.to_string())),
                    }
                    return true;
                }
                Update::ChatGptSignedOut(result) => {
                    self.updates = None;
                    match result {
                        Ok(confirmed) => {
                            if self
                                .provider
                                .as_deref()
                                .and_then(ollama::Protocol::parse)
                                .or_else(|| self.active_provider.and_then(ollama::Protocol::parse))
                                == Some(ollama::Protocol::ChatGptPlan)
                            {
                                self.provider = Some("ollama-local".into());
                                self.active_provider = None;
                                self.model = None;
                                self.active_model = None;
                            }
                            if let Err(error) = config::Config::disconnect_chatgpt() {
                                self.history.push(("! ".into(), error.to_string()));
                            }
                            if let Ok(config) = config::Config::load() {
                                self.refresh_fast_badge(&config);
                            }
                            self.history
                                .push(("ⓘ ".into(), "signed out of ChatGPT".into()));
                            if !confirmed {
                                self.history.push(("! ".into(), "remote sign-out was not confirmed; disconnect Eirene in ChatGPT Settings".into()));
                            }
                        }
                        Err(error) => self.history.push(("! ".into(), error.to_string())),
                    }
                    return true;
                }
                Update::Mcp(event) => {
                    self.receive_mcp(event);
                    return true;
                }
                Update::McpFinished(result) => {
                    self.updates = None;
                    self.mcp_control = None;
                    self.mcp_input = None;
                    if self
                        .picker
                        .as_ref()
                        .is_some_and(|picker| matches!(picker.kind, PickKind::Mcp { .. }))
                    {
                        self.picker = None;
                    }
                    if let Err(error) = result {
                        self.history.push(("! ".into(), error.to_string()));
                    }
                    if let Some((text, instruction)) = self.skill_prompt.take() {
                        self.start_prompt_with_instruction(
                            Draft {
                                text,
                                ..Default::default()
                            },
                            Some(instruction),
                        );
                    }
                    return true;
                }
                Update::FastChecked {
                    action,
                    provider,
                    model,
                    result,
                } => {
                    let cancelled = updates.cancellation.check().is_err();
                    self.updates = None;
                    if !cancelled {
                        self.show_fast(&action, provider, model, result);
                    }
                    return true;
                }
                Update::SearchKeyChecked {
                    key,
                    attempts_left,
                    result,
                } => {
                    let cancelled = updates.cancellation.check().is_err();
                    self.updates = None;
                    if cancelled {
                        self.history.push(("ⓘ ".into(), "cancelled".into()));
                        return true;
                    }
                    match result {
                        Ok(note) => match config::Config::save_search_api(Some(&key)) {
                            Ok(()) => self
                                .history
                                .push(("ⓘ ".into(), format!("Tavily API configured ({note})"))),
                            Err(restore_failed) => {
                                if restore_failed {
                                    self.history.push(("! ".into(),
                                        "could not restore the saved credential; run /search-api to replace it".into()));
                                }
                                self.history.push(("! ".into(),
                                    "could not save search API settings; check the config and credential store".into()));
                            }
                        },
                        Err(error) if error.rejected_key => {
                            self.retry_search_key(error.message, attempts_left)
                        }
                        Err(error) => self.history.push(("! ".into(), error.message.into())),
                    }
                    return true;
                }
                Update::NotificationTest(result) => {
                    self.updates = None;
                    let notice =
                        result.map_or_else(|error| error.to_string(), |()| "sent one".into());
                    self.history.push(("ⓘ ".into(), notice));
                    return true;
                }
                Update::ReasoningOptions {
                    provider,
                    model,
                    draft,
                    options,
                } => {
                    let options = updates.cancellation.check().and(options);
                    self.updates = None;
                    if self.clear_deadline.is_none() && self.picker.is_none() {
                        match options {
                            Ok(options) => {
                                self.show_reasoning_picker(provider, model, draft, options)
                            }
                            Err(error) => self.history.push(("ⓘ ".into(), error.to_string())),
                        }
                    }
                    return true;
                }
                Update::Models { result, checking } => {
                    let result = updates.cancellation.check().and(result);
                    self.updates = None;
                    if self.clear_deadline.is_some()
                        || self
                            .picker
                            .as_ref()
                            .is_some_and(|picker| matches!(picker.kind, PickKind::Clear))
                    {
                        return true;
                    }
                    match result {
                        Ok(catalog) if !catalog.models.is_empty() => {
                            let selected = catalog
                                .models
                                .iter()
                                .position(|name| Some(name) == catalog.preferred.as_ref())
                                .unwrap_or(0);
                            self.picker = Some(Picker {
                                kind: PickKind::Model {
                                    provider: catalog.provider,
                                    draft: catalog.draft,
                                    metadata: catalog.metadata,
                                },
                                title: format!(
                                    "{} models ({})",
                                    catalog.provider.label(),
                                    catalog.models.len()
                                ),
                                results: catalog
                                    .models
                                    .into_iter()
                                    .map(|name| {
                                        let label = if Some(&name) == catalog.preferred.as_ref() {
                                            format!("{name}  current")
                                        } else {
                                            name.clone()
                                        };
                                        (label, name)
                                    })
                                    .collect(),
                                selected,
                                filter: String::new(),
                            });
                        }
                        Ok(_) => self
                            .history
                            .push(("ⓘ ".into(), "no models available".into())),
                        Err(error) => {
                            let message = match checking {
                                Some(provider) if error.kind() != io::ErrorKind::Interrupted => {
                                    format!("{} rejected that: {error}", provider.label())
                                }
                                _ => error.to_string(),
                            };
                            self.history.push(("ⓘ ".into(), message));
                        }
                    }
                    return true;
                }
                Update::Finished(result) => {
                    self.background_idle = false;
                    self.freeform_answer = None;
                    if self
                        .picker
                        .as_ref()
                        .is_some_and(|picker| matches!(picker.kind, PickKind::Question(_)))
                    {
                        self.picker = None;
                    }

                    let goal_running = std::mem::take(&mut self.goal_running);
                    let mut goal_error = None;
                    match result {
                        Ok(turn) => {
                            self.companion.asked = self.answer_row.is_some_and(|row| {
                                crate::questions::wants_an_answer(&self.history[row].1)
                            });
                            if turn.name_session {
                                let sender = self.title_sender.clone();
                                let id = turn.id.clone();
                                let model = turn.model.clone();
                                let provider = turn.provider;
                                let (request, reply) = turn.exchange.clone();
                                std::thread::spawn(move || {
                                    if let Ok(title) =
                                        after_turn::choose_title(provider, &model, &request, &reply)
                                        && !title.is_empty()
                                    {
                                        let _ = sender.send((id, title));
                                    }
                                });
                            }
                            self.suggestion_exchange =
                                Some((turn.id.clone(), turn.exchange.0, turn.exchange.1));
                            self.resume = Some(turn.id);
                            self.pending_id = None;
                            self.live_usage.record(
                                &turn.model,
                                Some(turn.usage.input_tokens),
                                Some(turn.usage.output_tokens),
                                turn.usage.cached_input_tokens,
                            );
                            if !turn.usage.rate_limits.is_empty() {
                                self.rate_limits.insert(
                                    (turn.provider, turn.model.clone()),
                                    (Instant::now(), turn.usage.rate_limits),
                                );
                            }
                            self.active_model = Some(turn.model);
                            self.active_provider = Some(turn.provider);
                            self.workspace = PathBuf::from(turn.workspace);
                            if self.notifications {
                                let answer = self
                                    .answer_row
                                    .map_or("", |row| self.history[row].1.as_str());
                                let body: String = answer
                                    .split_whitespace()
                                    .collect::<Vec<_>>()
                                    .join(" ")
                                    .chars()
                                    .filter(|ch| !ch.is_control())
                                    .take(140)
                                    .collect();
                                if !body.is_empty() || turn.note.is_some() {
                                    let title = self
                                        .workspace
                                        .file_name()
                                        .and_then(|name| name.to_str())
                                        .unwrap_or("Eirene");
                                    let _ = send_notification(
                                        title,
                                        if body.is_empty() {
                                            turn.note.as_deref().unwrap_or("Turn completed")
                                        } else {
                                            &body
                                        },
                                    );
                                }
                            }
                            self.turn_note = turn.note;
                            self.offer_question_options(turn.provider);
                            self.offer_suggestion();
                            self.recap_pending = true;
                        }
                        Err(error) => {
                            if let Some(row) = self.answer_row
                                && row + 1 == self.history.len()
                                && self.history[row].1.is_empty()
                            {
                                self.history.pop();
                            }
                            let notice = if error
                                .get_ref()
                                .is_some_and(|cause| cause.is::<turn::ApprovalDenied>())
                            {
                                self.turn_note = Some("· stopped".into());
                                "stopped by you".into()
                            } else if error.kind() == io::ErrorKind::Interrupted
                                && updates.cancellation.check().is_err()
                            {
                                self.turn_note = Some("· stopped".into());
                                "stopped".into()
                            } else {
                                self.turn_note = sessions::format_turn_note(
                                    self.prompt_started.elapsed().as_secs_f64(),
                                    0,
                                    "failed",
                                    Some(std::time::SystemTime::now()),
                                );
                                error.to_string()
                            };
                            if goal_running {
                                if error.kind() != io::ErrorKind::Interrupted {
                                    goal_error = Some(format!("Goal stopped · {notice}"));
                                }
                                self.goal_next = None;
                                self.follow_ups.clear();
                            } else {
                                self.history.push(("ⓘ ".into(), notice));
                                if !self.follow_ups.is_empty() {
                                    self.follow_ups.clear();
                                    self.history
                                        .push(("ⓘ ".into(), "Queued follow-ups discarded".into()));
                                }
                            }
                        }
                    }
                    self.updates = None;
                    self.answer_row = None;
                    self.refresh_goal_footer();
                    if let Some(error) = goal_error {
                        self.goal_footer = Some(error);
                    }
                    return true;
                }
            }
        }
        repaint
    }

    fn artifact_command(&mut self, args: &str) {
        if args.is_empty()
            || args.starts_with("search ")
            || matches!(args, "gallery" | "gallery-link")
        {
            self.artifact_library_indicator = true;
        }
        let session = self.resume.as_deref().or(self.pending_id.as_deref());
        if args.is_empty() || args.starts_with("search ") {
            let query = args.strip_prefix("search ").unwrap_or("");
            match crate::artifacts::list(session, query) {
                Ok(rows) => {
                    let mut results: Vec<_> = rows
                        .iter()
                        .map(|row| {
                            (
                                crate::terminal_text(&format!(
                                    "⧉ {} · {} ({}) · revision {} · {} · {}",
                                    row.title,
                                    row.provider,
                                    row.model,
                                    row.revision,
                                    row.session,
                                    row.workspace
                                )),
                                row.id.to_string(),
                            )
                        })
                        .collect();
                    if query.is_empty() {
                        results.insert(
                            0,
                            ("Open artifact library in browser".into(), String::new()),
                        );
                    }
                    if crate::artifacts::running() {
                        results.insert(
                            usize::from(query.is_empty()),
                            ("Close artifacts".into(), "close".into()),
                        );
                    }
                    self.artifacts = crate::artifacts::list(session, "").unwrap_or(rows);
                    self.picker = Some(Picker {
                        kind: PickKind::Artifacts,
                        title: "Artifacts".into(),
                        results,
                        selected: 0,
                        filter: String::new(),
                    });
                }
                Err(error) => self.history.push(("ⓘ ".into(), error.to_string())),
            }
            return;
        }
        let result = crate::artifacts::action(args, session);
        if args == "close" && result.is_ok() {
            self.artifact_library_indicator = false;
        }
        if !args.starts_with("open ") || result.is_err() {
            self.history.push((
                "ⓘ ".into(),
                crate::terminal_text(&result.unwrap_or_else(|error| error.to_string())),
            ));
        }
    }

    fn artifact_revisions(&mut self, id: &str) {
        let Ok(revisions) = crate::artifacts::revisions(id) else {
            return;
        };
        self.picker = Some(Picker {
            kind: PickKind::ArtifactRevisions,
            title: "Export a revision".into(),
            results: revisions
                .into_iter()
                .map(|revision| {
                    (
                        format!("Download revision {revision}"),
                        format!("open {id} download/{revision}"),
                    )
                })
                .collect(),
            selected: 0,
            filter: String::new(),
        });
    }

    fn artifact_panel(&mut self, id: &str) {
        let Some(row) = self.artifacts.iter().find(|row| row.id.to_string() == id) else {
            return;
        };
        let date = |ms| {
            crate::local_time::minute(std::time::UNIX_EPOCH + Duration::from_millis(ms))
                .unwrap_or_default()
        };
        let created = date(row.created);
        let updated = date(row.updated);
        let url = match crate::artifacts::link(row.id) {
            Ok(url) => url,
            Err(error) => {
                self.history.push(("ⓘ ".into(), error.to_string()));
                return;
            }
        };
        self.picker = Some(Picker {
            kind: PickKind::ArtifactActions,
            title: crate::terminal_text(&format!("⧉ {} · {url}", row.title)),
            results: vec![
                ("Open in browser".into(), format!("open {id}")),
                ("Close artifacts".into(), "close".into()),
                ("Copy link".into(), format!("copy {url}")),
                ("Reveal link".into(), format!("link {id}")),
                (
                    format!("Revision history · created {created} · updated {updated}"),
                    format!("revisions {id}"),
                ),
                (
                    "Download HTML in browser".into(),
                    format!("open {id} download"),
                ),
                ("Attach to current session".into(), format!("attach {id}")),
                (
                    "Resume source session".into(),
                    format!("resume {}", row.session),
                ),
                ("Browse all artifacts".into(), String::new()),
                ("Open artifact library in browser".into(), "gallery".into()),
            ],
            selected: 0,
            filter: String::new(),
        });
    }

    fn open_sessions(&mut self, query: &str) {
        match sessions::search(&self.directory, Some(&self.workspace), query) {
            Ok(results) if !results.is_empty() => {
                self.show_session_picker(results.into_iter().map(|hit| hit.session));
            }
            Ok(_) => self
                .history
                .push(("ⓘ ".into(), "no matching sessions".into())),
            Err(error) => self.history.push(("ⓘ ".into(), error.to_string())),
        }
    }

    fn show_session_picker(&mut self, rows: impl IntoIterator<Item = sessions::Session>) {
        self.picker = Some(Picker {
            kind: PickKind::Session,
            title: "switch to which session?".into(),
            results: rows
                .into_iter()
                .map(|session| {
                    let id: String = session.id.chars().take(8).collect();
                    (format!("{}  {id}", session.name), session.id)
                })
                .collect(),
            selected: 0,
            filter: String::new(),
        });
    }

    fn pick(&mut self, key: KeyCode, modifiers: KeyModifiers) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        if let PickKind::Approval { tool, answer, .. } = &picker.kind {
            let count = picker.results.len();
            let choice = match key {
                KeyCode::Up | KeyCode::Char('k') => {
                    picker.selected = (picker.selected + count - 1) % count;
                    None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    picker.selected = (picker.selected + 1) % count;
                    None
                }
                KeyCode::Enter => Some(picker.results[picker.selected].1.as_str()),
                KeyCode::Char('y') => Some("yes"),
                KeyCode::Char('a') if picker.results.iter().any(|(_, key)| key == "always") => {
                    Some("always")
                }
                KeyCode::Esc | KeyCode::Char('n') => Some("no"),
                KeyCode::Char(ch) => ch
                    .to_digit(10)
                    .and_then(|digit| digit.checked_sub(1))
                    .and_then(|index| picker.results.get(index as usize))
                    .map(|(_, key)| key.as_str()),
                _ => None,
            };
            if let Some(choice) = choice {
                if choice == "always" {
                    self.approved_tools.insert(approval_key(tool).to_owned());
                }
                let _ = answer.send(Some(choice.to_owned()));
                self.picker = None;
                self.companion.asked = false;
            }
            return;
        }
        match key {
            KeyCode::Esc | KeyCode::Char('c')
                if (key == KeyCode::Esc || modifiers == KeyModifiers::CONTROL)
                    && matches!(picker.kind, PickKind::Mcp { .. }) =>
            {
                self.picker = None;
                self.send_mcp(serde_json::json!({"answer": null}));
                return;
            }
            KeyCode::Char('c')
                if modifiers == KeyModifiers::CONTROL
                    && matches!(picker.kind, PickKind::Question(_)) =>
            {
                if let Some(active) = &self.updates {
                    active.cancellation.cancel();
                }
                self.picker = None;
                self.companion.asked = false;
            }
            KeyCode::Esc => {
                if let PickKind::RemotePair(code) = &picker.kind
                    && let Some(remote) = &self.remote
                {
                    remote.decide(code, false);
                }
                if matches!(picker.kind, PickKind::Question(_)) {
                    self.companion.asked = false;
                }
                self.picker = None;
                self.palette = Palette::named(&self.theme);
                return;
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => {
                let len = picker.visible().count();
                if len > 0 {
                    picker.selected = match key {
                        KeyCode::Up => (picker.selected + len - 1) % len,
                        KeyCode::Down => (picker.selected + 1) % len,
                        KeyCode::Home => 0,
                        KeyCode::End => len - 1,
                        _ => unreachable!(),
                    };
                }
            }
            KeyCode::Backspace => {
                picker.filter.pop();
                picker.selected = 0;
            }
            KeyCode::Char(ch)
                if !ch.is_control()
                    && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                picker.filter.push(ch);
                picker.selected = 0;
            }
            KeyCode::Enter => {
                let Some((label, id)) = picker.visible().nth(picker.selected) else {
                    return;
                };
                let label = matches!(picker.kind, PickKind::Question(_)).then(|| label.clone());
                let id = id.clone();
                let kind = self.picker.take().expect("picker is open").kind;
                match kind {
                    PickKind::Approval { .. } => unreachable!("approval has its own key handling"),
                    PickKind::Question(answer) => {
                        if id == "freeform" {
                            self.companion.asked = answer.is_some();
                            self.freeform_answer = answer;
                        } else {
                            self.companion.asked = false;
                            if let Some(answer) = answer {
                                let _ = answer.send(label);
                            } else if let Some(prompt) = label {
                                self.input.remember(&prompt);
                                self.start_prompt(Draft {
                                    text: prompt,
                                    ..Default::default()
                                });
                            }
                        }
                    }
                    PickKind::Model {
                        provider,
                        draft,
                        metadata,
                    } => match provider {
                        ollama::Protocol::DeepSeek => {
                            let levels = ollama::deepseek_catalog_levels(metadata.as_ref(), &id);
                            self.show_reasoning_picker(
                                provider,
                                id,
                                draft,
                                deepseek_reasoning_options(&levels),
                            );
                        }
                        ollama::Protocol::ChatGptPlan => {
                            let options = ollama::chatgpt_reasoning_options(metadata.as_ref(), &id);
                            self.show_reasoning_picker(provider, id, draft, options);
                        }
                        _ => self.set_provider_model(Some(provider.key()), &id, &draft),
                    },
                    PickKind::ReasoningEffort {
                        provider,
                        model,
                        mut draft,
                        ..
                    } => {
                        draft.reasoning_effort = Some(id);
                        self.set_provider_model(Some(provider.key()), &model, &draft);
                    }
                    PickKind::Clear => {
                        if id == "stop" {
                            if let Some(active) = &self.updates {
                                active.cancellation.cancel();
                                self.clear_deadline =
                                    Some(Instant::now() + Duration::from_secs(10));
                            } else {
                                self.clear_session();
                            }
                        } else {
                            self.history
                                .push(("ⓘ ".into(), "nothing was cleared".into()));
                        }
                    }
                    PickKind::Fast {
                        provider, model, ..
                    } => self.set_fast(id == "on", Some((provider, &model))),
                    PickKind::Processes => {
                        if let Some(result) = crate::process_menu::stop_foreground(&id) {
                            self.history.push((
                                "ⓘ ".into(),
                                result.unwrap_or_else(|error| error.to_string()),
                            ));
                        } else {
                            self.process_view = crate::process_menu::View::open(&id);
                        }
                    }
                    PickKind::ClearMemory => {
                        if id == "yes" {
                            let result =
                                crate::memory::edit(&self.workspace, crate::memory::Edit::Clear);
                            self.report_memory(result);
                        }
                    }
                    PickKind::ClearPlan => {
                        if id == "yes" {
                            let result = self.clear_plan();
                            let message = result
                                .map_or_else(|error| error.to_string(), |()| "plan cleared".into());
                            self.history.push(("ⓘ ".into(), message));
                        }
                    }
                    PickKind::AfterTurnSwitch { feature, .. } => {
                        self.set_after_turn(feature, id == "on", false);
                    }
                    PickKind::Mode => {
                        if let Some(mode) = Mode::from_prefix(&id) {
                            self.set_mode(mode);
                        }
                    }
                    PickKind::Theme => self.set_theme(&id),
                    PickKind::RemoteLink => {
                        if let Some(remote) = &self.remote {
                            let url = remote.link.clone();
                            let result = match id.as_str() {
                                "open" => crate::artifacts::open(&url),
                                "copy" => self.copy_text(&mut io::stdout(), url),
                                _ => Ok(()),
                            };
                            if let Err(error) = result {
                                self.history.push(("! ".into(), error.to_string()));
                            }
                        }
                    }
                    PickKind::RemotePair(code) => {
                        if let Some(remote) = &self.remote {
                            remote.decide(&code, id == "allow");
                        }
                    }
                    PickKind::RemoteDomain if id == "path" => {
                        let fixed = config::Config::load()
                            .is_ok_and(|config| config.remote_tls()["path"].is_string());
                        self.picker = Some(Picker {
                            kind: PickKind::RemotePath,
                            title: "Remote-control path".into(),
                            results: vec![
                                ("Random path".into(), "random".into()),
                                ("Fixed path".into(), "fixed".into()),
                            ],
                            selected: usize::from(fixed),
                            filter: String::new(),
                        });
                    }
                    PickKind::RemotePath if id == "random" => self.save_remote_path(None),
                    PickKind::RemotePath => {
                        self.entering_remote_path = true;
                        self.history.push((
                            "ⓘ ".into(),
                            "Enter a URL path, such as /eirene/remote.".into(),
                        ));
                    }
                    PickKind::RemoteDomain if id == "port" => {
                        let fixed = config::Config::load()
                            .is_ok_and(|config| config.remote_tls()["port"].is_u64());
                        self.picker = Some(Picker {
                            kind: PickKind::RemotePort,
                            title: "Remote-control port".into(),
                            results: vec![
                                ("Random port".into(), "random".into()),
                                ("Fixed port".into(), "fixed".into()),
                            ],
                            selected: usize::from(fixed),
                            filter: String::new(),
                        });
                    }
                    PickKind::RemotePort if id == "random" => self.save_remote_port(None),
                    PickKind::RemotePort => {
                        self.entering_remote_port = true;
                        self.history
                            .push(("ⓘ ".into(), "Enter a port from 1024 to 65535.".into()));
                    }
                    PickKind::RemoteDomain if id == "local" => {
                        if self
                            .domain_setup
                            .as_ref()
                            .is_some_and(|(configuring, _)| *configuring)
                        {
                            self.history.push((
                                "! ".into(),
                                "Wait for the current domain setup to finish.".into(),
                            ));
                            return;
                        }
                        let notice = match config::Config::save_remote_domain(None) {
                            Ok(()) => ("ⓘ ", "Saved 0.0.0.0 as the remote-control setting.".into()),
                            Err(error) => ("! ", error.to_string()),
                        };
                        self.history.push((notice.0.into(), notice.1));
                    }
                    PickKind::RemoteDomain => {
                        self.entering_remote_domain = true;
                        self.history.push((
                            "ⓘ ".into(),
                            "Enter the DNS hostname for this machine.".into(),
                        ));
                    }
                    PickKind::ArtifactRevisions => self.artifact_command(&id),
                    PickKind::Artifacts if id.is_empty() => self.artifact_command("gallery"),
                    PickKind::Artifacts if id == "close" => self.artifact_command("close"),
                    PickKind::Artifacts => self.artifact_panel(&id),
                    PickKind::ArtifactActions => {
                        if let Some(url) = id.strip_prefix("copy ") {
                            let _ = self.copy_text(&mut io::stdout(), url.to_owned());
                        } else if let Some(artifact) = id.strip_prefix("revisions ") {
                            self.artifact_revisions(artifact);
                        } else if let Some(session) = id.strip_prefix("resume ") {
                            self.switch_session(session);
                        } else {
                            self.artifact_command(&id);
                        }
                    }
                    PickKind::Session => self.switch_session(&id),
                    PickKind::Provider(_) if id == "ollama-choice" => {
                        self.open_ollama_connections()
                    }
                    PickKind::Provider(_) => self.connect_provider(id),
                    PickKind::CopilotAccount(actions) => {
                        self.copilot_account = actions
                            .into_iter()
                            .nth(id.parse().expect("Copilot account picker uses indices"));
                    }
                    PickKind::ChatGptAccount(actions) => {
                        let index = id
                            .parse::<usize>()
                            .expect("ChatGPT account picker uses indices");
                        self.chatgpt_account_action(
                            actions
                                .into_iter()
                                .nth(index)
                                .expect("account action exists"),
                        );
                    }

                    PickKind::Mcp { .. } => self.send_mcp(serde_json::json!({"answer": id})),
                    PickKind::SearchProvider(true) => self.open_search_actions(),
                    PickKind::SearchProvider(false) => self.prompt_search_key(3),
                    PickKind::SearchAction => match id.as_str() {
                        "replace" => self.prompt_search_key(3),
                        "remove" => {
                            let notice = match config::Config::save_search_api(None) {
                                Ok(()) => ("ⓘ ", "search API removed"),
                                Err(_) => ("! ", crate::search_api::REMOVE_ERROR),
                            };
                            self.history.push((notice.0.into(), notice.1.into()));
                        }
                        _ => {}
                    },
                    PickKind::SavedKey(provider) => match id.as_str() {
                        "use" => self.open_models_for(
                            Some(provider.key().to_owned()),
                            config::ConnectionDraft::default(),
                        ),
                        "replace" => self.prompt_connection(provider),
                        "forget" => self.forget_provider(provider),
                        _ => unreachable!("unknown saved key action"),
                    },
                }
                return;
            }
            _ => {}
        }
        self.preview_picker();
    }

    fn preview_picker(&mut self) {
        if let Some(picker) = &self.picker
            && matches!(picker.kind, PickKind::Theme)
        {
            let theme = picker
                .visible()
                .nth(picker.selected)
                .map_or(self.theme.as_str(), |(_, id)| id);
            self.palette = Palette::named(theme);
        }
    }

    fn subagents(&mut self, action: &str) {
        let Some(id) = self.resume.as_deref().or(self.pending_id.as_deref()) else {
            self.history
                .push(("ⓘ ".into(), "No agent sessions yet".into()));
            return;
        };
        match crate::routines::session_tree(&self.workspace, id, action) {
            Ok(rows) if !action.is_empty() && rows.len() == 1 => self.switch_session(&rows[0].1),
            Ok(rows) if !rows.is_empty() => {
                self.picker = Some(Picker {
                    kind: PickKind::Session,
                    title: "Agent sessions".into(),
                    results: rows,
                    selected: 0,
                    filter: String::new(),
                });
            }
            Ok(_) => self
                .history
                .push(("ⓘ ".into(), "No matching agent sessions".into())),
            Err(err) => self.history.push(("! ".into(), err.to_string())),
        }
    }

    fn switch_session(&mut self, id: &str) {
        self.chat_selection = None;
        self.question_options = None;
        self.reset_after_turn();
        match sessions::transcript(&self.directory, id) {
            Ok(transcript) => {
                if let Ok(config) = config::Config::load() {
                    (self.active_provider, self.active_model) =
                        active_connection(&config, self.provider.as_deref(), Some(&transcript));
                }
                self.transcript_scroll = None;
                self.tool_output.clear();
                self.live_tool_cards.clear();
                self.live_tool_groups.clear();
                self.approved_tools.clear();
                self.previous_turns = transcript.previous_turns;
                self.live_usage = sessions::SessionUsage::default();
                self.turn_note = transcript.turn_note.clone();
                self.markdown.get_mut().clear();
                self.history = transcript_history(
                    transcript,
                    &mut self.tool_output,
                    &mut self.live_tool_cards,
                    &mut self.live_tool_groups,
                    self.accessible_icons,
                );
                seed_prompt_history(&mut self.input, &self.history);
                self.resume = Some(id.to_owned());
                self.artifacts = crate::artifacts::list(Some(id), "").unwrap_or_default();
                self.pending_id = None;
                self.goal_next = None;
                self.refresh_goal_footer();
                self.session_opened = Instant::now();
            }
            Err(error) => self.history.push(("ⓘ ".into(), error.to_string())),
        }
    }

    fn open_themes(&mut self) {
        let selected = tui_theme::THEMES
            .iter()
            .position(|(key, _, _)| *key == self.theme)
            .unwrap_or(0);
        self.picker = Some(Picker {
            kind: PickKind::Theme,
            title: "interface themes".into(),
            results: tui_theme::THEMES
                .iter()
                .map(|(key, label, _)| (label.to_string(), key.to_string()))
                .collect(),
            selected,
            filter: String::new(),
        });
    }

    fn set_theme(&mut self, name: &str) {
        let Some(theme) = tui_theme::resolve(name) else {
            self.history
                .push(("ⓘ ".into(), format!("unknown theme '{name}'")));
            return;
        };
        match config::Config::save_theme(theme) {
            Ok(()) => {
                self.theme = theme.to_owned();
                self.palette = Palette::named(theme);
            }
            Err(error) => {
                self.palette = Palette::named(&self.theme);
                self.history.push(("ⓘ ".into(), error.to_string()));
            }
        }
    }

    fn open_connections(&mut self) {
        self.connection_picker(false);
    }

    fn open_ollama_connections(&mut self) {
        self.connection_picker(true);
    }

    fn connection_picker(&mut self, ollama: bool) {
        let config = match config::Config::load() {
            Ok(config) => config,
            Err(error) => {
                self.history.push(("ⓘ ".into(), error.to_string()));
                return;
            }
        };
        let rows = config.providers(self.provider.as_deref(), false);
        let mut results = Vec::new();
        let mut hints = HashMap::new();
        let mut active = None;
        for row in &rows {
            let key = row.provider;
            if if ollama {
                !matches!(key, "ollama" | "ollama-local")
            } else {
                matches!(key, "ollama-local" | "omniroute")
            } {
                continue;
            }
            let matches = |other: &&config::ProviderRow<'_>| {
                other.provider == key
                    || !ollama && key == "ollama" && other.provider == "ollama-local"
            };
            let configured = rows.iter().filter(matches).any(|other| {
                ollama::Protocol::parse(other.provider)
                    .is_some_and(|provider| config.has_saved_key(provider))
                    || (matches!(other.provider, "ollama-local" | "chatgpt-plan" | "copilot")
                        && other.model.is_some())
            });
            let selected = rows.iter().filter(matches).any(|other| other.active);
            let id = if !ollama && key == "ollama" {
                "ollama-choice"
            } else {
                key
            };
            let label = match (ollama, key) {
                (true, "ollama") => "Cloud",
                (true, _) => "Local",
                _ => row.name,
            };
            let hint = match (configured, selected, ollama, key) {
                (true, true, ..) => "configured, active",
                (true, false, ..) => "configured",
                (false, true, ..) => "active",
                (false, false, true, "ollama") => "Ollama account and API key",
                (false, false, true, _) => "running Ollama service",
                _ => "",
            };
            hints.insert(id.to_owned(), hint.to_owned());
            if selected {
                active = Some(results.len());
            }
            results.push((label.to_owned(), id.to_owned()));
        }
        let selected = active.unwrap_or_else(|| {
            usize::from(
                ollama
                    && rows
                        .iter()
                        .any(|row| row.provider == "ollama-local" && row.model.is_some()),
            )
        });
        self.picker = Some(Picker {
            kind: PickKind::Provider(hints),
            title: if ollama {
                "Ollama connection"
            } else {
                "connect to which provider?"
            }
            .into(),
            results,
            selected,
            filter: String::new(),
        });
    }

    fn open_models(&mut self) {
        let provider = self
            .provider
            .clone()
            .or_else(|| self.active_provider.map(str::to_owned));
        self.open_models_for(provider, config::ConnectionDraft::default());
    }

    fn connect_provider(&mut self, provider: String) {
        let (name, force) = provider
            .strip_suffix('!')
            .map_or((provider.as_str(), false), |name| (name.trim(), true));
        if let Some(protocol) = ollama::Protocol::parse(name) {
            if protocol == ollama::Protocol::ChatGptPlan {
                self.open_chatgpt_accounts(force);
                return;
            }
            if protocol == ollama::Protocol::Copilot {
                if force {
                    self.copilot_account = Some(crate::copilot::AccountAction::SignIn);
                } else {
                    let (send, receiver) = mpsc::channel();
                    let cancellation = Arc::new(Cancellation::default());
                    self.updates = Some(ActiveTurn {
                        receiver,
                        cancellation: Arc::clone(&cancellation),
                    });
                    std::thread::spawn(move || {
                        let result = crate::copilot::active_login(Some(&cancellation));
                        let _ = send.send(Update::CopilotAccount(result));
                    });
                }
                return;
            }
            let config = config::Config::load();
            if !force
                && config
                    .as_ref()
                    .is_ok_and(|config| config.has_saved_key(protocol))
            {
                self.picker = Some(Picker {
                    kind: PickKind::SavedKey(protocol),
                    title: format!("{} already has a key", protocol.label()),
                    results: [
                        ("switch to it", "use"),
                        ("replace the key", "replace"),
                        ("forget it", "forget"),
                    ]
                    .into_iter()
                    .map(|(label, id)| (label.to_owned(), id.to_owned()))
                    .collect(),
                    selected: 0,
                    filter: String::new(),
                });
                return;
            }
            if protocol.needs_base_url()
                || (protocol.requires_key()
                    && (force
                        || config
                            .is_ok_and(|config| config.connection(Some(protocol.key())).is_err())))
            {
                self.prompt_connection(protocol);
                return;
            }
        }
        self.open_models_for(Some(name.to_owned()), config::ConnectionDraft::default());
    }

    fn open_chatgpt_accounts(&mut self, force: bool) {
        use crate::chatgpt_auth::{self, AccountAction};
        let (choices, selected) = match chatgpt_auth::account_choices() {
            Ok(choices) => choices,
            Err(error) => {
                self.history.push(("! ".into(), error.to_string()));
                return;
            }
        };
        if force || choices.len() == 1 {
            self.chatgpt_account_action(AccountAction::New);
            return;
        }
        let (results, actions) = choices
            .into_iter()
            .enumerate()
            .map(|(index, (label, action))| ((label, index.to_string()), action))
            .unzip();
        self.picker = Some(Picker {
            kind: PickKind::ChatGptAccount(actions),
            title: "ChatGPT account".into(),
            results,
            selected,
            filter: String::new(),
        });
    }

    fn chatgpt_account_action(&mut self, action: crate::chatgpt_auth::AccountAction) {
        use crate::chatgpt_auth::{self, AccountAction};
        let (send, receiver) = mpsc::channel();
        let cancellation = Arc::new(Cancellation::default());
        self.updates = Some(ActiveTurn {
            receiver,
            cancellation: Arc::clone(&cancellation),
        });
        std::thread::spawn(move || {
            let action = match action {
                AccountAction::Logout(id) => {
                    let result = chatgpt_auth::logout(&id, &cancellation);
                    let _ = send.send(Update::ChatGptSignedOut(result));
                    return;
                }
                action => action,
            };
            let result = (|| {
                let previous = match action {
                    AccountAction::Select(id) => {
                        if chatgpt_auth::select(&id, &cancellation)? {
                            return Ok(());
                        }
                        Some(id)
                    }
                    AccountAction::Reauthenticate(id) => Some(id),
                    AccountAction::New => None,
                    AccountAction::Logout(_) => unreachable!(),
                };
                chatgpt_auth::login(previous.as_deref(), &cancellation, |url| {
                    send.send(Update::Mcp(crate::mcp::Event::Notice {
                        text: format!("Open this URL in a browser to connect ChatGPT:\n{url}"),
                        warning: false,
                    }))
                    .map_err(io::Error::other)?;
                    let _ = open_external(url.as_ref());
                    Ok(())
                })
            })();
            let _ = send.send(Update::ChatGptSignedIn(result));
        });
    }

    fn prompt_connection(&mut self, provider: ollama::Protocol) {
        let config = config::Config::load().ok();
        let default_url = config
            .as_ref()
            .and_then(|config| config.setting("providers")[provider.key()]["base_url"].as_str())
            .filter(|url| !url.is_empty())
            .or_else(|| provider.setup_url())
            .map(str::to_owned);
        self.connection_prompt = Some(ConnectionPrompt {
            provider: Some(provider),
            draft: config::ConnectionDraft::default(),
            input: String::new(),
            attempts_left: 3,
            entering_url: provider.needs_base_url(),
            default_url,
            placeholder_rows: 0,
        });
    }

    fn forget_provider(&mut self, provider: ollama::Protocol) {
        match config::Config::forget_provider(provider) {
            Ok(()) => {
                if self.provider.as_deref().and_then(ollama::Protocol::parse) == Some(provider)
                    || self.active_provider == Some(provider.key())
                {
                    self.provider = Some("ollama-local".into());
                    self.active_provider = None;
                    self.model = None;
                    self.active_model = None;
                }
                self.history
                    .push(("ⓘ ".into(), format!("forgot the {} key", provider.label())));
            }
            Err(error) => self.history.push(("ⓘ ".into(), error.to_string())),
        }
    }

    fn open_bridge_command(&mut self, command: &str, args: &str) {
        let result = if command == "skill-command" {
            let session = self.resume.as_ref().or(self.pending_id.as_ref());
            match session {
                Some(session) => crate::mcp::Bridge::skill_command(
                    &self.workspace,
                    self.mode.key(),
                    args,
                    session,
                    self.full_access,
                ),
                None => Err(io::Error::other("no session for plugin command")),
            }
        } else {
            crate::mcp::Bridge::interactive_command(
                &self.workspace,
                self.mode.key(),
                command,
                args,
                serde_json::json!({
                    "provider": self.active_provider,
                    "model": self.model.as_ref().or(self.active_model.as_ref()),
                    "full_access": self.full_access,
                    "session_edits": self.approved_tools.contains("session_edits"),
                }),
            )
        };
        let bridge = match result {
            Ok(bridge) => bridge,
            Err(error) => {
                self.history.push(("! ".into(), error.to_string()));
                return;
            }
        };
        let (send, receiver) = mpsc::channel();
        let finished = send.clone();
        let control = bridge.interactive(
            move |event| {
                let _ = send.send(Update::Mcp(event));
            },
            move |result| {
                let _ = finished.send(Update::McpFinished(result));
            },
        );
        self.mcp_control = Some(control);
        self.updates = Some(ActiveTurn {
            receiver,
            cancellation: Arc::new(Cancellation::default()),
        });
    }

    fn open_native_command(&mut self, command: &'static str, args: &str) {
        let (send, receiver) = mpsc::channel();
        let (control, answers) = mpsc::channel::<serde_json::Value>();
        let workspace = self.workspace.clone();
        let mode = self.mode.key();
        let provider = self.active_provider;
        let model = self.model.clone().or_else(|| self.active_model.clone());
        let full_access = self.full_access;
        let sandbox_read_only = self.sandbox_read_only;
        let session_edits = self.approved_tools.contains("session_edits");
        let args = args.to_owned();
        std::thread::spawn(move || {
            let mut host = crate::routines::Host {
                workspace: &workspace,
                mode,
                provider,
                model: model.as_deref(),
                full_access,
                sandbox_read_only,
                session_edits,
                ask: &mut |event| {
                    send.send(Update::Mcp(event)).map_err(io::Error::other)?;
                    Ok(answers
                        .recv()
                        .ok()
                        .and_then(|value| value["answer"].as_str().map(str::to_owned)))
                },
                emit: &mut |event| {
                    let _ = send.send(Update::Mcp(event));
                },
            };
            let result = crate::routines::dispatch(&mut host, command, &args);
            let _ = send.send(Update::McpFinished(result));
        });
        self.mcp_control = Some(control);
        self.updates = Some(ActiveTurn {
            receiver,
            cancellation: Arc::new(Cancellation::default()),
        });
    }

    fn send_mcp(&mut self, message: serde_json::Value) {
        if let Some(input) = &self.mcp_control {
            let _ = input.send(message);
        }
    }

    fn receive_mcp(&mut self, event: crate::mcp::Event) {
        use crate::mcp::Event;
        match event {
            Event::CheckCancel => {}
            Event::Notice { text, warning } => {
                let prefix = if warning { "! " } else { "ⓘ " };
                self.history
                    .push((prefix.into(), crate::terminal_text(&text)));
            }
            Event::Choice {
                title,
                options,
                selected,
                footer,
            } => {
                let server_picker = title == "MCP servers — select to enable or disable";
                let mut results = Vec::new();
                let mut hints = HashMap::new();
                let mut details = HashMap::new();
                for option in options {
                    if let [key, label, rest @ ..] = option.as_slice() {
                        let label = if server_picker {
                            if let Some(name) = label.strip_suffix(" (on)") {
                                format!("● {}", crate::plain(name))
                            } else if let Some(name) = label.strip_suffix(" (off)") {
                                format!("○ {}", crate::plain(name))
                            } else {
                                crate::plain(label)
                            }
                        } else {
                            crate::plain(label)
                        };
                        results.push((label, key.clone()));
                        if let Some(hint) = rest.first().filter(|hint| !hint.is_empty()) {
                            hints.insert(key.clone(), crate::plain(hint));
                        }
                        if let Some(detail) = rest.get(1).filter(|detail| !detail.is_empty()) {
                            details.insert(key.clone(), crate::plain(detail));
                        }
                    }
                }
                let selected = results
                    .iter()
                    .position(|(_, key)| *key == selected)
                    .unwrap_or(0);
                self.picker = Some(Picker {
                    kind: PickKind::Mcp {
                        hints,
                        details,
                        footer: crate::plain(&footer),
                    },
                    title: crate::plain(&title),
                    results,
                    selected,
                    filter: String::new(),
                });
            }
            Event::Text { title, secret } => {
                self.mcp_input = Some(McpPrompt {
                    title: crate::plain(&title),
                    secret,
                    input: Composer::default(),
                });
            }
            Event::Popup { title, text } => {
                self.reference = Some(ReferencePopup {
                    title: crate::plain(&title),
                    body: crate::terminal_text(&text),
                    offset: 0,
                    position: None,
                    drag: None,
                });
            }
            Event::Data { data } => {
                if let Some(full_access) = data["full_access"].as_bool() {
                    self.full_access = full_access;
                    self.sandbox_read_only = data["sandbox_read_only"] == true;
                    if self.sandbox_read_only
                        && let Some(session) = self.resume.as_ref().or(self.pending_id.as_ref())
                    {
                        crate::routines::interrupt_writers(&self.workspace, session);
                    }
                    self.approved_tools.clear();
                }
                if let Some(catalog) = data.get("skill_catalog") {
                    self.skill_catalog =
                        Some(serde_json::from_value(catalog.clone()).unwrap_or_default());
                }
                if let (Some(instruction), Some(text)) =
                    (data["skill_prompt"].as_str(), data["record_text"].as_str())
                {
                    self.skill_prompt = Some((text.to_owned(), instruction.to_owned()));
                }
            }
        }
    }

    fn edit_mcp_input(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let Some(prompt) = &mut self.mcp_input else {
            return;
        };
        match (code, modifiers) {
            (KeyCode::Esc, _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                self.mcp_input = None;
                self.send_mcp(serde_json::json!({"answer": null}));
            }
            (KeyCode::Enter, KeyModifiers::SHIFT) => prompt.input.insert(['\n']),
            (KeyCode::Enter, _) => {
                let text = prompt.input.take();
                self.mcp_input = None;
                self.send_mcp(serde_json::json!({"answer": text}));
            }
            (KeyCode::Backspace, _) => prompt.input.backspace(),
            (KeyCode::Delete, _) => prompt.input.delete(),
            (KeyCode::Left, _) => prompt.input.left(),
            (KeyCode::Right, _) => prompt.input.right(),
            (KeyCode::Home, _) => prompt.input.home(),
            (KeyCode::End, _) => prompt.input.end(),
            (KeyCode::Char(ch), modifiers)
                if !ch.is_control()
                    && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                prompt.input.insert([ch]);
            }
            _ => {}
        }
    }

    fn open_search_api(&mut self) {
        let configured = match config::Config::load() {
            Ok(config) => config.search_api_configured(),
            Err(_) => {
                self.history.push((
                    "! ".into(),
                    "could not read search API settings; check the config file".into(),
                ));
                return;
            }
        };
        self.picker = Some(Picker {
            kind: PickKind::SearchProvider(configured),
            title: "search API".into(),
            results: vec![("Tavily API".into(), "tavily".into())],
            selected: 0,
            filter: String::new(),
        });
    }

    fn open_search_actions(&mut self) {
        self.picker = Some(Picker {
            kind: PickKind::SearchAction,
            title: "Tavily API".into(),
            results: crate::search_api::ACTIONS
                .iter()
                .map(|(id, label, _)| ((*label).into(), (*id).into()))
                .collect(),
            selected: 0,
            filter: String::new(),
        });
    }

    fn prompt_search_key(&mut self, attempts_left: u8) {
        self.connection_prompt = Some(ConnectionPrompt {
            provider: None,
            draft: config::ConnectionDraft::default(),
            input: String::new(),
            attempts_left,
            entering_url: false,
            default_url: None,
            placeholder_rows: 0,
        });
    }

    fn retry_search_key(&mut self, error: &str, attempts_left: u8) {
        self.history.push(("! ".into(), error.into()));
        if attempts_left == 0 {
            self.history.push((
                "! ".into(),
                "key was not saved; run /search-api to try again".into(),
            ));
        } else {
            self.prompt_search_key(attempts_left);
        }
    }

    fn check_search_key(&mut self, key: String, attempts_left: u8) {
        self.history
            .push(("ⓘ ".into(), "checking Tavily API…".into()));
        let (send, receiver) = mpsc::channel();
        let cancellation = Arc::new(Cancellation::default());
        self.updates = Some(ActiveTurn {
            receiver,
            cancellation: Arc::clone(&cancellation),
        });
        std::thread::spawn(move || {
            let result = crate::search_api::check_key(&key, &cancellation);
            let _ = send.send(Update::SearchKeyChecked {
                key,
                attempts_left,
                result,
            });
        });
    }

    fn edit_connection(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let Some(prompt) = &mut self.connection_prompt else {
            return;
        };
        match (code, modifiers) {
            (KeyCode::Esc, _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                if prompt.input.is_empty() {
                    self.cancelled_prompt_rows = prompt.placeholder_rows;
                }
                self.connection_prompt = None;
                self.history.push(("ⓘ ".into(), "cancelled".into()));
            }
            (KeyCode::Enter, _) => {
                let value = if prompt.entering_url {
                    prompt.base_url()
                } else {
                    prompt.key()
                };
                match value {
                    Ok(value) if prompt.entering_url => {
                        prompt.draft.base_url = Some(value);
                        prompt.input.clear();
                        prompt.attempts_left = 3;
                        prompt.entering_url = false;
                    }
                    Ok(value) => {
                        let mut prompt = self
                            .connection_prompt
                            .take()
                            .expect("connection prompt is open");
                        if let Some(provider) = prompt.provider {
                            prompt.draft.key = Some(value);
                            self.open_models_for(Some(provider.key().to_owned()), prompt.draft);
                        } else {
                            self.check_search_key(value, prompt.attempts_left - 1);
                        }
                    }
                    Err(error) if prompt.provider.is_none() => {
                        let attempts_left = prompt.attempts_left - 1;
                        self.connection_prompt = None;
                        self.retry_search_key(error, attempts_left);
                    }
                    Err(error) => {
                        prompt.attempts_left -= 1;
                        prompt.input.clear();
                        let warning = if prompt.attempts_left == 0 {
                            self.connection_prompt = None;
                            error.to_owned()
                        } else {
                            format!("{error}, {} tries left", prompt.attempts_left)
                        };
                        self.history.push(("! ".into(), warning));
                    }
                }
            }
            (KeyCode::Backspace, _) => {
                prompt.input.pop();
            }
            (KeyCode::Char(ch), modifiers)
                if !ch.is_control()
                    && !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                prompt.input.push(ch);
            }
            _ => {}
        }
    }

    fn open_models_for(&mut self, provider: Option<String>, draft: config::ConnectionDraft) {
        let current_provider = self.active_provider;
        let current_model = self.model.clone().or_else(|| self.active_model.clone());
        let (send, receive) = mpsc::channel();
        let cancellation = Arc::new(Cancellation::default());
        self.updates = Some(ActiveTurn {
            receiver: receive,
            cancellation: Arc::clone(&cancellation),
        });
        let checking = provider
            .as_deref()
            .and_then(ollama::Protocol::parse)
            .filter(|_| draft.key.is_some());
        let notice = checking.map_or_else(
            || {
                provider
                    .as_deref()
                    .and_then(ollama::Protocol::parse)
                    .map_or_else(
                        || "asking the provider for its models…".to_owned(),
                        |provider| format!("asking {} for its models…", provider.label()),
                    )
            },
            |provider| format!("checking {}…", provider.label()),
        );
        self.history.push(("ⓘ ".into(), notice));
        std::thread::spawn(move || {
            let result = (|| {
                let config = config::Config::load()?;
                let connection = config.connection_with_draft(provider.as_deref(), &draft)?;
                let (models, metadata) = ollama::discover_models(
                    connection.protocol,
                    connection.base_url,
                    connection.api_key.as_deref(),
                    Some(&cancellation),
                )?;
                let provider = connection.protocol;
                let saved_model = connection.model.map(str::to_owned);
                let preferred = if current_provider == Some(provider.key()) {
                    current_model.or(saved_model)
                } else {
                    saved_model
                };
                Ok(ModelCatalog {
                    provider,
                    preferred,
                    models,
                    metadata,
                    draft,
                })
            })();
            let _ = send.send(Update::Models { result, checking });
        });
    }

    fn set_model(&mut self, model: &str) {
        let provider = self
            .provider
            .clone()
            .or_else(|| self.active_provider.map(str::to_owned));
        self.select_model(
            provider.as_deref(),
            model,
            config::ConnectionDraft::default(),
        );
    }

    fn select_model(
        &mut self,
        provider: Option<&str>,
        model: &str,
        draft: config::ConnectionDraft,
    ) {
        let config = config::Config::load().ok();
        let chosen = provider.or_else(|| config.as_ref()?.setting("provider").as_str());
        let Some(protocol @ (ollama::Protocol::DeepSeek | ollama::Protocol::ChatGptPlan)) =
            chosen.and_then(ollama::Protocol::parse)
        else {
            self.set_provider_model(provider, model, &draft);
            return;
        };
        let model = model.to_owned();
        let (send, receive) = mpsc::channel();
        let cancellation = Arc::new(Cancellation::default());
        self.updates = Some(ActiveTurn {
            receiver: receive,
            cancellation: Arc::clone(&cancellation),
        });
        std::thread::spawn(move || {
            let options = (|| {
                let config = config::Config::load()?;
                let connection = config.connection_with_draft(Some(protocol.key()), &draft)?;
                if protocol == ollama::Protocol::DeepSeek {
                    let levels = ollama::deepseek_levels(
                        connection.base_url,
                        connection.api_key.as_deref(),
                        &model,
                        Some(&cancellation),
                        Duration::from_secs(15),
                    )?;
                    return Ok(deepseek_reasoning_options(&levels));
                }
                let (_, catalog) = ollama::discover_models(
                    protocol,
                    connection.base_url,
                    connection.api_key.as_deref(),
                    Some(&cancellation),
                )?;
                Ok(ollama::chatgpt_reasoning_options(catalog.as_ref(), &model))
            })();
            let _ = send.send(Update::ReasoningOptions {
                provider: protocol,
                model,
                draft,
                options,
            });
        });
    }

    fn show_reasoning_picker(
        &mut self,
        provider: ollama::Protocol,
        model: String,
        draft: config::ConnectionDraft,
        options: Vec<ollama::ReasoningOption>,
    ) {
        let config = config::Config::load().ok();
        let saved = config
            .as_ref()
            .and_then(|config| config.reasoning_effort(provider, &model));
        let selected = options
            .iter()
            .position(|option| Some(option.key.as_str()) == saved)
            .unwrap_or(0);
        let (results, hints) = options
            .into_iter()
            .map(|option| {
                (
                    (option.label, option.key.clone()),
                    (option.key, option.hint),
                )
            })
            .unzip();
        self.picker = Some(Picker {
            title: format!("reasoning level for {model}"),
            kind: PickKind::ReasoningEffort {
                provider,
                model,
                draft,
                hints,
            },
            results,
            selected,
            filter: String::new(),
        });
    }

    fn set_provider_model(
        &mut self,
        provider: Option<&str>,
        model: &str,
        draft: &config::ConnectionDraft,
    ) {
        match config::Config::save_provider_model(provider, model, draft) {
            Ok(()) => {
                let provider = provider.and_then(ollama::Protocol::parse);
                if let Some(provider) = provider {
                    self.provider = Some(provider.key().to_owned());
                    self.active_provider = Some(provider.key());
                }
                self.model = Some(model.to_owned());
                self.history.push(("ⓘ ".into(), format!("✓ using {model}")));
            }
            Err(error) => self.history.push(("ⓘ ".into(), error.to_string())),
        }
        if let Ok(config) = config::Config::load() {
            self.refresh_fast_badge(&config);
        }
    }

    fn show_usage(&mut self) {
        let id = self.resume.as_ref().or(self.pending_id.as_ref());
        let Some(id) = id else { return };
        let context = self
            .resume
            .as_ref()
            .and_then(|_| sessions::usage(&self.directory, id, true).ok())
            .and_then(|usage| usage.context_tokens)
            .unwrap_or(0);
        let usage = &mut self.live_usage;
        let input = usage.totals.input_tokens;
        let output = usage.totals.output_tokens;
        let live_turns = usage.totals.recorded_turns;
        let turns = self.previous_turns.saturating_add(live_turns as u64);
        let seconds = self.session_opened.elapsed().as_secs();
        let elapsed = match seconds {
            0..=59 => format!("{:.0}s", self.session_opened.elapsed().as_secs_f64()),
            60..=3599 => format!("{}m {}s", seconds / 60, seconds % 60),
            _ => format!("{}h {}m", seconds / 3600, seconds / 60 % 60),
        };
        let count = |value: u64| match value {
            0..=999 => value.to_string(),
            1000..=999_999 => format!("{:.1}k", value as f64 / 1000.0).replace(".0k", "k"),
            _ => format!("{:.1}M", value as f64 / 1_000_000.0).replace(".0M", "M"),
        };
        let total = input.saturating_add(output);
        let mut rows = vec![
            format!("Session {id}"),
            String::new(),
            format!("Input {}  ·  Output {}", count(input), count(output)),
            format!("Total {}  ·  Turns {turns}", count(total)),
            format!("Context ~{}  ·  Open for {elapsed}", count(context)),
        ];
        if live_turns > 0 {
            if let Ok(config) = config::Config::load() {
                usage.estimate_cost(&config);
            }
            if usage.totals.cached_input_tokens > 0 && input > 0 {
                let cached = usage.totals.cached_input_tokens;
                rows.push(format!(
                    "Cached input {} ({:.0}%)",
                    count(cached),
                    100.0 * cached as f64 / input as f64
                ));
            }
            if total > 0 {
                let share = input as f64 / total as f64;
                let filled = (share * 12.0) as usize;
                let tip = usize::from(share > 0.0 && share < 1.0 && filled < 12);
                rows.push(format!(
                    "{}{}{}  {:.0}% in · {:.0}% out",
                    "━".repeat(filled),
                    "╸".repeat(tip),
                    "━".repeat(12 - filled - tip),
                    100.0 * share,
                    100.0 * (1.0 - share)
                ));
            }
            if !usage.by_model.is_empty() {
                rows.extend([String::new(), "Models".into()]);
                rows.extend(usage.by_model.iter().map(|(name, totals)| {
                    format!(
                        "{name}  {} in · {} out",
                        count(totals.input_tokens),
                        count(totals.output_tokens)
                    )
                }));
            }
            rows.push(usage.cost_usd.map_or_else(
                || "Cost unavailable (set model_costs)".into(),
                |cost| format!("Estimated cost ${cost:.6}"),
            ));
        }
        if self.previous_turns > 0 {
            rows.push("Token totals since reopening.".into());
        } else if live_turns == 0 {
            rows.push("nothing sent yet".into());
        }
        if let (Some(provider), Some(model)) = (self.active_provider, self.active_model.as_ref())
            && let Some((observed, limits)) = self.rate_limits.get(&(provider, model.clone()))
            && let Some(protocol) = ollama::Protocol::parse(provider)
        {
            rows.extend([
                String::new(),
                format!("{} API rate limits", protocol.label()),
                format!(
                    "Last reported {} ago",
                    sessions::elapsed_label(observed.elapsed().as_secs())
                ),
            ]);
            rows.extend(limits.iter().cloned());
        }
        self.reference = Some(ReferencePopup {
            title: "Usage".into(),
            body: rows.join("\n"),
            offset: 0,
            position: None,
            drag: None,
        });
        if self.updates.is_none()
            && let Some(provider) = self.active_provider.and_then(ollama::Protocol::parse)
            && let Ok(config) = config::Config::load()
            && let Ok(connection) = config.connection(Some(provider.key()))
            && let Some(api_key) = connection.api_key
            && let Some(endpoint) =
                ollama::AccountEndpoint::from_connection(provider, connection.base_url)
        {
            let (send, receiver) = mpsc::channel();
            let cancellation = Arc::new(Cancellation::default());
            self.updates = Some(ActiveTurn {
                receiver,
                cancellation: Arc::clone(&cancellation),
            });
            std::thread::spawn(move || {
                let (title, rows) = endpoint.fetch(&api_key, &cancellation);
                let _ = send.send(Update::AccountUsage(provider, title, rows));
            });
        }
    }

    fn session_file_command(&mut self, command: &str) {
        let result = (|| -> io::Result<String> {
            if let Some(path) = command.strip_prefix("import ") {
                let path = workspace_path::resolve(&self.workspace, path, false)?;
                let id =
                    sessions::PromptSession::import(&self.directory, &path, Some(&self.workspace))?;
                return Ok(format!("imported as session {id}"));
            }
            if let Some(args) = command.strip_prefix("export ") {
                let (id, path) = args
                    .trim()
                    .split_once(char::is_whitespace)
                    .ok_or_else(|| io::Error::other("use /sessions export ID PATH"))?;
                let path = workspace_path::resolve(&self.workspace, path, true)?;
                sessions::export(&self.directory, id)?.save(&path)?;
                let relative = path.strip_prefix(&self.workspace).unwrap_or(&path);
                return Ok(format!("exported session to {}", relative.display()));
            }
            Err(io::Error::other(
                "use /sessions import PATH or /sessions export ID PATH",
            ))
        })();
        let message = result.unwrap_or_else(|error| error.to_string());
        self.history.push(("ⓘ ".into(), message));
    }

    fn compact(&mut self) {
        let Some(resume) = self.resume.clone() else {
            self.history
                .push(("ⓘ ".into(), "no conversation to compact".into()));
            return;
        };
        let directory = self.directory.clone();
        let workspace = self.workspace.clone();
        let provider = self.provider.clone();
        let model = self.model.clone();
        let (send, receive) = mpsc::channel();
        let cancellation = Arc::new(Cancellation::default());
        self.updates = Some(ActiveTurn {
            receiver: receive,
            cancellation: Arc::clone(&cancellation),
        });
        self.history
            .push(("ⓘ ".into(), "summarising older messages".into()));
        std::thread::spawn(move || {
            let result = turn::Turn::prepare(turn::Request {
                directory: &directory,
                resume: Some(&resume),
                pending_id: None,
                workspace: Some(&workspace),
                provider: provider.as_deref(),
                model,
                timeout: Some(60),
                max_tokens: Some(2048),
            })
            .and_then(|prepared| {
                let id = prepared.session_id().to_owned();
                prepared.compact(&cancellation).map(|summary| (id, summary))
            });
            let _ = send.send(Update::Compacted(result));
        });
    }

    fn scroll_aside(&mut self, key: KeyCode) -> io::Result<bool> {
        let Some(aside) = &mut self.aside else {
            return Ok(false);
        };
        let (width, height) = terminal::size()?;
        let (_, overflow) = aside.layout(
            width,
            height,
            self.palette,
            &self.theme,
            self.accessible_icons,
        );
        if overflow == 0 {
            return Ok(false);
        }
        aside.offset = match key {
            KeyCode::Up => aside.offset.min(overflow).saturating_sub(1),
            _ => (aside.offset + 1).min(overflow),
        };
        Ok(true)
    }

    fn receive_aside(&mut self) -> bool {
        let Some(updates) = &self.aside_updates else {
            return false;
        };
        let mut repaint = false;
        loop {
            match updates.receiver.try_recv() {
                Ok(AsideUpdate::Text(text)) => {
                    if let Some(aside) = &mut self.aside {
                        aside.answer.push_str(&text);
                        repaint = true;
                    }
                }
                Ok(AsideUpdate::Finished(result)) => {
                    self.aside_updates = None;
                    if let Some(aside) = &mut self.aside {
                        aside.asking = false;
                        aside.answer = match result {
                            Err(error) => format!("btw failed: {error}"),
                            Ok(()) if aside.answer.trim().is_empty() => "(no answer)".into(),
                            Ok(()) => aside.answer.trim().to_owned(),
                        };
                        return true;
                    }
                    return repaint;
                }
                Err(TryRecvError::Disconnected) => {
                    self.aside_updates = None;
                    if let Some(aside) = &mut self.aside {
                        aside.asking = false;
                        aside.answer = "btw failed: request ended unexpectedly".into();
                        return true;
                    }
                    return repaint;
                }
                Err(TryRecvError::Empty) => return repaint,
            }
        }
    }

    fn ask_aside(&mut self, question: &str) {
        if self.active_provider.is_none()
            || self.model.as_ref().or(self.active_model.as_ref()).is_none()
        {
            self.history
                .push(("! ".into(), "no provider yet - run /connect first".into()));
            return;
        }
        let directory = self.directory.clone();
        let workspace = self.workspace.clone();
        let resume = self.resume.clone();
        let provider = self
            .provider
            .clone()
            .or_else(|| self.active_provider.map(str::to_owned));
        let model = self.model.clone().or_else(|| self.active_model.clone());
        let pending_id = self.pending_id.clone();
        let question = question.to_owned();
        let mut activity = serde_json::json!({
            "main_turn_activity": if self.answer_row.is_some() { "The main turn is running." } else { "No main turn is running in this agent." },
        });
        if let Some(row) = self.answer_row {
            if let Some((_, request)) = self.history.get(row.saturating_sub(1)) {
                activity["latest_user_request"] =
                    serde_json::json!(request.chars().take(2000).collect::<String>());
            }
            if let Some((_, reply)) = self.history.get(row).filter(|(_, reply)| !reply.is_empty()) {
                activity["streaming_reply_incomplete"] =
                    serde_json::json!(reply.chars().take(2000).collect::<String>());
            }
        }
        if !self.follow_ups.is_empty() {
            activity["queued_user_input_not_yet_consumed"] = serde_json::json!(
                self.follow_ups
                    .iter()
                    .map(|draft| draft.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .chars()
                    .take(1200)
                    .collect::<String>()
            );
        }
        self.reference = None;
        self.aside = Some(Aside {
            question: question.clone(),
            answer: String::new(),
            asking: true,
            position: None,
            drag: None,
            offset: 0,
        });
        let (send, receiver) = mpsc::channel();
        let cancellation = Arc::new(Cancellation::default());
        self.aside_updates = Some(ActiveTurn {
            receiver,
            cancellation: Arc::clone(&cancellation),
        });
        std::thread::spawn(move || {
            let result = turn::Turn::execute_aside(
                turn::Request {
                    directory: &directory,
                    resume: resume.as_deref(),
                    pending_id: pending_id.as_deref(),
                    workspace: Some(&workspace),
                    provider: provider.as_deref(),
                    model,
                    timeout: None,
                    max_tokens: None,
                },
                &question,
                activity,
                &cancellation,
                |text| {
                    send.send(AsideUpdate::Text(text.to_owned()))
                        .map_err(|_| io::Error::other("terminal closed"))
                },
            );
            let _ = send.send(AsideUpdate::Finished(result));
        });
    }

    fn set_thinking(&mut self, value: &str) {
        let result = (|| {
            let wanted = match value.trim().to_ascii_lowercase().as_str() {
                "" => None,
                "think" | "on" | "yes" | "true" | "1" => Some(true),
                "nothink" | "off" | "no" | "false" | "0" => Some(false),
                _ => return Err(io::Error::other("say /think think or /think nothink")),
            };
            let saved = match (&self.provider, &self.resume) {
                (None, Some(id)) => {
                    sessions::PromptSession::open(&self.directory, Some(id), Some(&self.workspace))?
                        .provider
                }
                _ => None,
            };
            config::Config::save_thinking(self.provider.as_deref().or(saved.as_deref()), wanted)
        })();
        let message = match result {
            Ok((provider, state)) => {
                let mode = if state { "think" } else { "nothink" };
                format!("{} mode: {mode}", provider.label())
            }
            Err(error) => error.to_string(),
        };
        self.history.push(("ⓘ ".into(), message));
    }

    fn request_clear(&mut self) {
        self.picker = Some(Picker {
            kind: PickKind::Clear,
            title: "Still working. Stop it and clear the session?".into(),
            results: [
                (
                    "Stop and clear — end the response and wipe the session",
                    "stop",
                ),
                ("Keep working — leave everything as it is", "keep"),
            ]
            .into_iter()
            .map(|(label, id)| (label.into(), id.into()))
            .collect(),
            selected: 1,
            filter: String::new(),
        });
    }

    fn report_memory(&mut self, result: io::Result<String>) {
        let message = result.unwrap_or_else(|error| error.to_string());
        self.history.push(("ⓘ ".into(), message));
    }

    fn memory_command(&mut self, args: &str) {
        use crate::memory::{Edit, Note, edit, load};
        const USAGE: &str = "/memory [add <text> | edit <number> <text> | delete <number> | clear]";
        let number = |text: &str| {
            text.trim()
                .trim_start_matches(['#', '['])
                .trim_end_matches(']')
                .parse::<u64>()
                .map_err(|_| io::Error::other(format!("give the note's number; use {USAGE}")))
        };
        let (action, rest) = args.trim().split_once(' ').unwrap_or((args.trim(), ""));
        let rest = rest.trim();
        let result = (|| match action.to_ascii_lowercase().as_str() {
            "" | "list" | "show" => Ok(match load(&self.workspace)? {
                notes if notes.is_empty() => {
                    "no notes are kept about this project yet; /memory add <text> keeps one".into()
                }
                notes => notes.iter().map(Note::line).collect::<Vec<_>>().join("\n"),
            }),
            "add" => edit(&self.workspace, Edit::Add(rest)),
            "edit" => {
                let (id, text) = rest.split_once(' ').unwrap_or((rest, ""));
                edit(&self.workspace, Edit::Change(number(id)?, text))
            }
            "delete" | "remove" | "rm" | "forget" => {
                edit(&self.workspace, Edit::Delete(number(rest)?))
            }
            "clear" => {
                let count = load(&self.workspace)?.len();
                if count == 0 {
                    return Ok("there are no notes to clear".into());
                }
                self.picker = Some(Picker {
                    kind: PickKind::ClearMemory,
                    title: format!("remove all {count} notes about this project?"),
                    results: vec![
                        ("remove them — cannot be undone".into(), "yes".into()),
                        ("cancel".into(), "no".into()),
                    ],
                    selected: 1,
                    filter: String::new(),
                });
                Ok(String::new())
            }
            _ => Err(io::Error::other(format!("use {USAGE}"))),
        })();
        if !matches!(&result, Ok(message) if message.is_empty()) {
            self.report_memory(result);
        }
    }

    fn clear_plan(&self) -> io::Result<()> {
        let id = self.resume.as_deref().or(self.pending_id.as_deref());
        crate::plans::clear(&self.workspace, id)
    }

    fn show_plan(&mut self, action: &str) {
        if action.trim().eq_ignore_ascii_case("clear") {
            self.remote_prompt = Some(uuid::Uuid::new_v4());
            self.picker = Some(Picker {
                kind: PickKind::ClearPlan,
                title: "clear the session plan?".into(),
                results: [("clear it — cannot be undone", "yes"), ("cancel", "no")]
                    .into_iter()
                    .map(|(label, id)| (label.into(), id.into()))
                    .collect(),
                selected: 1,
                filter: String::new(),
            });
        } else {
            let id = self.resume.as_deref().or(self.pending_id.as_deref());
            let text =
                crate::plans::render(&self.workspace, id).unwrap_or_else(|error| error.to_string());
            self.history.push(("plain".into(), text));
        }
    }

    fn clear_session(&mut self) {
        self.remote = None;
        self.remote_device = None;
        self.chat_selection = None;
        self.question_options = None;
        if let Some(id) = &self.resume
            && let Err(error) = sessions::clear(&self.directory, id)
        {
            self.history.push(("ⓘ ".into(), error.to_string()));
            return;
        }
        if let Some(id) = self.resume.take() {
            self.pending_id = Some(id);
        }
        self.reset_after_turn();
        self.suggestion_exchange = None;
        if let Some(id) = &self.pending_id {
            self.recap_marks.remove(id);
        }
        self.markdown.get_mut().clear();
        self.history.clear();
        self.session_opened = Instant::now();
        self.previous_turns = 0;
        self.live_usage = sessions::SessionUsage::default();
        self.turn_note = None;
        self.tool_output.clear();
        self.live_tool_cards.clear();
        self.live_tool_groups.clear();
        self.approved_tools.clear();
        self.transcript_scroll = None;
        self.follow_ups.clear();
        self.goal_next = None;
        self.goal_footer = None;
        if let Some(id) = &self.pending_id {
            let _ = crate::goal::command(&self.workspace, id, "clear", false);
        }
        if let Err(error) = self.clear_plan() {
            self.history
                .push(("ⓘ ".into(), format!("cannot clear plan: {error}")));
        }
        self.aside = None;
        self.aside_updates = None;
        self.picker = None;
        self.input.take();
        if self.provider.is_none() {
            self.provider = self.active_provider.map(str::to_owned);
        }
        if self.model.is_none() {
            self.model = self.active_model.clone();
        }
    }

    fn slash_choices(&self) -> Vec<(&str, &str)> {
        let Some(prefix) = self
            .input
            .slash_prefix()
            .filter(|_| !self.slash_hidden && self.freeform_answer.is_none())
        else {
            return Vec::new();
        };
        let mut choices: Vec<_> = HELP_SECTIONS
            .iter()
            .flat_map(|(_, rows)| rows.iter())
            .filter_map(|(syntax, summary)| {
                let name = syntax.split_whitespace().next()?;
                let visible = name != "/companion" || self.companion.supported();
                let summary = if name == "/companion" {
                    "toggle Eirene's animated companion"
                } else {
                    summary
                };
                (visible && name[1..].starts_with(&prefix)).then_some((name, summary))
            })
            .collect();
        for (name, summary) in self.skill_catalog.iter().flatten() {
            if name != "/rain"
                && name
                    .strip_prefix('/')
                    .is_some_and(|name| name.starts_with(&prefix))
                && !choices.iter().any(|(builtin, _)| *builtin == name)
            {
                choices.push((name, summary));
            }
        }
        choices.sort_unstable_by_key(|(name, _)| *name);
        if self.input.is_command("/btw") {
            choices.clear();
        }
        choices
    }

    fn selected_slash(&self) -> Option<&str> {
        let choices = self.slash_choices();
        choices
            .get(self.slash_index.min(choices.len().saturating_sub(1)))
            .map(|(name, _)| *name)
    }

    fn move_slash(&mut self, delta: isize) -> bool {
        let count = self.slash_choices().len();
        if count == 0 {
            return false;
        }
        let index = self.slash_index.min(count - 1);
        self.slash_index = (index as isize + delta).rem_euclid(count as isize) as usize;
        true
    }

    fn complete_slash(&mut self) -> bool {
        let Some(name) = self.selected_slash().or_else(|| {
            (self.input.is_command("/btw") && !self.input.starts_with_command("/btw"))
                .then_some("/btw")
        }) else {
            return false;
        };
        let name = name.to_owned();
        self.input.take();
        self.input.insert(name.chars().chain([' ']));
        self.slash_index = 0;
        true
    }

    fn open_config_editor(&mut self, output: &mut impl Write) -> io::Result<bool> {
        use std::os::unix::fs::PermissionsExt;
        let config = config::Config::load();
        let configured = config.as_ref().ok().and_then(|config| config.data_editor());
        let save_default = config.is_ok() && configured.is_none();
        let executable = |name: &str| {
            let path = PathBuf::from(name);
            let runnable = |path: &std::path::Path| {
                path.metadata()
                    .is_ok_and(|info| info.is_file() && info.permissions().mode() & 0o111 != 0)
            };
            if path.components().count() > 1 {
                runnable(&path)
            } else {
                std::env::var_os("PATH").is_some_and(|paths| {
                    std::env::split_paths(&paths).any(|directory| runnable(&directory.join(name)))
                })
            }
        };
        let choices = configured
            .map(str::to_owned)
            .into_iter()
            .chain(["nvim", "vim", "vi"].map(str::to_owned))
            .chain(cfg!(target_os = "macos").then_some("open -t".to_owned()))
            .chain(
                ["VISUAL", "EDITOR"]
                    .into_iter()
                    .filter_map(|key| std::env::var(key).ok()),
            )
            .chain(["editor", "nano"].map(str::to_owned));
        let editor = choices
            .filter_map(|choice| {
                if choice.contains('/') && executable(&choice) {
                    return Some(vec![choice]);
                }
                let argv = editor_arguments(&choice)?;
                argv.first()
                    .is_some_and(|name| executable(name))
                    .then_some(argv)
            })
            .next();
        let Some(args) = editor else {
            self.history.push((
                "ⓘ ".into(),
                "no editor found; set the editor config value or $EDITOR".into(),
            ));
            return Ok(false);
        };
        let default_editor = save_default.then(|| quote_editor_arguments(&args));
        let path = match config::Config::editor_file(default_editor.as_deref()) {
            Ok(path) => path,
            Err(error) => {
                self.history.push(("ⓘ ".into(), error.to_string()));
                return Ok(false);
            }
        };
        let mut command = std::process::Command::new(&args[0]);
        command.args(&args[1..]).arg(&path);
        let name = std::path::Path::new(&args[0])
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if matches!(
            name.to_ascii_lowercase().as_str(),
            "notepad" | "code" | "atom" | "subl" | "sublime_text" | "gedit" | "kate" | "pluma"
        ) || cfg!(target_os = "macos") && name == "open"
        {
            use std::process::Stdio;
            let notice = match command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(mut child) => {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                    format!(
                        "Opened {} in {}. Restart Eirene after saving.",
                        path.display(),
                        args[0]
                    )
                }
                Err(error) => format!("could not open the config editor: {error}"),
            };
            self.history.push(("ⓘ ".into(), notice));
            return Ok(false);
        }
        self.draft_images.clear(output)?;
        self.companion.clear(output)?;
        execute!(
            output,
            ResetColor,
            Show,
            DisableMouseCapture,
            DisableBracketedPaste,
            PopKeyboardEnhancementFlags,
            LeaveAlternateScreen
        )?;
        terminal::disable_raw_mode()?;
        let result = command.status();
        terminal::enable_raw_mode()?;
        execute!(
            output,
            EnterAlternateScreen,
            EnableBracketedPaste,
            Hide,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        let notice = match result {
            Ok(status) if status.success() => match config::Config::load() {
                Ok(config) => {
                    let theme = config
                        .theme()
                        .and_then(tui_theme::resolve)
                        .unwrap_or("default");
                    self.theme = theme.to_owned();
                    self.palette = Palette::named(theme);
                    self.mouse_mode = MouseMode::from_config(&config);
                    self.notifications = config.notifications();
                    self.reduce_motion = self.force_reduce_motion || config.reduce_motion();
                    self.seasonal_effects = config.interface_flag("seasonal_effects", true);
                    self.mode = Mode::from_config(&config);
                    self.accessible_icons = config.interface_flag("accessible_icons", false);
                    self.companion.enabled = config.companion_enabled();
                    self.skill_catalog = Some(crate::mcp::Bridge::skill_catalog(&self.workspace));
                    "Reloaded your settings; some take effect on the next turn.".into()
                }
                Err(error) => format!("{error}; run /config to fix the file"),
            },
            Ok(status) => format!("editor exited with {status}"),
            Err(error) => format!("could not open the config editor: {error}"),
        };
        self.history.push(("ⓘ ".into(), notice));
        Ok(true)
    }

    fn close_diff(&mut self) {
        self.diff = None;
        self.diff_viewing = false;
        self.diff_offset = 0;
        self.diff_read = None;
        self.diff_refresh = None;
    }

    fn open_diff(&mut self, action: &str) {
        let open = self.diff.is_some() || self.diff_read.is_some();
        match action.trim() {
            "off" => self.close_diff(),
            "" if open => self.close_diff(),
            "on" if open => {}
            "" | "on" => self.read_diff(),
            _ => self
                .history
                .push(("ⓘ ".into(), "use /diff [on|off]".into())),
        }
    }

    fn read_diff(&mut self) {
        let (send, receive) = mpsc::channel();
        let workspace = self.workspace.clone();
        let cancellation = Arc::new(Cancellation::default());
        self.diff_read = Some(ActiveTurn {
            receiver: receive,
            cancellation: Arc::clone(&cancellation),
        });
        std::thread::spawn(move || {
            let _ = send.send(crate::git_diff::snapshot(&workspace, &cancellation));
        });
    }

    fn poll_diff(&mut self) -> bool {
        if let Some(read) = &self.diff_read {
            let result = match read.receiver.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err(io::Error::other("Git diff worker stopped unexpectedly"))
                }
            };
            self.diff_read = None;
            let body = match result {
                Ok(body) => body,
                Err(error) if self.diff.is_some() => git_diff::Snapshot {
                    notice: error.to_string(),
                    ..git_diff::Snapshot::default()
                },
                Err(error) => {
                    self.history.push(("ⓘ ".into(), error.to_string()));
                    return true;
                }
            };
            self.diff_refresh = Some(Instant::now() + Duration::from_secs(2));
            if self.diff.as_ref() == Some(&body) {
                return false;
            }
            self.diff = Some(body);
            return true;
        }

        if self.diff_refresh.is_some_and(|at| Instant::now() >= at) {
            self.diff_refresh = None;
            self.read_diff();
        }
        false
    }

    fn ask_diff(&mut self, path: &str) {
        self.input.take();
        self.input
            .insert(format!("About my uncommitted changes in {path}: ").chars());
        self.diff_viewing = false;
    }

    fn scroll_diff(&mut self, key: KeyCode, step: usize, view: &Frame) {
        let offset = self.diff_offset.min(view.diff_max_offset);
        self.diff_offset = match key {
            KeyCode::Up => offset.saturating_sub(step),
            KeyCode::Down => offset + step,
            KeyCode::PageUp => offset.saturating_sub(view.diff_room),
            KeyCode::PageDown => offset + view.diff_room,
            KeyCode::Home => 0,
            KeyCode::End => view.diff_max_offset,
            _ => offset,
        }
        .min(view.diff_max_offset);
    }

    fn draw_diff(
        &self,
        frame: &mut Frame,
        snapshot: &git_diff::Snapshot,
        columns: usize,
        room: usize,
    ) {
        const ASK: &str = "[ ask ]";
        let separator_color = self.palette.diff_rule();
        frame.dock_border = separator_color;
        let align = |left: &str, right: &str| {
            let space = columns.saturating_sub(right.chars().map(terminal_cells::width).sum());
            let (left, cells) = terminal_cells::clip(left, space.saturating_sub(1));
            format!("{left}{}{right}", " ".repeat(space - cells))
        };
        let start = frame.dock_start.map_or(1, |column| column + 2);
        frame.diff_controls = start + columns.saturating_sub(ASK.len()) as u16;
        let count = snapshot.files.len();
        let added: usize = snapshot.files.iter().map(|file| file.added).sum();
        let removed: usize = snapshot.files.iter().map(|file| file.removed).sum();
        let summary = if count == 0 {
            if snapshot.notice.is_empty() {
                "No uncommitted changes.".into()
            } else {
                snapshot.notice.clone()
            }
        } else {
            let plural = if count == 1 { "" } else { "s" };
            format!("{count} file{plural} changed +{added} -{removed}")
        };
        let heading = frame.diff_line(1, &align(&summary, "×"), columns, self.palette.foreground);
        if count > 0 {
            if let Some((label, counts)) = summary.split_once(" changed ") {
                heading.add_span(0..label.len(), self.palette.foreground, Attribute::Bold);
                let start = label.len() + " changed ".len();
                heading.style_diff_counts(start, counts);
            }
            if let Some(end) = heading.text.rfind('×') {
                heading.add_span(summary.len()..end, Color::Reset, Attribute::Reset);
            }
        }
        let mut rows = vec![(
            String::new(),
            self.palette.detail,
            None,
            DiffRowPaint::Plain,
        )];
        if count > 0 && !snapshot.notice.is_empty() {
            rows.push((
                snapshot.notice.clone(),
                self.palette.detail,
                None,
                DiffRowPaint::Plain,
            ));
        }
        for file in &snapshot.files {
            let counts = match (file.added, file.removed) {
                (0, 0) => String::new(),
                (added, 0) => format!("+{added}"),
                (0, removed) => format!("-{removed}"),
                (added, removed) => format!("+{added} -{removed}"),
            };
            rows.push((
                align(&file.path, &counts),
                self.palette.foreground,
                None,
                DiffRowPaint::Listing {
                    counts,
                    untracked: file.note == "New file not yet staged.",
                },
            ));
        }
        for file in &snapshot.files {
            rows.push((
                String::new(),
                self.palette.detail,
                None,
                DiffRowPaint::Plain,
            ));
            let separator = "─".repeat(columns);
            rows.push((
                separator.clone(),
                separator_color,
                None,
                DiffRowPaint::Plain,
            ));
            let label = match file.note {
                "New file not yet staged." => format!("{} (untracked)", file.path),
                "Binary file changed." => format!("{} (binary)", file.path),
                _ => file.path.clone(),
            };
            rows.push((
                align(&label, ASK),
                self.palette.foreground,
                Some(&file.path),
                DiffRowPaint::FileHeader {
                    path_len: file.path.len(),
                    label_len: label.len(),
                },
            ));
            rows.push((separator, separator_color, None, DiffRowPaint::Plain));
            if file.rows.is_empty() {
                rows.push((
                    String::new(),
                    self.palette.detail,
                    None,
                    DiffRowPaint::Plain,
                ));
                rows.push((
                    file.note.into(),
                    self.palette.dim_text(),
                    None,
                    DiffRowPaint::Note,
                ));
                if file.note == "New file not yet staged." {
                    for line in wrap_notice(
                        &format!("Run `git add :/{}` to see line counts.", file.path),
                        columns,
                    ) {
                        rows.push((line, self.palette.dim_text(), None, DiffRowPaint::Note));
                    }
                }
            }
            rows.extend(file.rows.iter().take(120).map(|row| {
                let (color, background) = match row.marker {
                    '+' => (tui_theme::rgb(0x55ff55), Some(tui_theme::rgb(0x0e2b16))),
                    '-' => (tui_theme::rgb(0xff5555), Some(tui_theme::rgb(0x3d1214))),
                    _ => (self.palette.dim_text(), None),
                };
                (
                    String::new(),
                    color,
                    None,
                    DiffRowPaint::Patch(row, background),
                )
            }));
            if file.rows.len() > 120 {
                rows.push((
                    format!("… {} more lines", file.rows.len() - 120),
                    self.palette.detail,
                    None,
                    DiffRowPaint::Plain,
                ));
            }
        }
        frame.diff_room = room;
        frame.diff_max_offset = rows.len().saturating_sub(room);
        let first = self.diff_offset.min(frame.diff_max_offset);
        let (thumb, track) = tui_theme::scrollbar_colors(&self.theme);
        frame.secondary_scrollbar =
            Scrollbar::new(frame.width - 1, 2, room, rows.len(), first, thumb, track);
        for (index, (text, color, ask, style)) in
            rows.into_iter().skip(first).take(room).enumerate()
        {
            let row = index as u16 + 2;
            if let Some(path) = ask {
                frame.diff_ask.insert(row, path.clone());
            }
            let text = match &style {
                DiffRowPaint::Patch(patch, _) => &patch.text,
                _ => &text,
            };
            let row = frame.diff_line(row, text, columns, color);
            match style {
                DiffRowPaint::Plain => {}
                DiffRowPaint::Patch(patch, background) => {
                    row.patch = Some(PatchPaint {
                        gutter: patch.gutter,
                        syntax: patch.syntax.clone(),
                        width: columns,
                        background,
                        padding_color: self.palette.foreground,
                    })
                }
                DiffRowPaint::Note => row.text_attribute = Attribute::Italic,
                DiffRowPaint::Listing { counts, untracked } => {
                    if untracked {
                        row.add_span(
                            0..row.text.trim_end().len(),
                            self.palette.dim_text(),
                            Attribute::Reset,
                        );
                    }
                    if !counts.is_empty()
                        && let Some(start) = row.text.len().checked_sub(counts.len())
                    {
                        row.style_diff_counts(start, &counts);
                    }
                }
                DiffRowPaint::FileHeader {
                    path_len,
                    label_len,
                } => {
                    if let Some(ask) = row.text.rfind(ASK) {
                        let label_end = label_len.min(row.text[..ask].trim_end().len());
                        let path_end = path_len.min(label_end);
                        row.add_span(0..path_end, row.color, Attribute::Bold);
                        row.add_span(
                            path_end..label_end,
                            self.palette.dim_text(),
                            Attribute::Bold,
                        );
                        row.add_span(label_end..ask, Color::Reset, Attribute::Reset);
                        row.add_span(ask..row.text.len(), row.color, Attribute::Bold);
                    }
                }
            }
        }
    }

    fn test_notification(&mut self) {
        let (send, receive) = mpsc::channel();
        let cancellation = Arc::new(Cancellation::default());
        self.updates = Some(ActiveTurn {
            receiver: receive,
            cancellation: Arc::clone(&cancellation),
        });
        std::thread::spawn(move || {
            let result = (|| {
                let child =
                    launch_notification("Eirene", "this is what a notification looks like")?;
                let (_, status) = cancellation.run(child, || Ok(()))?;
                if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!(
                        "could not send notification: {status}"
                    )))
                }
            })();
            let _ = send.send(Update::NotificationTest(result));
        });
    }

    fn open_help(&mut self) {
        self.aside = None;
        self.reference = Some(ReferencePopup::new(false, self.companion.supported()));
    }

    fn notification_command(&mut self, action: &str) {
        if action.trim().eq_ignore_ascii_case("test") {
            self.test_notification();
            return;
        }
        let result = (|| {
            let enabled = match action.trim().to_ascii_lowercase().as_str() {
                "" => !config::Config::load()?.notifications(),
                "on" | "enable" | "enabled" | "yes" | "true" | "1" => true,
                "off" | "disable" | "disabled" | "no" | "false" | "0" => false,
                _ => return Err(io::Error::other("say /notification on, off or test")),
            };
            if enabled {
                send_notification("Eirene", "notifications are on")?;
            }
            config::Config::save_notifications(enabled)?;
            self.notifications = enabled;
            Ok(if enabled {
                "notifications on"
            } else {
                "notifications off"
            })
        })();
        self.history.push((
            "ⓘ ".into(),
            result.map_or_else(|error: io::Error| error.to_string(), str::to_owned),
        ));
    }

    fn agents_command(&mut self, action: &str) {
        let action = action.trim().to_ascii_lowercase();
        match action.as_str() {
            "" => {
                self.picker = Some(Picker {
                    kind: PickKind::Mode,
                    title: "which mode?".into(),
                    results: Mode::OPTIONS
                        .into_iter()
                        .map(|mode| {
                            let icon = if mode == Mode::Manual {
                                "‖"
                            } else {
                                mode.icon()
                            };
                            (format!("{icon} {} mode", mode.key()), mode.key().into())
                        })
                        .collect(),
                    selected: Mode::OPTIONS
                        .iter()
                        .position(|&mode| mode == self.mode)
                        .expect("current mode is in the picker"),
                    filter: String::new(),
                });
            }
            "list" => match crate::routines::profiles() {
                Ok(rows) if rows.is_empty() => self.history.push((
                    "ⓘ ".into(),
                    "No trusted specialist profiles installed".into(),
                )),
                Ok(rows) => self.history.push((
                    "ⓘ ".into(),
                    format!("Plugin specialists:\n{}", rows.join("\n")),
                )),
                Err(err) => self.history.push(("! ".into(), err.to_string())),
            },
            _ => {
                if let Some(mode) = Mode::from_prefix(&action) {
                    self.set_mode(mode);
                } else {
                    self.history.push((
                        "! ".into(),
                        format!("no mode called '{action}'; try auto, manual, accept or plan"),
                    ));
                }
            }
        }
    }

    fn set_mode(&mut self, mode: Mode) {
        if self.updates.is_some() {
            self.history.push((
                "ⓘ ".into(),
                "finish or stop the current turn before changing mode".into(),
            ));
            return;
        }
        match config::Config::save_mode(mode.key()) {
            Ok(()) => {
                if self.mode != mode {
                    self.approved_tools.clear();
                }
                self.mode = mode;
            }
            Err(error) => self
                .history
                .push(("! ".into(), format!("could not save mode: {error}"))),
        }
    }

    fn after_turn_command(&mut self, feature: Feature, args: &str) {
        let on = match args.trim().to_ascii_lowercase().as_str() {
            "on" | "enable" | "enabled" | "yes" | "true" | "1" => true,
            "off" | "disable" | "disabled" | "no" | "false" | "0" => false,
            "" => {
                let current = match feature {
                    Feature::Recap => self.recap_enabled,
                    Feature::Suggestion => self.suggestion_enabled,
                };
                let keys = ["on", "off"];
                let selected = usize::from(!current);
                let mut hint = "current".to_owned();
                if feature == Feature::Suggestion && current {
                    hint.push_str(" · ");
                    hint.push_str(self.suggestion_status);
                }
                self.picker = Some(Picker {
                    kind: PickKind::AfterTurnSwitch {
                        feature,
                        hints: HashMap::from([(keys[selected].into(), hint)]),
                        details: keys
                            .into_iter()
                            .zip(feature.details())
                            .map(|(key, detail)| (key.into(), detail.into()))
                            .collect(),
                        footer: String::new(),
                    },
                    title: feature.command().into(),
                    results: [("On".into(), "on".into()), ("Off".into(), "off".into())].into(),
                    selected,
                    filter: String::new(),
                });
                return;
            }
            _ => {
                let name = feature.command();
                self.history
                    .push(("! ".into(), format!("use /{name} on or /{name} off")));
                return;
            }
        };
        self.set_after_turn(feature, on, false);
    }

    fn set_after_turn(&mut self, feature: Feature, enabled: bool, shortcut: bool) {
        if let Err(error) = config::Config::save_after_turn(feature.setting(), enabled) {
            self.history.push(("! ".into(), error.to_string()));
            return;
        }
        let label = match feature {
            Feature::Recap => {
                self.recap_enabled = enabled;
                "recaps"
            }
            Feature::Suggestion => {
                self.suggestion_enabled = enabled;
                self.clear_suggestion();
                self.suggestion_status = if enabled {
                    "Waiting for a completed reply"
                } else {
                    "Disabled"
                };
                if enabled && self.updates.is_none() {
                    self.offer_suggestion();
                }
                "prompt suggestions"
            }
        };
        let (icon, state) = if shortcut {
            ("", if enabled { "ON" } else { "OFF" })
        } else {
            (
                if self.accessible_icons { "+ " } else { "✓ " },
                if enabled { "on" } else { "off" },
            )
        };
        self.history
            .push(("ⓘ ".into(), format!("{icon}{label} {state}")));
    }

    fn clear_suggestion(&mut self) {
        if let Some(task) = self.suggestion_task.take() {
            task.cancellation.cancel();
        }
        self.suggestion.clear();
    }

    fn reset_after_turn(&mut self) {
        self.clear_suggestion();
        self.recap_pending = false;
        self.shell_report = None;
        if let Some((_, task)) = self.recap_task.take() {
            task.cancellation.cancel();
        }
    }

    fn run_after_turn(
        &self,
        feature: Feature,
        content: impl FnOnce() -> io::Result<String> + Send + 'static,
    ) -> Option<ActiveTurn<io::Result<String>>> {
        let provider = self.active_provider?;
        let model = self.model.as_ref().or(self.active_model.as_ref())?.clone();
        let cancellation = Arc::new(Cancellation::default());
        let worker_cancellation = Arc::clone(&cancellation);
        let (send, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let result = content().and_then(|content| {
                feature.generate(provider, &model, content, &worker_cancellation)
            });
            let _ = send.send(result);
        });
        Some(ActiveTurn {
            receiver,
            cancellation,
        })
    }

    fn remember_suggestion_exchange(&mut self) {
        self.suggestion_exchange = self.resume.as_ref().and_then(|id| {
            let messages = sessions::replayed_messages(&self.directory, id).ok()?;
            let (request, reply) = after_turn::latest_exchange(&messages);
            Some((id.clone(), request.to_owned(), reply.to_owned()))
        });
    }

    fn offer_suggestion(&mut self) {
        if !self.suggestion_enabled || !self.input.is_empty() {
            return;
        }
        self.suggestion_status = "Waiting for a completed reply";
        if self.suggestion_exchange.as_ref().map(|(id, _, _)| id) != self.resume.as_ref() {
            self.remember_suggestion_exchange();
        }
        let Some((_, request, reply)) = &self.suggestion_exchange else {
            return;
        };
        if request.is_empty() || reply.trim().is_empty() {
            return;
        }
        if crate::questions::offered_options(reply).len() >= 2 {
            self.suggestion_status = "Skipped · the reply already offers choices";
            return;
        }
        let exchange = after_turn::exchange(request, reply);
        self.suggestion_task = self.run_after_turn(Feature::Suggestion, move || Ok(exchange));
        self.suggestion_status = if self.suggestion_task.is_some() {
            "Generating…"
        } else {
            "Connect a provider first (/connect)"
        };
    }

    fn offer_recap(&mut self, height: usize, screen: usize) {
        if !self.recap_enabled || self.recap_task.is_some() || self.updates.is_some() {
            return;
        }
        let Some(id) = self.resume.clone() else {
            return;
        };
        let mark = self.recap_marks.entry(id.clone()).or_default();
        if height < *mark {
            *mark = height;
            return;
        }
        if height - *mark < screen.saturating_mul(2) {
            return;
        }
        let directory = self.directory.clone();
        let workspace = self.workspace.clone();
        self.recap_task = self
            .run_after_turn(Feature::Recap, move || {
                after_turn::recap_snapshot(&directory, &workspace, &id)
            })
            .map(|task| (height, task));
    }

    fn poll_after_turn(&mut self) -> bool {
        let mut changed = false;
        if let Some((height, task)) = &self.recap_task {
            match task.receiver.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {}
                result => {
                    if let Some(id) = &self.resume {
                        self.recap_marks.insert(id.clone(), *height);
                    }
                    self.recap_task = None;
                    if let Ok(Ok(text)) = result
                        && self.recap_enabled
                        && !text.is_empty()
                    {
                        let icon = if self.accessible_icons { "*" } else { "※" };
                        self.history.push((
                            format!("{icon} recap: "),
                            format!("{text} (/recap off to disable)"),
                        ));
                        changed = true;
                    }
                }
            }
        }
        if self.picker.is_none()
            && self.connection_prompt.is_none()
            && self.mcp_input.is_none()
            && let Some(task) = &self.suggestion_task
        {
            match task.receiver.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {}
                result => {
                    self.suggestion_task = None;
                    if self.suggestion_enabled && self.input.is_empty() {
                        self.suggestion_status = match result {
                            Ok(Ok(text)) if !text.is_empty() => {
                                self.suggestion = text;
                                "Ready · Tab or → to accept"
                            }
                            Ok(Ok(_)) => "No suggestion returned; switch off/on to retry",
                            Ok(Err(error)) if error.kind() == io::ErrorKind::TimedOut => {
                                "Request timed out; switch off/on to retry"
                            }
                            _ => "Provider request failed; switch off/on to retry",
                        };
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    fn companion_command(&mut self, action: &str) {
        let result = (|| {
            let enabled = match action {
                "" => !self.companion.enabled,
                "on" => true,
                "off" => false,
                _ => return Err(io::Error::other("use /companion [on|off]")),
            };
            if !self.companion.supported() {
                return Err(io::Error::other(
                    "this terminal cannot display the graphical companion",
                ));
            }
            config::Config::save_companion(enabled)?;
            self.companion.enabled = enabled;
            self.companion.wake();
            Ok(())
        })();
        if let Err(error) = result {
            self.history
                .push(("! ".into(), format!("/companion: {error}")));
        }
    }

    fn refresh_fast_badge(&mut self, config: &config::Config) {
        self.fast_enabled = config.fast_mode();
        let selection = self
            .active_provider
            .and_then(ollama::Protocol::parse)
            .zip(self.model.as_deref().or(self.active_model.as_deref()));
        if !config.fast_mode() || selection.is_none() {
            self.fast_badge = None;
            return;
        }
        let (provider, model) = selection.expect("selection checked");
        if provider == ollama::Protocol::ChatGptPlan {
            return;
        }
        self.fast_badge = config
            .connection(Some(provider.key()))
            .ok()
            .and_then(|connection| {
                ollama::fast_tier(provider, connection.base_url, model, None)
                    .ok()
                    .flatten()
            })
            .map(|tier| ((provider, model.to_owned()), tier));
    }

    fn set_fast(&mut self, enabled: bool, selection: Option<(ollama::Protocol, &str)>) {
        let result = config::Config::save_fast_mode(enabled);
        let message = match result {
            Err(error) => {
                self.history.push(("! ".into(), format!("/fast: {error}")));
                return;
            }
            Ok(()) if !enabled => "✓ fast mode off".into(),
            Ok(()) => {
                let (provider, model) = selection.expect("fast mode requires a supported provider");
                let mut note = format!("✓ fast mode on · {}", fast_model_label(provider, model));
                if !matches!(
                    provider,
                    ollama::Protocol::Copilot | ollama::Protocol::OpenRouter
                ) && self
                    .history
                    .iter()
                    .any(|(marker, reply)| marker.is_empty() && !reply.is_empty())
                {
                    note.push_str(" · the first fast request re-reads this conversation uncached");
                }
                note
            }
        };
        if let Ok(config) = config::Config::load() {
            self.refresh_fast_badge(&config);
        }
        self.history.push(("ⓘ ".into(), message));
    }

    fn open_fast(&mut self, args: &str) {
        let action = match args.trim().to_ascii_lowercase().as_str() {
            "off" | "disable" | "disabled" | "no" | "false" | "0" => {
                self.set_fast(false, None);
                return;
            }
            "on" | "enable" | "enabled" | "yes" | "true" | "1" => "on",
            "status" => "status",
            "" => "",
            _ => {
                self.history
                    .push(("! ".into(), "use /fast on or /fast off".into()));
                return;
            }
        };
        let provider = self.active_provider.and_then(ollama::Protocol::parse);
        let model = self.model.clone().or_else(|| self.active_model.clone());
        let (Some(provider), Some(model)) = (provider, model) else {
            let message = "fast mode needs a provider and model; run /connect or /model first";
            let current = config::Config::load().is_ok_and(|config| config.fast_mode());
            self.history.push(if action == "status" {
                (
                    "ⓘ ".into(),
                    format!(
                        "fast mode {} · {message}",
                        if current { "on" } else { "off" }
                    ),
                )
            } else {
                ("! ".into(), message.into())
            });
            return;
        };
        let connection = config::Config::load().and_then(|config| {
            config
                .connection(Some(provider.key()))
                .map(|conn| conn.base_url.map(str::to_owned))
        });
        let endpoint = match connection {
            Ok(endpoint) => endpoint,
            Err(error) => {
                self.history.push(("! ".into(), error.to_string()));
                return;
            }
        };
        if provider == ollama::Protocol::ChatGptPlan {
            let (send, receiver) = mpsc::channel();
            let cancellation = Arc::new(Cancellation::default());
            self.updates = Some(ActiveTurn {
                receiver,
                cancellation: Arc::clone(&cancellation),
            });
            std::thread::spawn(move || {
                let result =
                    ollama::fast_tier(provider, endpoint.as_deref(), &model, Some(&cancellation));
                let _ = send.send(Update::FastChecked {
                    action: action.into(),
                    provider,
                    model,
                    result,
                });
            });
        } else {
            let result = ollama::fast_tier(provider, endpoint.as_deref(), &model, None);
            self.show_fast(action, provider, model, result);
        }
    }

    fn show_fast(
        &mut self,
        action: &str,
        provider: ollama::Protocol,
        model: String,
        result: io::Result<Option<ollama::FastTier>>,
    ) {
        let tier = match result {
            Ok(tier) => tier,
            Err(error) => {
                self.history.push((
                    "! ".into(),
                    format!("could not check fast mode support: {error}"),
                ));
                return;
            }
        };
        let current = config::Config::load().is_ok_and(|config| config.fast_mode());
        self.fast_badge = tier
            .as_ref()
            .map(|tier| ((provider, model.clone()), tier.clone()));
        let label = fast_model_label(provider, &model);
        let hint = match provider {
            ollama::Protocol::Anthropic => {
                "; it works with Claude Opus 5.5, Opus 5 or Opus 4.8 on api.anthropic.com"
            }
            ollama::Protocol::OpenAi => {
                "; it works with GPT-5, GPT-6, GPT-4.1, GPT-4o, o3 or o4-mini"
            }
            ollama::Protocol::ChatGptPlan => {
                "; it works with models your ChatGPT plan lists with a Fast tier"
            }
            ollama::Protocol::Copilot => "; it works with GitHub Copilot Auto",
            _ => "",
        };
        let unavailable = format!("{label} has no fast tier{hint}");
        if action == "status" {
            let text = match (current, tier) {
                (false, None) => format!("fast mode off · {unavailable}"),
                (false, Some(_)) => "fast mode off".into(),
                (true, None) => format!("fast mode on, but {unavailable} · standard speed"),
                (true, Some(ollama::FastTier::Anthropic { .. }))
                    if ollama::anthropic_fast_cooling() =>
                {
                    format!(
                        "fast mode on · {label} is at standard speed until the fast limit cools down"
                    )
                }
                (true, Some(_)) => format!("fast mode on · {label}"),
            };
            self.history.push(("ⓘ ".into(), text));
        } else if tier.is_none() {
            self.history.push(("! ".into(), unavailable));
        } else if action == "on" {
            self.set_fast(true, Some((provider, &model)));
        } else {
            self.picker = Some(Picker {
                kind: PickKind::Fast {
                    provider,
                    model,
                    current,
                },
                title: "fast".into(),
                results: vec![("On".into(), "on".into()), ("Off".into(), "off".into())],
                selected: usize::from(!current),
                filter: String::new(),
            });
        }
    }

    fn open_processes(&mut self) {
        let results = crate::process_menu::list();
        if results.is_empty() {
            self.history
                .push(("ⓘ ".into(), "no running commands".into()));
        } else {
            self.picker = Some(Picker {
                kind: PickKind::Processes,
                title: "background commands — view output or stop".into(),
                results,
                selected: 0,
                filter: String::new(),
            });
        }
    }

    fn shell_lighting(&self) -> Option<bool> {
        if self.input.is_shell() {
            Some((self.session_opened.elapsed().as_millis() / 650) % 2 == 1)
        } else {
            self.shell_row.is_some().then_some(false)
        }
    }

    fn report_shell_outcome(&mut self, record: String) {
        let (Some(provider), Some(model)) = (
            self.active_provider,
            self.model.as_ref().or(self.active_model.as_ref()).cloned(),
        ) else {
            return;
        };
        let (send, receiver) = mpsc::channel();
        let cancellation = Arc::new(Cancellation::default());
        let worker = Arc::clone(&cancellation);
        self.shell_report = Some(ActiveTurn {
            receiver,
            cancellation,
        });
        std::thread::spawn(move || {
            let _ = send.send(after_turn::shell_outcome(provider, &model, record, &worker));
        });
    }

    fn poll_shell_report(&mut self) -> bool {
        let Some(task) = &self.shell_report else {
            return false;
        };
        match task.receiver.try_recv() {
            Err(TryRecvError::Empty) => false,
            response => {
                self.shell_report = None;
                if let Ok(Ok(report)) = response
                    && !report.is_empty()
                {
                    self.history.push((String::new(), report));
                    return true;
                }
                false
            }
        }
    }

    fn finish_shell(
        &mut self,
        command: &str,
        result: crate::user_shell::Result,
        saved: io::Result<String>,
    ) {
        if let Some(row) = self.shell_row.take() {
            self.history[row].1 = result.display();
            if self.clear_deadline.is_none() && result.status != "cancelled" {
                self.report_shell_outcome(result.record(command));
            }
        }
        match saved {
            Ok(id) => {
                self.resume = Some(id);
                self.pending_id = None;
            }
            Err(error) => self.history.push((
                "! ".into(),
                format!("Could not record shell command: {error}"),
            )),
        }
    }

    fn submit_shell(&mut self) {
        if self.updates.is_some() {
            self.history.push((
                "! ".into(),
                "Finish or stop the current work before running a shell command".into(),
            ));
            return;
        }
        if self.input.file_count() > 0 {
            self.history.push((
                "! ".into(),
                "Remove attachments before running a shell command".into(),
            ));
            return;
        }
        let input = self.input.take();
        let Some(command) =
            crate::user_shell::command(&input).filter(|command| !command.is_empty())
        else {
            return;
        };
        let session = if let Some(id) = self.resume.as_deref() {
            sessions::PromptSession::open(&self.directory, Some(id), Some(&self.workspace))
        } else if let Some(id) = self.pending_id.as_deref() {
            sessions::PromptSession::open_reserved(&self.directory, id, Some(&self.workspace))
        } else {
            sessions::PromptSession::open(&self.directory, None, Some(&self.workspace))
        };
        let session = match session {
            Ok(session) => session,
            Err(error) => {
                self.input.insert(input.chars());
                self.history.push((
                    "! ".into(),
                    format!("Could not open shell session: {error}"),
                ));
                return;
            }
        };
        self.input.remember(&input);
        self.reset_after_turn();
        self.question_options = None;
        self.transcript_scroll = None;
        self.chat_selection = None;
        self.history.push(("❯ ".into(), input.trim().to_owned()));
        self.shell_row = Some(self.history.len());
        self.history.push(("ⓘ ".into(), String::new()));

        let command = command.to_owned();
        if crate::user_shell::needs_terminal(&command) {
            self.terminal_shell = Some((command, session));
            return;
        }

        let workspace = self.workspace.clone();
        let (send, receiver) = mpsc::channel();
        let cancellation = Arc::new(Cancellation::default());
        self.updates = Some(ActiveTurn {
            receiver,
            cancellation: Arc::clone(&cancellation),
        });
        std::thread::spawn(move || {
            let result = crate::user_shell::run(&command, &workspace, &cancellation, |chunk| {
                let _ = send.send(Update::ShellOutput(chunk.to_owned()));
            });
            let saved = session.save_user_shell(&command, &result);
            let _ = send.send(Update::ShellFinished {
                command,
                result,
                saved,
            });
        });
    }

    fn current_goal(&self) -> Option<crate::goal::Goal> {
        let id = self.resume.as_deref().or(self.pending_id.as_deref())?;
        crate::goal::load(&self.workspace, id).ok().flatten()
    }

    fn refresh_goal_footer(&mut self) {
        self.goal_footer = self.current_goal().and_then(|goal| goal.footer());
    }

    fn goal(&mut self, args: &str) {
        let id = self
            .resume
            .as_ref()
            .or(self.pending_id.as_ref())
            .cloned()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        match crate::goal::command(&self.workspace, &id, args, self.updates.is_some()) {
            Ok(result) => {
                if result.stop {
                    self.goal_next = None;
                    if self.answer_row.is_some()
                        && let Some(updates) = &self.updates
                    {
                        updates.cancellation.cancel();
                    }
                }
                if result.prompt.is_some() {
                    if self.resume.is_none() {
                        self.pending_id = Some(id);
                    }
                    let draft = Draft {
                        text: format!("/goal {args}"),
                        files: Vec::new(),
                    };
                    if self.updates.is_none() {
                        self.start_prompt(draft);
                    } else {
                        self.goal_next = Some(draft);
                        self.refresh_goal_footer();
                    }
                } else {
                    self.refresh_goal_footer();
                    if self.goal_footer.is_none() && matches!(args, "" | "status") {
                        self.goal_footer = Some(result.text.replace('\n', " · "));
                    }
                }
            }
            Err(error) => self.goal_footer = Some(error.to_string()),
        }
    }

    fn submit(&mut self) -> bool {
        self.question_options = None;
        if self.input.file_count() > 0
            && (self.active_provider.is_none()
                || self.model.as_ref().or(self.active_model.as_ref()).is_none())
        {
            self.history
                .push(("! ".into(), "no provider selected; run /connect".into()));
            return true;
        }
        let draft = self.input.take_draft();
        let input = &draft.text;
        self.slash_index = 0;
        self.slash_hidden = false;
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return true;
        }
        if trimmed.eq_ignore_ascii_case("/rain") {
            if self.reduce_motion {
                self.history.push((
                    "ⓘ ".into(),
                    "Thunderstorm is paused by reduced motion".into(),
                ));
            } else {
                self.rain_requested = true;
            }
            return true;
        }
        if trimmed.eq_ignore_ascii_case("/snow") {
            let enabled = self.snow_override.unwrap_or_else(|| {
                self.seasonal_effects
                    && crate::local_time::date(std::time::SystemTime::now())
                        .is_ok_and(|date| date.get(5..7) == Some("12"))
            });
            self.snow_override = Some(!enabled);
            return true;
        }
        let (command, args) = trimmed
            .split_once(char::is_whitespace)
            .unwrap_or((trimmed, ""));
        if command.eq_ignore_ascii_case("/remote-control") || command.eq_ignore_ascii_case("/rc") {
            self.remote_command(args.trim());
            return true;
        }
        if self.entering_remote_path {
            match crate::remote_control::pairing_path(trimmed) {
                Ok(path) => {
                    self.entering_remote_path = false;
                    self.save_remote_path(Some(&path));
                }
                Err(error) => self.history.push(("! ".into(), error.to_string())),
            }
            return true;
        }
        if self.entering_remote_port {
            match trimmed.parse::<u16>() {
                Ok(port) if port >= 1024 => {
                    self.entering_remote_port = false;
                    self.save_remote_port(Some(port));
                }
                _ => self
                    .history
                    .push(("! ".into(), "Enter a port from 1024 to 65535.".into())),
            }
            return true;
        }
        let is_domain_command = command.eq_ignore_ascii_case("/remote-control-setup");
        if is_domain_command && args.trim().is_empty() {
            self.entering_remote_domain = false;
            let custom = config::Config::load()
                .is_ok_and(|config| config.remote_tls()["domain"].is_string());
            self.picker = Some(Picker {
                kind: PickKind::RemoteDomain,
                title: "Remote-control setup".into(),
                results: vec![
                    ("0.0.0.0".into(), "local".into()),
                    ("Custom domain".into(), "custom".into()),
                    ("Port selection".into(), "port".into()),
                    ("Path selection".into(), "path".into()),
                ],
                selected: usize::from(custom),
                filter: String::new(),
            });
            return true;
        }
        if self.entering_remote_domain || is_domain_command {
            let domain = if is_domain_command {
                args.trim()
            } else {
                trimmed
            };
            if self.domain_setup.is_some() {
                self.history.push((
                    "! ".into(),
                    "A certificate check is already running.".into(),
                ));
            } else {
                self.entering_remote_domain = false;
                let domain = domain.to_owned();
                let (send, receive) = mpsc::channel();
                self.domain_setup = Some((true, receive));
                self.history.push((
                    "ⓘ ".into(),
                    "Checking DNS and requesting a certificate…".into(),
                ));
                std::thread::spawn(move || {
                    let _ = send.send(crate::remote_tls::configure(&domain));
                });
            }
            return true;
        }
        if let Some(args) = crate::goal::args(trimmed) {
            self.goal(args);
            return true;
        }
        if let Some((name, args)) = crate::routines::command_args(trimmed) {
            self.input.remember(&format!("/{name}"));
            self.open_native_command(name, args);
            return true;
        }
        if let Some((name, args)) = crate::mcp::command_args(trimmed) {
            self.input.remember(&format!("/{name}"));
            self.open_bridge_command(name, args);
            return true;
        }
        self.input.remember(trimmed);
        if let Some(args) = crate::search_api::command_args(trimmed) {
            if args.is_empty() {
                self.open_search_api();
            } else {
                self.history
                    .push(("! ".into(), crate::search_api::INLINE_KEY_ERROR.into()));
            }
            return true;
        }
        if let Some(feature) = [Feature::Recap, Feature::Suggestion]
            .into_iter()
            .find(|feature| {
                command
                    .strip_prefix('/')
                    .is_some_and(|name| name.eq_ignore_ascii_case(feature.command()))
            })
        {
            self.after_turn_command(feature, args);
            return true;
        }
        if command.eq_ignore_ascii_case("/agents") {
            self.agents_command(args);
            return true;
        }
        if command.eq_ignore_ascii_case("/companion") {
            self.companion_command(args.trim());
            return true;
        }
        if command.eq_ignore_ascii_case("/fast") {
            self.open_fast(args);
            return true;
        }
        if command.eq_ignore_ascii_case("/update") {
            if let Err(error) = crate::update::arguments(args) {
                self.history.push(("! ".into(), error.to_string()));
            } else if self.update.is_some() {
                self.history
                    .push(("ⓘ ".into(), "An update check is already running.".into()));
            } else {
                let (send, receive) = mpsc::channel();
                let args = args.to_owned();
                std::thread::spawn(move || {
                    let _ = send.send(crate::update::run(&args));
                });
                self.update = Some(receive);
                self.history
                    .push(("ⓘ ".into(), "Checking for an Eirene release…".into()));
            }
            return true;
        }
        if command.eq_ignore_ascii_case("/restart") {
            if !args.trim().is_empty() {
                self.history.push(("! ".into(), "use /restart".into()));
            } else if self.updates.is_some() || self.update.is_some() || self.background_idle {
                self.history.push((
                    "! ".into(),
                    "Wait for the current work to finish before restarting.".into(),
                ));
            } else {
                self.restart_requested = true;
            }
            return true;
        }
        if command.eq_ignore_ascii_case("/bg") {
            if !args.trim().is_empty() {
                self.history.push((
                    "! ".into(),
                    "/bg takes no text; it keeps this session running exactly as it is".into(),
                ));
            } else if self.active_provider.is_none() {
                self.history
                    .push(("! ".into(), "no provider selected; run /connect".into()));
            } else {
                self.detach_requested = true;
            }
            return true;
        }
        if command.eq_ignore_ascii_case("/ps") {
            self.open_processes();
            return true;
        }
        if let Some((security, base)) = crate::git_diff::review_command(trimmed) {
            self.open_review(security, base);
            return true;
        }
        match trimmed {
            "/undo" => self.undo(),
            command if command.starts_with("/undo ") => {
                self.history.push(("! ".into(), "use /undo".into()))
            }
            "/exit" | "/quit" => return false,
            "/subagents" => self.subagents(""),
            command if command.starts_with("/subagents ") => self.subagents(command[11..].trim()),
            "/artifacts" => self.artifact_command(""),
            command if command.starts_with("/artifacts ") => {
                self.artifact_command(command.trim_start_matches("/artifacts "))
            }
            "/sessions" => self.open_sessions(""),
            "/model" => self.open_models(),
            "/connect" => self.open_connections(),
            "/connect ollama" => self.open_ollama_connections(),
            command if command.starts_with("/connect ") => {
                self.connect_provider(command[9..].trim().to_owned());
            }
            "/theme" => self.open_themes(),
            command if command.starts_with("/theme ") => self.set_theme(&command[7..]),
            "/think" => self.set_thinking(""),
            command if command.starts_with("/think ") => self.set_thinking(&command[7..]),
            "/clear" => self.clear_session(),
            "/memory" => self.memory_command(""),
            command if command.starts_with("/memory ") => self.memory_command(&command[8..]),
            "/plan" => self.show_plan(""),
            command if command.starts_with("/plan ") => self.show_plan(&command[6..]),
            "/usage" => self.show_usage(),
            "/compact" => self.compact(),
            "/btw" => self.history.push((
                "! ".into(),
                "give me something to ask, e.g. /btw what does chmod 755 do".into(),
            )),
            command if command.starts_with("/btw ") => self.ask_aside(command[5..].trim()),
            command if command.starts_with("/model ") => self.set_model(command[7..].trim()),
            command
                if command.starts_with("/sessions import ")
                    || command.starts_with("/sessions export ") =>
            {
                self.session_file_command(&command[10..]);
            }
            command if command.starts_with("/sessions search ") => {
                self.open_sessions(command.trim_start_matches("/sessions search "));
            }
            "/diff" => self.open_diff(""),
            command if command.starts_with("/diff ") => self.open_diff(&command[6..]),
            "/notification" => self.notification_command(""),
            command if command.starts_with("/notification ") => {
                self.notification_command(&command[14..])
            }
            "/config" => self.edit_config = true,
            "/help" => self.open_help(),
            "/keybindings" => self.reference = Some(ReferencePopup::new(true, false)),
            "/pwd" => self
                .history
                .push(("ⓘ ".into(), self.workspace.display().to_string())),
            command if command.starts_with('/') => {
                self.open_bridge_command("skill-command", command)
            }
            _ => self.start_prompt(draft),
        }
        true
    }

    fn copy_selection(&self) -> Option<String> {
        (self.connection_prompt.is_none() && self.mcp_input.is_none() && self.picker.is_none())
            .then(|| self.input.selected_text())
            .flatten()
            .or_else(|| {
                self.chat_selection
                    .as_ref()
                    .map(ChatSelection::text)
                    .filter(|text| !text.is_empty())
            })
    }

    fn copy_text(&mut self, output: &mut impl Write, text: String) -> io::Result<()> {
        let count = text.chars().count();
        self.clipboard.clone_from(&text);
        copy_chat_text(output, text)?;
        self.copy_feedback = Some((count, Instant::now() + Duration::from_secs(3)));
        Ok(())
    }

    fn paste_input(&mut self, text: Option<String>) {
        self.slash_hidden = false;
        let text = text
            .filter(|text| !text.is_empty())
            .map(|text| safe_paste(&text));
        if let Some(text) = &text {
            if text.is_empty() {
                return;
            }
            let first = text.trim_start().trim_start_matches(['\\', '\'', '"']);
            if text.len() > 64 * 1024
                || !first.starts_with(['/', '~', '.']) && !first.starts_with("file://")
            {
                self.input.paste(text.clone());
                return;
            }
        }
        let remaining = 10_usize.saturating_sub(self.input.file_count());
        let workspace = self.workspace.clone();
        let fallback = text
            .clone()
            .or_else(|| (!self.clipboard.is_empty()).then(|| self.clipboard.clone()));
        let deadline = Instant::now() + Duration::from_secs(if text.is_some() { 3 } else { 12 });
        let (send, receiver) = mpsc::channel();
        self.paste = Some(PendingPaste {
            receiver,
            fallback,
            deadline,
        });
        std::thread::spawn(move || {
            let result = crate::attachments::paste(&workspace, text, remaining);
            let _ = send.send(result);
        });
    }

    fn poll_paste(&mut self) -> bool {
        let Some(paste) = &self.paste else {
            return false;
        };
        let result = match paste.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) if Instant::now() < paste.deadline => return false,
            Err(TryRecvError::Empty) => Err(io::Error::other("clipboard request timed out")),
            Err(TryRecvError::Disconnected) => Err(io::Error::other("clipboard helper stopped")),
        };
        let paste = self.paste.take().expect("paste is pending");
        match result {
            Ok(result) => {
                let mut handled = false;
                for warning in result["warnings"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                {
                    self.history.push(("! ".into(), warning.to_owned()));
                    handled = true;
                }
                for file in result["files"].as_array().into_iter().flatten() {
                    self.input.attach(file.clone());
                    handled = true;
                }
                if let Some(text) = result["text"].as_str() {
                    self.input.paste(safe_paste(text));
                } else if !handled {
                    if let Some(text) = paste.fallback {
                        self.input.paste(safe_paste(&text));
                    } else {
                        self.history.push((
                            "ⓘ ".into(),
                            "No image or text found on the clipboard".into(),
                        ));
                    }
                }
            }
            Err(error) => {
                if let Some(text) = paste.fallback {
                    self.input.paste(safe_paste(&text));
                } else {
                    self.history.push((
                        "! ".into(),
                        format!("Could not paste from the clipboard: {error}"),
                    ));
                }
            }
        }
        true
    }

    fn working_tick(&self) -> u128 {
        self.prompt_started.elapsed().as_millis() / if self.reduce_motion { 1000 } else { 100 }
    }

    fn working_level(&self) -> usize {
        let idle = self.prompt_activity.elapsed().as_secs();
        [5, 15, 30, 60]
            .into_iter()
            .filter(|&threshold| idle >= threshold)
            .count()
    }

    fn open_review(&mut self, security: bool, base: &str) {
        if self.updates.is_some() {
            self.history.push((
                "! ".into(),
                "Finish the current turn before starting a review".into(),
            ));
            return;
        }
        let workspace = self.workspace.clone();
        let base = base.to_owned();
        let cancellation = Arc::new(Cancellation::default());
        let worker = cancellation.clone();
        let (send, receiver) = mpsc::channel();
        self.updates = Some(ActiveTurn {
            receiver,
            cancellation,
        });
        std::thread::spawn(move || {
            let result = crate::git_diff::review(&workspace, &base, security, &worker);
            let _ = send.send(Update::ReviewReady(result));
        });
    }

    fn undo(&mut self) {
        if self.updates.is_some() {
            self.history.push((
                "! ".into(),
                "Finish the current turn before undoing edits".into(),
            ));
            return;
        }
        let Some(id) = self.resume.as_deref() else {
            self.history
                .push(("ⓘ ".into(), "Nothing to undo in this session".into()));
            return;
        };
        let outcome = sessions::undo_recovery(&self.directory, id, &self.workspace);
        match outcome {
            Ok(report) => self
                .history
                .push(("ⓘ ".into(), crate::terminal_text(&report))),
            Err(err) => self.history.push(("! ".into(), err.to_string())),
        }
    }

    fn save_remote_path(&mut self, path: Option<&str>) {
        match config::Config::save_remote_path(path) {
            Ok(()) => {
                let setting = path.unwrap_or("a random path");
                self.history.push((
                    "ⓘ ".into(),
                    format!("The next remote-control listener will use {setting}."),
                ));
            }
            Err(error) => self.history.push(("! ".into(), error.to_string())),
        }
    }

    fn save_remote_port(&mut self, port: Option<u16>) {
        match config::Config::save_remote_port(port) {
            Ok(()) => {
                let setting =
                    port.map_or_else(|| "a random port".into(), |port| format!("port {port}"));
                self.history.push((
                    "ⓘ ".into(),
                    format!("The next remote-control listener will use {setting}."),
                ));
            }
            Err(error) => self.history.push(("! ".into(), error.to_string())),
        }
    }

    fn remote_frame(&mut self, width: u16, height: u16) -> Frame {
        std::mem::swap(&mut self.transcript_scroll, &mut self.remote_scroll);
        std::mem::swap(&mut self.diff_offset, &mut self.remote_diff_offset);
        if let Some(reference) = &mut self.reference {
            std::mem::swap(&mut reference.offset, &mut self.remote_overlay_offset);
        }
        if let Some(aside) = &mut self.aside {
            std::mem::swap(&mut aside.offset, &mut self.remote_aside_offset);
        }
        let frame = if let Some(diff) = &self.diff {
            let mut frame = Frame::new(width, height, self.palette.background);
            frame.diff_full = true;
            self.draw_diff(
                &mut frame,
                diff,
                usize::from(width - 2),
                usize::from(height - 2),
            );
            frame
        } else {
            self.frame(width, height)
        };
        if let Some(aside) = &mut self.aside {
            std::mem::swap(&mut aside.offset, &mut self.remote_aside_offset);
        }
        if let Some(reference) = &mut self.reference {
            std::mem::swap(&mut reference.offset, &mut self.remote_overlay_offset);
        }
        std::mem::swap(&mut self.diff_offset, &mut self.remote_diff_offset);
        std::mem::swap(&mut self.transcript_scroll, &mut self.remote_scroll);
        frame
    }

    fn remote_command(&mut self, args: &str) {
        let notice = match args {
            "stop" => {
                self.remote = None;
                self.remote_device = None;
                Ok("Remote control stopped.".into())
            }
            "" => {
                if self.remote.is_none() {
                    let id = self.resume.as_ref().or(self.pending_id.as_ref());
                    let result = id
                        .ok_or_else(|| io::Error::other("No session to share"))
                        .and_then(|id| {
                            let title = sessions::transcript(&self.directory, id).ok().map_or_else(
                                || "Untitled session".into(),
                                |saved| saved.session.name,
                            );
                            crate::remote_control::Remote::start(id.clone(), title)
                        });
                    self.remote_scroll = None;
                    self.remote_overlay_offset = 0;
                    self.remote_aside_offset = 0;
                    self.remote_diff_offset = 0;
                    match result {
                        Ok(remote) => self.remote = Some(remote),
                        Err(error) => {
                            self.history.push(("! ".into(), error.to_string()));
                            return;
                        }
                    }
                }
                let remote = self.remote.as_ref().unwrap();
                if let Some(ca) = &remote.ca {
                    self.history.push(("ⓘ ".into(), format!(
                        "For local HTTPS, install and trust this certificate on the phone first:\n{}",
                        ca.display(),
                    )));
                }
                self.picker = Some(Picker {
                    kind: PickKind::RemoteLink,
                    title: "Remote control · pairing link".into(),
                    results: vec![
                        (remote.link.clone(), "open".into()),
                        ("Copy link".into(), "copy".into()),
                        ("Close".into(), "close".into()),
                    ],
                    selected: 0,
                    filter: String::new(),
                });
                return;
            }
            _ => Err("Use /remote-control or /remote-control stop"),
        };
        match notice {
            Ok(message) => self.history.push(("ⓘ ".into(), message)),
            Err(error) => self.history.push(("! ".into(), error.into())),
        }
    }

    fn poll_remote(&mut self, refresh: bool) -> bool {
        let Some(remote) = &self.remote else {
            return false;
        };
        if self.resume.as_ref().or(self.pending_id.as_ref()) != Some(&remote.session) {
            self.remote = None;
            self.remote_device = None;
            return true;
        }
        let pairing = remote.pairing();
        let actions = remote.actions.try_iter().take(8).collect::<Vec<_>>();
        let device = remote.device();
        let viewport_changed = !actions.is_empty();
        let mut changed = self.remote_device != device
            || actions.iter().any(|action| {
                !matches!(
                    action,
                    crate::remote_control::Action::Scroll { .. }
                        | crate::remote_control::Action::Resize { .. }
                )
            });
        self.remote_device = device;
        for action in actions {
            use crate::remote_control::Action;
            let prompt_id = self.remote_prompt.map(|id| id.to_string());
            match action {
                Action::Resize { columns, rows } => {
                    self.remote_size = (columns.clamp(24, 240), rows.clamp(16, 100));
                }
                Action::Scroll { lines } => {
                    let (width, height) = self.remote_size;
                    let key = if lines < 0 {
                        KeyCode::Up
                    } else {
                        KeyCode::Down
                    };
                    let step = usize::from(lines.unsigned_abs()).clamp(1, 12);
                    if let Some(reference) = &mut self.reference {
                        std::mem::swap(&mut reference.offset, &mut self.remote_overlay_offset);
                        for _ in 0..step {
                            reference.scroll(key, width, height);
                        }
                        std::mem::swap(&mut reference.offset, &mut self.remote_overlay_offset);
                    } else if let Some(aside) = &mut self.aside {
                        let (_, overflow) = aside.layout(
                            width,
                            height,
                            self.palette,
                            &self.theme,
                            self.accessible_icons,
                        );
                        self.remote_aside_offset = if lines < 0 {
                            self.remote_aside_offset.min(overflow).saturating_sub(step)
                        } else {
                            self.remote_aside_offset.saturating_add(step).min(overflow)
                        };
                    } else if self.diff.is_some() {
                        let frame = self.remote_frame(width, height);
                        std::mem::swap(&mut self.diff_offset, &mut self.remote_diff_offset);
                        self.scroll_diff(key, step, &frame);
                        std::mem::swap(&mut self.diff_offset, &mut self.remote_diff_offset);
                    } else {
                        let page = if lines < 0 {
                            KeyCode::PageUp
                        } else {
                            KeyCode::PageDown
                        };
                        std::mem::swap(&mut self.transcript_scroll, &mut self.remote_scroll);
                        let selection = self.chat_selection.take();
                        self.scroll_transcript(page, step);
                        self.chat_selection = selection;
                        std::mem::swap(&mut self.transcript_scroll, &mut self.remote_scroll);
                    }
                }
                Action::Dismiss => {
                    if self.reference.take().is_none()
                        && (self.diff.is_some() || self.diff_read.is_some())
                    {
                        self.close_diff();
                    }
                }
                Action::Send { text, file }
                    if self.updates.is_none()
                        && self.picker.is_none()
                        && !self.entering_remote_domain
                        && !self.entering_remote_port
                        && !self.entering_remote_path
                        && self.connection_prompt.is_none()
                        && self.mcp_input.is_none()
                        && self.freeform_answer.is_none()
                        && (file.is_some() || !text.trim().is_empty())
                        && text.len() <= 16000 =>
                {
                    self.remote_notice = None;
                    let command = text.trim().split_whitespace().next().unwrap_or_default();
                    if command.starts_with('/') && !REMOTE_COMMANDS.contains(&command) {
                        self.remote_notice = Some("This command is available from the terminal.");
                    } else if !command.starts_with('/') && self.active_provider.is_none() {
                        self.remote_notice = Some("Select a model in the terminal first.");
                    } else if let Some(file) = file {
                        if command.starts_with('/') {
                            self.remote_notice =
                                Some("Attach files to a message rather than a slash command.");
                        } else {
                            match crate::attachments::remote_file(&file.name, &file.data) {
                                Ok(file) => {
                                    let text = if text.trim().is_empty() {
                                        "See attached file.".into()
                                    } else {
                                        text
                                    };
                                    self.input.remember(&text);
                                    self.start_prompt(Draft {
                                        text,
                                        files: vec![file],
                                    });
                                }
                                Err(error) => {
                                    self.history.push(("! ".into(), error.to_string()));
                                    self.remote_notice = Some(
                                        "The file could not be attached. Check the session output.",
                                    );
                                }
                            }
                        }
                    } else {
                        if command.starts_with('/') {
                            self.history.push(("❯ ".into(), text.clone()));
                        }
                        let mut local_input = std::mem::take(&mut self.input);
                        self.input.insert(text.chars());
                        self.submit();
                        std::mem::swap(&mut self.input, &mut local_input);
                        self.input.remember(&text);
                    }
                }
                Action::StopTurn => {
                    if let Some(active) = &self.updates {
                        active.cancellation.cancel();
                    }
                }
                Action::Choose { prompt, choice } if prompt_id.as_deref() == Some(&prompt) => {
                    if let Some(picker) = &mut self.picker
                        && matches!(
                            picker.kind,
                            PickKind::Approval { .. }
                                | PickKind::Question(Some(_))
                                | PickKind::ClearPlan
                        )
                        && let Some(index) =
                            picker.results.iter().position(|(_, key)| *key == choice)
                    {
                        picker.filter.clear();
                        picker.selected = index;
                        self.pick(KeyCode::Enter, KeyModifiers::NONE);
                    }
                }
                Action::Answer { prompt, text }
                    if prompt_id.as_deref() == Some(&prompt)
                        && !text.trim().is_empty()
                        && text.len() <= 4000 =>
                {
                    if let Some(picker) = &mut self.picker
                        && matches!(picker.kind, PickKind::Question(Some(_)))
                        && let Some(index) =
                            picker.results.iter().position(|(_, key)| key == "freeform")
                    {
                        picker.filter.clear();
                        picker.selected = index;
                        self.pick(KeyCode::Enter, KeyModifiers::NONE);
                        if let Some(answer) = self.freeform_answer.take() {
                            let _ = answer.send(Some(text));
                            self.companion.asked = false;
                        }
                    }
                }
                _ => {}
            }
        }
        if self
            .picker
            .as_ref()
            .is_none_or(|picker| matches!(picker.kind, PickKind::RemoteLink))
            && self.freeform_answer.is_none()
            && !self.entering_remote_domain
            && let Some((code, title)) = pairing
        {
            self.picker = Some(Picker {
                kind: PickKind::RemotePair(code),
                title,
                results: vec![
                    ("Deny device".into(), "deny".into()),
                    ("Approve device".into(), "allow".into()),
                ],
                selected: 0,
                filter: String::new(),
            });
            changed = true;
        }
        if self.remote_device.is_none() || (!changed && !refresh && !viewport_changed) {
            return changed;
        }
        let prompt = self.picker.as_ref().and_then(|picker| {
            let id = self.remote_prompt?;
            if !matches!(picker.kind, PickKind::Approval { .. } | PickKind::Question(Some(_)) | PickKind::ClearPlan) {
                return None;
            }
            let mut title = picker.title.clone();
            if let PickKind::Approval { reason, .. } = &picker.kind {
                title.push_str(&format!("\n{reason}"));
            }
            Some(serde_json::json!({
                "id": id, "title": title,
                "choices": picker.results.iter().filter(|(_, key)| key != "freeform").collect::<Vec<_>>(),
                "freeform": picker.results.iter().any(|(_, key)| key == "freeform"),
            }))
        });
        let (width, height) = self.remote_size;
        let frame = if self.connection_prompt.is_none()
            && self.mcp_input.is_none()
            && self.picker.as_ref().is_none_or(|picker| {
                matches!(
                    picker.kind,
                    PickKind::Approval { .. } | PickKind::Question(_) | PickKind::ClearPlan
                )
            }) {
            Some(self.remote_frame(width, height).remote_view(self.palette))
        } else {
            None
        };
        let Some(remote) = &self.remote else {
            return changed;
        };
        let commands = HELP_SECTIONS
            .iter()
            .flat_map(|(_, rows)| rows.iter())
            .filter(|(name, _)| REMOTE_COMMANDS.contains(name))
            .collect::<Vec<_>>();
        remote.publish(serde_json::json!({
            "status": "ready", "title": remote.title, "frame": frame, "busy": self.updates.is_some(),
            "notice": self.remote_notice.or_else(|| (self.diff_read.is_some() && self.diff.is_none()).then_some("Reading Git changes…")), "commands": commands,
            "prompt": prompt,
            "artifacts": crate::artifacts::remote_list(&remote.session).unwrap_or_default(),
        }));
        changed
    }

    fn start_prompt(&mut self, draft: Draft) {
        self.start_prompt_with_instruction(draft, None);
    }

    fn start_prompt_with_instruction(&mut self, draft: Draft, instruction: Option<String>) {
        self.start_prompt_as(draft, instruction, None);
    }

    fn start_prompt_as(
        &mut self,
        Draft { text: input, files }: Draft,
        instruction: Option<String>,
        mode_override: Option<&'static str>,
    ) {
        self.chat_selection = None;
        let goal = self.current_goal();
        self.goal_running = instruction.is_none()
            && goal
                .as_ref()
                .is_some_and(|goal| goal.status == crate::goal::Status::Active);
        self.goal_footer = goal.and_then(|goal| goal.footer());
        self.reset_after_turn();
        self.question_options = None;
        self.active_tools.clear();
        self.companion.asked = false;
        let seed = self.fixture_seed.map_or_else(
            || uuid::Uuid::new_v4().as_u128() as usize,
            |seed| seed >> 16,
        );
        self.working_verb = WORKING_VERBS[seed % WORKING_VERBS.len()];
        self.prompt_started = Instant::now();
        self.prompt_activity = self.prompt_started;
        self.preparing_prompt = true;
        self.turn_note = None;
        self.transcript_scroll = None;
        let directory = self.directory.clone();
        let workspace = self.workspace.clone();
        let resume = self.resume.clone();
        let provider = self.provider.clone();
        let model = self.model.clone();
        let mode = mode_override.unwrap_or(self.mode.key());
        let full_access = mode_override.is_none() && self.full_access;
        let sandbox_read_only = self.sandbox_read_only;
        let (send, receive) = mpsc::channel();
        let pending_id = self.pending_id.clone();
        self.history.push(("❯ ".into(), input.clone()));
        self.answer_row = Some(self.history.len());
        self.history.push((String::new(), String::new()));
        let cancellation = Arc::new(Cancellation::default());
        self.updates = Some(ActiveTurn {
            receiver: receive,
            cancellation: Arc::clone(&cancellation),
        });
        std::thread::spawn(move || {
            let result = (|| {
                let mut prepared = turn::Turn::prepare(turn::Request {
                    directory: &directory,
                    resume: resume.as_deref(),
                    pending_id: pending_id.as_deref(),
                    workspace: Some(&workspace),
                    provider: provider.as_deref(),
                    model,
                    timeout: None,
                    max_tokens: None,
                })?;
                if pending_id.is_some() {
                    prepared.start_session()?;
                    let _ = send.send(Update::SessionSaved(prepared.session_id().to_owned()));
                }
                let mut turn = FinishedTurn {
                    id: prepared.session_id().to_owned(),
                    exchange: (input.clone(), String::new()),
                    name_session: prepared.needs_first_turn_title(),
                    model: prepared.model.clone(),
                    workspace: prepared.workspace.clone(),
                    provider: prepared.provider(),
                    note: None,
                    usage: ollama::Usage::default(),
                };
                let wait = |response: mpsc::Receiver<Option<String>>| loop {
                    cancellation.check()?;
                    match response.recv_timeout(Duration::from_millis(100)) {
                        Ok(answer) => return Ok(answer),
                        Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                };
                let approve = |approval| {
                    let (answer, response) = mpsc::channel();
                    send.send(Update::Approval(approval, answer))
                        .map_err(|_| io::Error::other("terminal closed"))?;
                    wait(response)
                };
                let ask_user = |question: &str, choices, freeform| {
                    let (answer, response) = mpsc::channel();
                    send.send(Update::Question {
                        question: question.to_owned(),
                        choices,
                        freeform,
                        plan: mode == "plan",
                        answer,
                    })
                    .map_err(|_| io::Error::other("terminal closed"))?;
                    wait(response)
                };
                let mut response = String::new();
                let completed = prepared.execute(
                    &input,
                    instruction.as_deref(),
                    &mut response,
                    Some(&cancellation),
                    turn::ToolUi {
                        artifacts: true,
                        mode,
                        options: turn::RunOptions {
                            sandbox_read_only,
                            ..Default::default()
                        },
                        full_access,
                        files: &files,
                        ask: Some(&ask_user),
                        approve: Some(&approve),
                        activity: &|event| {
                            let _ = send.send(Update::Tool(event));
                        },
                    },
                    |text| {
                        send.send(Update::Text(text.to_owned()))
                            .map_err(|_| io::Error::other("terminal closed"))
                    },
                );
                if completed.is_err() && directory.join(format!("{}.jsonl", turn.id)).is_file() {
                    let _ = send.send(Update::SessionSaved(turn.id.clone()));
                }
                let completed = completed?;
                turn.note = sessions::format_turn_note(
                    completed.seconds,
                    completed.usage.output_tokens,
                    "completed",
                    Some(completed.finished),
                );
                turn.exchange.1 = response;
                turn.usage = completed.usage;
                Ok(turn)
            })();
            let _ = send.send(Update::Finished(result));
        });
    }

    fn scrollbar_mouse(&mut self, frame: &Frame, mouse: &event::MouseEvent) -> bool {
        let target = match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.scrollbar_drag = None;
                let Some((target, bar)) = frame.scrollbar_at(mouse.row, mouse.column) else {
                    return false;
                };
                let index = usize::from(mouse.row - bar.top);
                if bar.thumb_rows.contains(&index) {
                    self.scrollbar_drag = Some(ScrollbarDrag {
                        target,
                        start_row: mouse.row,
                        start_offset: bar.offset,
                        grab: index - bar.thumb_rows.start,
                    });
                    return true;
                }
                let offset = if index < bar.thumb_rows.start {
                    bar.offset.saturating_sub(bar.height)
                } else {
                    (bar.offset + bar.height).min(bar.max_offset)
                };
                self.set_scrollbar_offset(target, bar.max_offset, offset);
                return true;
            }
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
                let Some(drag) = self.scrollbar_drag else {
                    return mouse.kind == MouseEventKind::Up(MouseButton::Left)
                        && frame.scrollbar_at(mouse.row, mouse.column).is_some();
                };
                if mouse.kind == MouseEventKind::Up(MouseButton::Left) {
                    self.scrollbar_drag = None;
                }
                drag
            }
            _ => return false,
        };
        if let Some(bar) = frame.scrollbar(target.target) {
            let offset = target.offset(bar, mouse.row);
            self.set_scrollbar_offset(target.target, bar.max_offset, offset);
        }
        true
    }

    fn set_scrollbar_offset(&mut self, target: ScrollTarget, max: usize, offset: usize) {
        match target {
            ScrollTarget::Transcript => {
                let rows_back = max - offset;
                if rows_back == 0 {
                    self.scroll_transcript(KeyCode::Char('e'), 0);
                } else if let Some(scroll) = &mut self.transcript_scroll {
                    scroll.rows_back = rows_back;
                } else {
                    self.scroll_transcript(KeyCode::PageUp, rows_back);
                }
            }
            ScrollTarget::Popup => {
                if let Some(popup) = &mut self.reference {
                    popup.offset = offset;
                } else if let Some(aside) = &mut self.aside {
                    aside.offset = offset;
                }
            }
            ScrollTarget::Diff => self.diff_offset = offset,
            ScrollTarget::Process => {
                if let Some(view) = &mut self.process_view {
                    view.offset = max - offset;
                }
            }
        }
    }

    fn scroll_transcript(&mut self, key: KeyCode, page: usize) {
        self.chat_selection = None;
        match key {
            KeyCode::PageUp => {
                let scroll = self
                    .transcript_scroll
                    .get_or_insert_with(|| TranscriptScroll {
                        entries: self.history.len(),
                        answer_tail: self
                            .answer_row
                            .map(|index| (index, self.history[index].1.len())),
                        rows_back: 0,
                        unread_message: false,
                    });
                scroll.rows_back = scroll.rows_back.saturating_add(page);
            }
            KeyCode::PageDown => {
                if let Some(scroll) = &mut self.transcript_scroll {
                    scroll.rows_back = scroll.rows_back.saturating_sub(page);
                    if scroll.rows_back == 0 {
                        self.transcript_scroll = None;
                    }
                }
            }
            KeyCode::Char('e') => self.transcript_scroll = None,
            _ => {}
        }
    }

    fn markdown_rows(
        &self,
        index: usize,
        source: &str,
        width: usize,
    ) -> std::rc::Rc<[crate::aside_markup::Line]> {
        let mut cache = self.markdown.borrow_mut();
        if let Some(rendered) = cache.get(&index)
            && rendered.width == width
            && rendered.source_len == source.len()
            && rendered.palette == self.palette
        {
            return rendered.lines.clone();
        }
        let lines = std::rc::Rc::from(crate::chat_markdown::render(
            source,
            width,
            wrap_notice,
            wrap,
            self.palette,
        ));
        cache.insert(
            index,
            RenderedMarkdown {
                source_len: source.len(),
                width,
                palette: self.palette,
                lines: std::rc::Rc::clone(&lines),
            },
        );
        lines
    }

    fn transcript_window(
        &self,
        columns: usize,
        room: usize,
        banner_rows: usize,
        requested: usize,
    ) -> TranscriptWindow {
        let mut lines = VecDeque::new();
        let scroll = self.transcript_scroll.as_ref();
        let entries = scroll.map_or(self.history.len(), |scroll| scroll.entries);
        let top = requested.saturating_add(room);
        let mut seen = 0;
        let mut pinned = None;
        let mut top_is_prompt = false;
        if room > 0 {
            for (index, (prefix, text)) in self.history[..entries].iter().enumerate().rev() {
                let text = match scroll.and_then(|scroll| scroll.answer_tail) {
                    Some((answer_row, len)) if index == answer_row => &text[..len],
                    _ => text,
                };
                let group_title;
                let text = if let Some(group) = self.live_tool_groups.get(&index) {
                    group_title = group.title(&self.live_tool_cards, self.accessible_icons);
                    &group_title
                } else if let Some(card) = self.live_tool_cards.get(&index) {
                    if let Some(group) = card.group.and_then(|row| self.live_tool_groups.get(&row))
                    {
                        let visible = &group.rows[group.hidden()..];
                        if !visible.contains(&index) {
                            continue;
                        }
                        let view = if group.auto {
                            &None
                        } else if visible.first() == Some(&index) {
                            &card.first
                        } else {
                            &card.following
                        };
                        view.as_ref()
                            .unwrap_or(&card.standalone)
                            .text(card.open || group.auto && !card.diff_rows.is_empty())
                    } else {
                        card.standalone.text(card.open)
                    }
                } else {
                    text
                };
                let user = prefix == "❯ ";
                let inset = match prefix.as_str() {
                    "ⓘ " | "! " => 0,
                    "" | "plain" => 3,
                    _ => 1,
                };
                let width = columns + 2 - 2 * usize::from(inset);
                let tool_detail_start = if prefix == "tool" {
                    text.split_once('\n')
                        .map(|(header, _)| wrap_notice(header, width).len())
                } else {
                    None
                };
                let styled_diff = self
                    .live_tool_cards
                    .get(&index)
                    .is_some_and(|card| !card.diff_rows.is_empty());
                let rendered = prefix
                    .is_empty()
                    .then(|| self.markdown_rows(index, text.trim_end(), width));
                if seen >= top
                    && let Some(lines) = &rendered
                {
                    seen += lines.len() + usize::from(index != 0);
                    continue;
                }
                let wrapped = if rendered.is_some() {
                    Vec::new()
                } else if styled_diff {
                    text.split('\n').map(str::to_owned).collect()
                } else if inset == 0 {
                    wrap_notice(&format!("{prefix}{text}"), width)
                } else if prefix == "plain" {
                    wrap(text.trim_end(), width)
                } else if matches!(prefix.as_str(), "tool" | "tool group") {
                    wrap_notice(text, width)
                } else if user {
                    let text = text.replace('\n', "\n  ");
                    wrap_notice(&format!("{prefix}{text}"), width)
                } else {
                    wrap(&format!("{prefix}{text}"), width)
                };
                let plain: Vec<_> = wrapped
                    .into_iter()
                    .map(|text| crate::aside_markup::Line {
                        text,
                        ..Default::default()
                    })
                    .collect();
                for (line_index, line) in rendered
                    .as_deref()
                    .unwrap_or(&plain)
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(line_index, line)| (Some(line_index), Some(line)))
                    .chain(
                        (index != 0
                            && !self
                                .live_tool_cards
                                .get(&index)
                                .is_some_and(|card| card.group.is_some()))
                        .then_some((None, None)),
                    )
                {
                    seen += 1;
                    let prompt_start = prefix == "❯ " && line_index == Some(0);
                    if seen == top {
                        top_is_prompt = prompt_start;
                    }
                    if seen > top {
                        if requested > 0 && !top_is_prompt && pinned.is_none() && prompt_start {
                            let summary = text.split_whitespace().collect::<Vec<_>>().join(" ");
                            pinned = Some((summary, seen - room));
                        }
                        continue;
                    }
                    if seen <= requested {
                        continue;
                    }
                    let tool = (matches!(prefix.as_str(), "◆ " | "tool" | "tool group")
                        && line_index.is_some())
                    .then_some(index);
                    lines.push_front(TranscriptLine {
                        text: line.map_or_else(String::new, |line| line.text.clone()),
                        markdown: line.map_or_else(Vec::new, |line| line.spans.clone()),
                        copy: line.map_or(CopyText::All, |line| line.copy),
                        tool,
                        diff_row: line_index.filter(|_| styled_diff),
                        tool_detail: line_index
                            .zip(tool_detail_start)
                            .is_some_and(|(row, start)| row >= start),
                        inset,
                        user: user && line_index.is_some(),
                        warning: prefix == "! " && line_index.is_some(),
                        recap: prefix.ends_with(" recap: ") && line_index.is_some(),
                    });
                    if lines.len() > room {
                        lines.pop_back();
                    }
                }
            }
        }
        TranscriptWindow {
            lines,
            rows_back: requested.min((seen + banner_rows).saturating_sub(room)),
            history_rows: seen,
            pinned,
        }
    }

    fn companion_placement(
        &mut self,
        width: u16,
        height: u16,
        border: Option<u16>,
    ) -> Option<Placement> {
        self.companion.placement(
            width,
            height,
            border,
            self.accessible_icons,
            self.reduce_motion,
            self.answer_row.is_some(),
        )
    }

    fn clear_slash_scroll(&mut self, output: &mut impl Write) -> io::Result<()> {
        if let Some(mut marquee) = self.slash_scroll.take().and_then(|scroll| scroll.marquee) {
            marquee.clear(output)?;
        }
        Ok(())
    }

    fn draw(
        &mut self,
        output: &mut impl Write,
        previous: &mut Option<Frame>,
        mouse_captured: &mut Option<bool>,
    ) -> io::Result<()> {
        let (width, height) = terminal::size()?;
        if previous
            .as_ref()
            .is_some_and(|frame| frame.width != width || frame.rows.len() != usize::from(height))
        {
            self.companion.resized();
        }
        let mut frame = self.frame(width, height);
        if self.slash_scroll.as_ref().map(|scroll| &scroll.target)
            != frame.slash_scroll_target.as_ref()
        {
            self.clear_slash_scroll(output)?;
            self.slash_scroll = frame.slash_scroll_target.clone().map(SlashScroll::new);
        }
        if frame.overlay.is_none()
            && self.picker.is_none()
            && !frame.diff_full
            && let Some(selection) = &self.chat_selection
        {
            selection.apply(&mut frame);
        }
        if frame.transcript_rows > 0 && std::mem::take(&mut self.recap_pending) {
            self.offer_recap(frame.transcript_length, frame.transcript_rows);
        }
        if let Some(drag) = self.scrollbar_drag {
            let bar = match drag.target {
                ScrollTarget::Transcript => frame.transcript_scrollbar.as_mut(),
                ScrollTarget::Popup => frame
                    .overlay
                    .as_mut()
                    .and_then(|popup| popup.scrollbar.as_mut()),
                ScrollTarget::Diff | ScrollTarget::Process => frame.secondary_scrollbar.as_mut(),
            };
            if let Some(bar) = bar {
                bar.active = true;
            }
        }
        frame.companion = self.companion_placement(width, height, frame.composer_border);
        if let Some((count, _)) = self.copy_feedback
            && let Some(border) = frame.composer_border
        {
            let unit = if count == 1 {
                "character"
            } else {
                "characters"
            };
            let label = format!(" Copied {count} {unit} ");
            let cells = label.len() as u16;
            let (row, right) = frame.companion.map_or(
                (border.saturating_sub(1), frame.dock_start.unwrap_or(width)),
                |placement| (placement.rows().end - 1, placement.column()),
            );
            if let Some(column) = right.checked_sub(cells + 1) {
                frame.copy_badge = Some(BottomLink {
                    row,
                    column,
                    cells,
                    label,
                    foreground: self.palette.foreground,
                    background: self.palette.surface,
                });
            }
        }
        if self.picker.is_none()
            && self.reference.is_none()
            && self.aside.is_none()
            && self.connection_prompt.is_none()
            && frame.transcript_rows > 0
            && let Some(scroll) = &mut self.transcript_scroll
        {
            scroll.rows_back = frame.transcript_back;
            if scroll.rows_back == 0 {
                self.transcript_scroll = None;
            }
        }
        let capture_mouse = !matches!(self.mouse_mode, MouseMode::Terminal);
        if Some(capture_mouse) != *mouse_captured {
            if capture_mouse {
                execute!(output, EnableMouseCapture)?;
            } else {
                // Prevent the terminal from translating wheel events into arrow keys.
                execute!(output, DisableMouseCapture, Print("\x1b[?1007l"))?;
            }
            *mouse_captured = Some(capture_mouse);
        }
        let old = previous.as_ref();
        let paint_marquee = self.slash_scroll.as_ref().is_some_and(|scroll| {
            scroll
                .marquee
                .as_ref()
                .is_some_and(|marquee| marquee.needs_paint(scroll.offset))
        });
        let refresh_companion = frame.companion.is_some() && self.companion.needs_repaint();
        if old == Some(&frame) && !paint_marquee && !refresh_companion {
            return Ok(());
        }
        let old_placement = old.and_then(|view| view.companion);
        let sixel = self.companion.is_sixel();
        let erase = if sixel && old_placement != frame.companion {
            old_placement
        } else {
            None
        };
        let repaint = old.filter(|old| frame.comparable_to(old));
        let previews_changed = repaint.is_none_or(|old| old.previews != frame.previews);
        let paint_previews = previews_changed
            || sixel
                && frame.previews.iter().any(|preview| {
                    preview.rows().any(|row| {
                        frame.row_changed(repaint.expect("comparable frame"), usize::from(row))
                    })
                });
        let paint_companion = frame.companion.is_some_and(|placement| {
            refresh_companion
                || old_placement != Some(placement)
                || repaint.is_none()
                || sixel
                    && placement.rows().any(|row| {
                        let old = repaint.expect("comparable frame");
                        frame.row_changed(old, usize::from(row))
                    })
        });

        output.write_all(b"\x1b[?2026h")?;
        let result = (|| {
            if previews_changed {
                self.draft_images.clear(output)?;
            }
            if frame.companion.is_none() {
                self.companion.clear(output)?;
            }
            if repaint.is_none() {
                self.snow_sprites.clear(output)?;
            }
            if old != Some(&frame) {
                frame.paint_rows(old, erase, &mut *output)?;
            }
            self.snow_sprites
                .paint(&frame.snowflakes, frame.snow_tint, output)?;
            if let Some(scroll) = &mut self.slash_scroll
                && let Some(marquee) = &mut scroll.marquee
            {
                marquee.paint(scroll.offset, output)?;
            }
            if let Some(placement) = frame.companion.filter(|_| paint_companion) {
                self.companion.paint(placement, output)?;
            }
            if paint_previews && !frame.previews.is_empty() {
                self.draft_images.paint(&frame.previews, sixel, output)?;
            }
            Ok::<_, io::Error>(())
        })();
        output.write_all(b"\x1b[?2026l")?;
        output.flush()?;
        result?;
        *previous = Some(frame);
        Ok(())
    }

    fn frame(&mut self, width: u16, height: u16) -> Frame {
        let mut frame = Frame::new(width, height, self.palette.background);
        if width < 8 || height < 6 {
            return frame;
        }
        let columns = usize::from(width - 2);
        if let Some(popup) = &self.reference {
            frame.overlay = Some(popup.overlay(width, height, self.palette));
        }
        if let Some(picker) = &self.picker
            && !picker.kind.is_inline()
        {
            frame.line(1, &picker.title, columns, self.palette.foreground);
            let filtering = !picker.filter.is_empty();
            let room = usize::from(height - if filtering { 5 } else { 4 }).min(10);
            let count = picker.visible().count();
            let first = picker
                .selected
                .saturating_sub(room / 2)
                .min(count.saturating_sub(room));
            let mut visible = picker.visible().skip(first).take(room).peekable();
            if visible.peek().is_none() && filtering {
                frame.line(
                    2,
                    &format!("no match for '{}'", picker.filter),
                    columns,
                    self.palette.detail,
                );
            }
            for (row, (label, _)) in visible.enumerate() {
                let focused = row + first == picker.selected;
                let marker = if focused { "❯" } else { " " };
                let label = format!("{marker} {label}");
                let color = if focused {
                    self.palette.foreground
                } else {
                    self.palette.detail
                };
                let row = row as u16 + 2;
                frame.line(row, &label, columns, color);
                if focused {
                    frame.highlight(row, columns);
                }
            }
            if filtering {
                frame.line(
                    height - 2,
                    &format!("Filter: {}", picker.filter),
                    columns,
                    self.palette.detail,
                );
            }
            frame.line(
                height - 1,
                "↑/↓ select · Enter opens · Esc closes",
                columns,
                self.palette.detail,
            );
            return frame;
        }
        if let Some(view) = &self.process_view {
            frame.line(0, &view.title, columns, self.palette.foreground);
            let visible = usize::from(height.saturating_sub(2));
            let lines = view
                .output
                .lines()
                .flat_map(|line| wrap_notice(line, columns))
                .collect::<Vec<_>>();
            let start = lines
                .len()
                .saturating_sub(visible.saturating_add(view.offset))
                .min(lines.len());
            let (thumb, track) = tui_theme::scrollbar_colors(&self.theme);
            frame.secondary_scrollbar =
                Scrollbar::new(width - 1, 1, visible, lines.len(), start, thumb, track);
            frame.process_scroll = true;

            for (index, line) in lines.iter().skip(start).take(visible).enumerate() {
                frame.line(index as u16 + 1, line, columns, self.palette.detail);
            }
            frame.line(
                height - 1,
                "↑/↓ scroll · S stop · Esc closes",
                columns,
                self.palette.detail,
            );
            return frame;
        }
        let width = if let Some(panel) = &self.diff {
            if width < DIFF_DOCK_MIN_WIDTH {
                let label = if self.diff_viewing {
                    "← chat"
                } else {
                    "diff→"
                };
                let (label, cells) = terminal_cells::clip(label, columns.saturating_sub(3));
                let start = width.saturating_sub(cells as u16 + 4);
                let (text, surface) = self.palette.diff_toggle_colors();
                frame.diff_toggle = Some(start);
                frame.line_at(0, start + 1, &label, cells, text);
                let row = frame.rows[0].as_mut().expect("diff toggle row");
                row.text_attribute = Attribute::Bold;
                row.surface = Some(surface);
                if self.diff_viewing {
                    frame.diff_full = true;
                    self.draw_diff(&mut frame, panel, columns, usize::from(height - 4));
                    return frame;
                }
                width
            } else {
                let dock_width = (u32::from(width) * 45 / 100) as u16;
                let chat_width = width - dock_width;
                frame.dock_start = Some(chat_width);
                self.draw_diff(
                    &mut frame,
                    panel,
                    usize::from(dock_width - 3),
                    usize::from(height - 2),
                );
                chat_width
            }
        } else {
            width
        };
        let columns = usize::from(width - 2);
        let input_width = composer_width(width);
        let process_bar = self.process_summary.as_ref().filter(|_| height >= 8);
        let goal_line = self
            .goal_footer
            .as_deref()
            .filter(|_| height >= 8)
            .map(str::to_owned);
        let remote_device = self.remote_device.as_deref().filter(|_| height >= 9);
        let chrome_bottom = height
            - u16::from(process_bar.is_some())
            - u16::from(goal_line.is_some())
            - u16::from(remote_device.is_some());
        let mut previews = if chrome_bottom >= 12
            && self.picker.is_none()
            && self.mcp_input.is_none()
            && self.connection_prompt.is_none()
            && self.reference.is_none()
            && self.aside.is_none()
            && !self.accessible_icons
            && let Some(cell) = self.companion.image_preview_cell()
        {
            self.draft_images
                .layout(&self.input.image_ids(), width, cell)
        } else {
            Vec::new()
        };
        let preview_rows = if previews.is_empty() {
            0
        } else {
            tui_image_preview::ROWS
        };
        let max_rows = usize::from(chrome_bottom - 4 - preview_rows).min(10);
        let mut placeholder = false;
        let mut aside_hint_start = None;
        let (input_rows, caret_row, caret_column) = if let Some(prompt) = &self.mcp_input {
            if prompt.input.is_empty() {
                placeholder = true;
                let mut rows = wrap_notice(&prompt.title, input_width + 1);
                rows.truncate(max_rows);
                (rows, 0, 0)
            } else if prompt.secret {
                prompt.input.masked_visible(input_width, max_rows)
            } else {
                prompt.input.visible(input_width, max_rows)
            }
        } else if let Some(prompt) = &mut self.connection_prompt {
            if prompt.input.is_empty() {
                placeholder = true;
                let mut rows = wrap_notice(&prompt.placeholder(), input_width + 1);
                rows.truncate(max_rows);
                prompt.placeholder_rows = rows.len();
                (rows, 0, 0)
            } else {
                let mut display = Composer::default();
                if prompt.entering_url {
                    display.insert(prompt.input.chars());
                } else {
                    display.insert(prompt.input.chars().map(|_| '•'));
                }
                display.visible(input_width, max_rows)
            }
        } else if self.input.is_empty() && self.picker.is_none() && !self.suggestion.is_empty() {
            placeholder = true;
            let mut rows = wrap_notice(&self.suggestion, input_width);
            rows.truncate(max_rows);
            (rows, 0, 0)
        } else {
            let (mut rows, caret_row, caret_column) = self.input.visible(input_width, max_rows);
            if self.input.is_command("/btw")
                && let Some(row) = rows.first_mut().filter(|row| row.trim_end() == "/btw")
            {
                if !row.ends_with(' ') {
                    row.push(' ');
                }
                aside_hint_start = Some(row.len());
                row.push_str("[Ask a question]");
            }
            // Closing a wrapped placeholder clears its text before the composer is reflowed.
            rows.resize_with(
                rows.len().max(self.cancelled_prompt_rows.min(max_rows)),
                String::new,
            );
            (rows, caret_row, caret_column)
        };
        let composer = chrome_bottom - 3 - input_rows.len() as u16 - preview_rows;
        let input_top = composer + 1 + preview_rows;
        for preview in &mut previews {
            preview.row = composer + 1;
        }
        frame.previews = previews;
        let choices = if self.picker.is_none()
            && self.connection_prompt.is_none()
            && self.mcp_input.is_none()
        {
            self.slash_choices()
        } else {
            Vec::new()
        };
        let menu_height = choices
            .len()
            .min(8)
            .min(usize::from(composer.saturating_sub(4)));
        let inline_picker = self
            .picker
            .as_ref()
            .filter(|picker| picker.kind.is_inline());
        let theme_picker = inline_picker.filter(|picker| matches!(picker.kind, PickKind::Theme));
        let inner = columns.saturating_sub(2);
        let mut picker_rows = Vec::new();
        let mut picker_hints = HashMap::new();
        let mut mcp_option_window = None;
        let mut footer_detail_span = None;
        if let Some(picker) = inline_picker
            && let PickKind::Approval { tool, reason, .. } = &picker.kind
        {
            let icon = approval_icon(tool, self.accessible_icons);
            for line in wrap_notice(
                &format!("{icon} {}", picker.title),
                inner.saturating_sub(2).max(1),
            ) {
                picker_rows.push((line, false, Attribute::Bold));
            }
            if !reason.is_empty() {
                for line in wrap_notice(&format!("  {reason}"), inner.saturating_sub(2).max(1)) {
                    picker_rows.push((line, false, Attribute::Dim));
                }
            }
            let available =
                usize::from(composer.saturating_sub(4)).saturating_sub(picker.results.len());
            picker_rows.truncate(available);
            for (index, (label, _)) in picker.results.iter().enumerate() {
                let active = index == picker.selected;
                let marker = if active {
                    if self.accessible_icons { "->" } else { "→" }
                } else {
                    " "
                };
                picker_rows.push((
                    format!(" {marker} {}. {label}", index + 1),
                    active,
                    if active {
                        Attribute::Bold
                    } else {
                        Attribute::Dim
                    },
                ));
            }
        } else if let Some(picker) = theme_picker {
            picker_rows.push((format!("ⓘ {}", picker.title), false, Attribute::Bold));
            let count = picker.visible().count();
            let first = picker
                .selected
                .saturating_sub(5)
                .min(count.saturating_sub(10));
            let mut selected_theme = "";
            for (index, (label, key)) in picker.visible().enumerate().skip(first).take(10) {
                let selected = picker.selected == index;
                let marker = if selected { "→" } else { " " };
                let hint = if *key == self.theme { "  current" } else { "" };
                picker_rows.push((
                    format!(" {marker} {label}{hint}"),
                    selected,
                    Attribute::Reset,
                ));
                if selected {
                    selected_theme = key;
                }
            }
            if count == 0 {
                picker_rows.push((
                    format!("  no match for '{}'", picker.filter),
                    false,
                    Attribute::Reset,
                ));
            }
            let detail_width = inner.saturating_sub(2).max(30);
            let detail = wrap_notice(tui_theme::description(selected_theme), detail_width);
            let reserve = tui_theme::THEMES
                .iter()
                .map(|(key, _, _)| {
                    wrap_notice(tui_theme::description(key), detail_width)
                        .len()
                        .min(3)
                })
                .max()
                .unwrap_or(1);
            for row in 0..reserve {
                let line = detail.get(row).map_or("", String::as_str);
                picker_rows.push((format!("   {line}"), false, Attribute::Italic));
            }
            if !picker.filter.is_empty() {
                picker_rows.push((
                    format!("  Filter: {}", picker.filter),
                    false,
                    Attribute::Reset,
                ));
            }
            picker_rows.truncate(usize::from(composer.saturating_sub(4)));
        } else if let Some(picker) = inline_picker {
            if matches!(picker.kind, PickKind::Question(_)) {
                let max_lines = usize::from(composer.saturating_sub(9)).clamp(1, 8);
                let mut title = wrap_notice(
                    &format!("ⓘ {}", picker.title),
                    inner.saturating_sub(2).max(1),
                );
                if title.len() > max_lines {
                    title.truncate(max_lines);
                    title.push("…".to_owned());
                }
                picker_rows.extend(title.into_iter().map(|line| (line, false, Attribute::Bold)));
            } else {
                picker_rows.push((format!("ⓘ {}", picker.title), false, Attribute::Bold));
            }
            let mut mcp_detail_rows = Vec::new();
            let mut mcp_footer_detail = None;
            let mut reserved = 0;
            if let PickKind::Mcp {
                details, footer, ..
            }
            | PickKind::AfterTurnSwitch {
                details, footer, ..
            } = &picker.kind
            {
                let detail = picker
                    .visible()
                    .nth(picker.selected)
                    .and_then(|(_, id)| details.get(id))
                    .map_or("", String::as_str);
                if footer.is_empty() {
                    let detail_width = inner.saturating_sub(3).max(1);
                    reserved = details
                        .values()
                        .map(|text| wrap_notice(text, detail_width).len())
                        .max()
                        .unwrap_or(0)
                        .min(usize::from(composer.saturating_sub(6)));
                    mcp_detail_rows = wrap_notice(detail, detail_width);
                    mcp_detail_rows.truncate(reserved);
                    mcp_detail_rows.resize(reserved, String::new());
                } else {
                    reserved = 1;
                    let prefix = format!(" {footer}");
                    let prefix_len = prefix.len();
                    let text = if detail.is_empty() {
                        prefix
                    } else {
                        format!("{prefix} · {detail}")
                    };
                    let (clipped, _) = terminal_cells::clip(&text, inner);
                    let clipped = if clipped.len() < text.len() && inner > 0 {
                        format!("{}…", terminal_cells::clip(&text, inner - 1).0)
                    } else {
                        clipped
                    };
                    if !detail.is_empty() && clipped.len() > prefix_len {
                        mcp_footer_detail = Some(prefix_len);
                    }
                    mcp_detail_rows.push(clipped);
                }
            }
            let room =
                usize::from(composer.saturating_sub(5 + u16::from(!picker.filter.is_empty())))
                    .saturating_sub(reserved)
                    .min(10);
            let count = picker.visible().count();
            let first = picker
                .selected
                .saturating_sub(room / 2)
                .min(count.saturating_sub(room));
            if matches!(
                picker.kind,
                PickKind::Mcp { .. } | PickKind::AfterTurnSwitch { .. }
            ) {
                mcp_option_window = Some((first, room.min(count)));
            }
            for (index, (label, id)) in picker.visible().enumerate().skip(first).take(room) {
                let selected = picker.selected == index;
                let marker = if selected { "→" } else { " " };
                let head = format!(" {marker} {label}");
                let (head, spacing, hint) = match &picker.kind {
                    PickKind::Provider(hints) => {
                        let hint = hints.get(id).map_or("", String::as_str);
                        if hint.is_empty() {
                            (head, 0, String::new())
                        } else {
                            let (hint, cells) = terminal_cells::clip(hint, inner.saturating_sub(4));
                            let (head, used) =
                                terminal_cells::clip(&head, inner.saturating_sub(cells + 1));
                            (head, inner.saturating_sub(used + cells), hint)
                        }
                    }
                    PickKind::Mcp { hints, .. } | PickKind::AfterTurnSwitch { hints, .. } => {
                        let hint = hints.get(id).cloned().unwrap_or_default();
                        let spacing = if hint.is_empty() { 0 } else { 2 };
                        (head, spacing, hint)
                    }
                    PickKind::Model { .. } if label != id => {
                        (format!(" {marker} {id}"), 2, "current".to_owned())
                    }
                    PickKind::Question(_) if id == "recommended" => {
                        let hint = "Recommended";
                        let (head, _) =
                            terminal_cells::clip(&head, inner.saturating_sub(hint.len() + 2));
                        (head.to_owned(), 2, hint.into())
                    }
                    PickKind::Question(_) if id == "freeform" || label == "chat about this" => {
                        (head, 2, "type an answer instead".into())
                    }
                    PickKind::Fast { current, .. } if (*current == (id == "on")) => {
                        (head, 2, "current".into())
                    }
                    PickKind::Processes => (head, 2, crate::process_menu::hint(id).into()),
                    PickKind::Mode => {
                        let mode = Mode::from_prefix(id).expect("mode picker uses mode keys");
                        let current = if mode == self.mode { " (current)" } else { "" };
                        (head, 2, format!("{}{current}", mode.description()))
                    }
                    PickKind::SearchProvider(configured) => (
                        head,
                        2,
                        crate::search_api::provider_option(*configured).2.into(),
                    ),
                    PickKind::SearchAction => {
                        let hint = crate::search_api::ACTIONS
                            .iter()
                            .find(|(key, _, _)| id == key)
                            .map_or("", |(_, _, hint)| *hint);
                        (head, 2, hint.into())
                    }
                    PickKind::ReasoningEffort { hints, .. } => {
                        let hint = hints.get(id).cloned().unwrap_or_default();
                        let spacing = if hint.is_empty() { 0 } else { 2 };
                        (head, spacing, hint)
                    }
                    PickKind::SavedKey(_) => {
                        let hint = match id.as_str() {
                            "use" => "keep the saved key",
                            "replace" => "enter a new one",
                            _ => "remove the saved key",
                        };
                        (head, 2, hint.to_owned())
                    }
                    _ => (head, 0, String::new()),
                };
                let text = format!("{head}{}{hint}", " ".repeat(spacing));
                if !selected && !hint.is_empty() {
                    let start =
                        if matches!(picker.kind, PickKind::SavedKey(_) | PickKind::Model { .. }) {
                            head.len()
                        } else {
                            head.len() + spacing
                        };
                    picker_hints.insert(picker_rows.len(), start);
                }
                picker_rows.push((text, selected, Attribute::Reset));
            }
            if count == 0 {
                picker_rows.push((
                    format!("  no match for '{}'", picker.filter),
                    false,
                    Attribute::Dim,
                ));
            }
            if let PickKind::Fast { provider, .. } = picker.kind {
                let detail = match (
                    provider,
                    picker
                        .visible()
                        .nth(picker.selected)
                        .map(|(_, key)| key.as_str()),
                ) {
                    (ollama::Protocol::Copilot, Some("on")) => {
                        "Request Copilot’s low-latency Auto routing on the next turn."
                    }
                    (ollama::Protocol::Copilot, Some("off")) => {
                        "Use the configured Copilot routing preference."
                    }
                    (_, Some("on")) => {
                        "Use the provider’s faster serving tier and its fast-tier pricing on the next request."
                    }
                    _ => "Standard speed and pricing.",
                };
                mcp_detail_rows.extend(wrap_notice(detail, inner.saturating_sub(2).max(1)));
            }
            let mcp_footer_detail = mcp_footer_detail
                .take()
                .map(|start| (picker_rows.len(), start));
            for text in mcp_detail_rows {
                let (text, attribute) = match &picker.kind {
                    PickKind::Mcp { footer, .. } | PickKind::AfterTurnSwitch { footer, .. }
                        if footer.is_empty() =>
                    {
                        (format!("   {text}"), Attribute::Italic)
                    }
                    _ => (text, Attribute::Dim),
                };
                picker_rows.push((text, false, attribute));
            }
            footer_detail_span = mcp_footer_detail;
            if !picker.filter.is_empty() {
                picker_rows.push((
                    format!("  Filter: {}", picker.filter),
                    false,
                    Attribute::Dim,
                ));
            }
            picker_rows.truncate(usize::from(composer.saturating_sub(4)));
        }
        let overlay_height = menu_height.max(picker_rows.len());
        let content_end = composer
            - if overlay_height == 0 {
                0
            } else {
                overlay_height as u16 + 4
            };
        let id = self
            .resume
            .as_ref()
            .or(self.pending_id.as_ref())
            .map_or("new", String::as_str);
        let id: String = id.chars().take(8).collect();
        let startup = picker_rows.is_empty()
            && self.transcript_scroll.is_none()
            && self.history.iter().all(|(marker, _)| marker == "ⓘ ");
        let diff_toggle_row = frame.diff_toggle.and_then(|_| frame.rows[0].take());
        let art_for = |columns: usize| {
            let room = columns.saturating_sub(4);
            [
                STARTUP_ART,
                "╭──────────────╮\n│  e i r e n e │\n╰──────────────╯",
                "e i r e n e",
            ]
            .into_iter()
            .find(|art| {
                art.lines()
                    .all(|line| terminal_cells::clip(line, room).0 == line)
            })
            .unwrap_or("eirene")
        };
        let welcome_geometry = |columns: usize| {
            let art = art_for(columns);
            let panel = art.lines().count() as u16 + 3;
            (art, panel, panel + if columns < 24 { 4 } else { 6 })
        };
        let notice_rows = |width: usize| {
            self.history
                .iter()
                .map(|(prefix, text)| wrap_notice(&format!("{prefix}{text}"), width).len())
                .sum::<usize>()
                + self.history.len().saturating_sub(1)
        };
        let startup_view = content_end.saturating_sub(2);
        // The welcome block's bottom margin separates it from the first notice.
        // It does not contribute to the scroll range when the welcome stands alone.
        let trailing_margin = usize::from(self.history.is_empty());
        let startup_overflow = startup
            && usize::from(welcome_geometry(columns).2) + notice_rows(columns + 2)
                - trailing_margin
                > usize::from(startup_view);
        let transcript_columns = columns - 1;
        let (art, panel_row, welcome_rows) = welcome_geometry(transcript_columns);
        let mut banner_len;
        let plain = self.palette.background == Color::Reset;
        let welcome_rule = if plain {
            Color::Reset
        } else {
            self.palette.rule
        };
        let welcome_detail = if plain {
            Color::Reset
        } else {
            self.palette.detail
        };
        if welcome_rows > height {
            frame.rows.resize_with(usize::from(welcome_rows), || None);
        }
        {
            frame.art = Some((1, art));
            for (row, line) in art.lines().enumerate() {
                frame.line(row as u16 + 1, line, columns, self.palette.accent);
            }
            if let (Some(effect), Some(started)) = (self.art_effect, self.art_started) {
                for (index, animation) in effect.frame(art, effect_tick(started)).iter().enumerate()
                {
                    let row = index as u16 + 1;
                    let text: String = animation.iter().map(|(glyph, _)| glyph).collect();
                    let color = if plain {
                        Color::Reset
                    } else {
                        self.palette.working_color(4)
                    };
                    frame.line(row, text.trim_end(), columns, color);
                    let rendered = frame.rows[usize::from(row)].as_mut().expect("banner row");
                    let mut byte = 0;
                    for (glyph, heat) in animation {
                        let end = byte + glyph.len_utf8();
                        if end > rendered.text.len() {
                            break;
                        }
                        if *glyph != ' ' {
                            let (color, attribute) = tui_theme::art_heat(&self.theme, *heat);
                            rendered.add_span(byte..end, color, attribute);
                        }
                        byte = end;
                    }
                }
            }
            frame.line(
                panel_row - 2,
                &format!("v{}", env!("CARGO_PKG_VERSION")),
                columns,
                self.palette.accent,
            );
        }
        if transcript_columns < 24 {
            let columns = transcript_columns;
            let rule = "─".repeat(columns);
            frame.line(panel_row, &rule, columns, welcome_rule);
            frame.line(
                panel_row + 1,
                &format!("▰ {}", welcome_path(&self.workspace, columns - 2)),
                columns,
                welcome_detail,
            );
            if !plain {
                frame.style_welcome(panel_row + 1, self.palette, false);
            }
            frame.line(panel_row + 2, &rule, columns, welcome_rule);
            banner_len = usize::from(panel_row + 4);
        } else {
            let picker_overflow = inline_picker.is_some()
                && usize::from(welcome_rows) + usize::from(!self.history.is_empty()) * 2
                    > usize::from(content_end);
            // The scrollable welcome panel reserves a column for the scrollbar.
            let columns = transcript_columns - usize::from(picker_overflow);
            let left_width = (columns * 2 / 5).clamp(18, 42);
            let right_width = columns - left_width - 3;
            let left_rule = "─".repeat(left_width + 1);
            let right_rule = "─".repeat(right_width + 1);
            frame.line(
                panel_row,
                &format!("{left_rule}┬{right_rule}"),
                columns,
                welcome_rule,
            );
            let tip = format!(
                "Tip: {}",
                STARTUP_TIPS[(self.startup_seed >> 8) % STARTUP_TIPS.len()]
            );
            let mut tip_rows = vec![String::new()];
            for word in tip
                .split_whitespace()
                .flat_map(|word| wrap(word, right_width))
            {
                let line = tip_rows.last_mut().expect("a tip row");
                if line.len() + 1 + word.len() > right_width {
                    tip_rows.push(word);
                } else {
                    if !line.is_empty() {
                        line.push(' ');
                    }
                    line.push_str(&word);
                }
            }
            for (row, left) in [
                format!("▰ {}", welcome_path(&self.workspace, left_width - 2)),
                format!("→ session {id}"),
                "ⓘ /help · shift+tab · ctrl+d".to_owned(),
            ]
            .into_iter()
            .enumerate()
            {
                let (clipped, cells) = terminal_cells::clip(&left, left_width);
                let (left, cells) = if clipped.len() < left.len() {
                    let (left, cells) = terminal_cells::clip(&left, left_width - 1);
                    (format!("{left}…"), cells + 1)
                } else {
                    (clipped.to_owned(), cells)
                };
                let padding = " ".repeat(left_width - cells);
                let right = tip_rows.get(row).map_or("", String::as_str);
                frame.line(
                    panel_row + 1 + row as u16,
                    &format!("{left}{padding} │ {right:<right_width$}"),
                    columns,
                    welcome_detail,
                );
                if !plain {
                    frame.style_welcome(panel_row + 1 + row as u16, self.palette, true);
                }
            }
            frame.line(
                panel_row + 4,
                &format!("{left_rule}┴{right_rule}"),
                columns,
                welcome_rule,
            );
            banner_len = usize::from(panel_row + 6);
        }
        if plain {
            let first = if self.art_started.is_some() {
                art.lines().count() + 1
            } else {
                0
            };
            for row in frame.rows[first.min(banner_len)..banner_len]
                .iter_mut()
                .flatten()
            {
                row.text_attribute = Attribute::Dim;
            }
        }
        let transcript_end = if startup_overflow {
            startup_view
        } else if (self.turn_note.is_some() || self.answer_row.is_some()) && overlay_height == 0 {
            content_end.saturating_sub(1)
        } else {
            content_end
        };
        let requested = self
            .transcript_scroll
            .as_ref()
            .map_or(0, |scroll| scroll.rows_back);
        let room = usize::from(transcript_end);
        let window = self.transcript_window(transcript_columns, room, banner_len, requested);
        let window = if window.rows_back < requested {
            self.transcript_window(transcript_columns, room, banner_len, window.rows_back)
        } else {
            window
        };
        let length = (banner_len + window.history_rows).saturating_sub(trailing_margin);
        frame.transcript_length = length;
        let (thumb, track) = if plain {
            (Color::DarkGrey, Color::Reset)
        } else {
            tui_theme::scrollbar_colors(&self.theme)
        };
        frame.transcript_scrollbar = Scrollbar::new(
            width - 1,
            0,
            room,
            banner_len + window.history_rows,
            (banner_len + window.history_rows)
                .saturating_sub(room)
                .saturating_sub(window.rows_back),
            thumb,
            track,
        );
        let banner_end =
            banner_len.saturating_sub(window.rows_back.saturating_sub(window.history_rows));
        let shift = if startup {
            (banner_len + notice_rows(transcript_columns + 2) - trailing_margin)
                .saturating_sub(usize::from(startup_view))
        } else {
            banner_end.saturating_sub(room.saturating_sub(window.lines.len()))
        };
        {
            frame.rows[banner_end..banner_len].fill_with(|| None);
            banner_len = banner_end;
            let clipped = shift.min(banner_len);
            frame.art = frame.art.and_then(|(start, art)| {
                let dropped = if clipped == 0 {
                    0
                } else {
                    (clipped + 1).saturating_sub(usize::from(start))
                };
                let visible = art
                    .split_inclusive('\n')
                    .take(dropped)
                    .map(str::len)
                    .sum::<usize>();
                (visible < art.len())
                    .then(|| (start.saturating_sub(clipped as u16).max(1), &art[visible..]))
            });
            frame.rows[..banner_len].rotate_left(clipped);
            if shift > 0 {
                frame.rows[0] = None;
            }
            frame.rows[banner_len - clipped..banner_len].fill_with(|| None);
            banner_len -= clipped;
        }
        frame.rows.truncate(usize::from(height));
        let note = self.turn_note.as_deref().filter(|_| self.updates.is_none());
        let working = self.answer_row.map(|row| {
            let phase = if self.freeform_answer.is_some() {
                "type your answer"
            } else if self.picker.as_ref().is_some_and(|picker| {
                matches!(
                    picker.kind,
                    PickKind::Question(_) | PickKind::Approval { .. }
                )
            }) {
                "waiting for your answer"
            } else if self.background_idle {
                "waiting for background commands"
            } else if self.preparing_prompt {
                "preparing request"
            } else if self.history[row].1.is_empty() {
                "waiting for model"
            } else {
                "answering"
            };
            let elapsed = sessions::elapsed_label(self.prompt_started.elapsed().as_secs());
            const SPINNERS: &[&[char]] = &[
                &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'],
                &['·', '✢', '✶', '✻', '✽', '✻', '✶', '✢'],
                &['◐', '◓', '◑', '◒'],
            ];
            let frames = SPINNERS[self.startup_seed % SPINNERS.len()];
            let spinner = if self.reduce_motion {
                '*'
            } else {
                frames[(self.working_tick() % frames.len() as u128) as usize]
            };
            let mut line = format!("{spinner} {}… ({elapsed} · {phase})", self.working_verb);
            if !self.follow_ups.is_empty() {
                line.push_str(&format!("  |  {} queued", self.follow_ups.len()));
            }
            line
        });
        frame.transcript_top = 0;
        frame.transcript_rows = room;
        let rows_back = window.rows_back;
        frame.transcript_back = rows_back;
        for (index, line) in window
            .lines
            .iter()
            .take(room.saturating_sub(banner_len))
            .enumerate()
        {
            let row = banner_len + index;
            if let Some(tool) = line.tool {
                frame.tool_links.insert(row, tool);
            }
            let color = if line.inset == 0 {
                self.palette.dim_text()
            } else if line.user {
                self.palette.sent
            } else {
                self.palette.foreground
            };
            let width = transcript_columns + 2 - 2 * usize::from(line.inset);
            frame.line_at(row as u16, line.inset, &line.text, width, color);
            let rendered = frame.rows[row].as_mut().expect("transcript row");
            rendered.copy = line.copy;
            if line.user {
                rendered.surface = Some(self.palette.surface);
            } else if line.recap {
                rendered.color = self.palette.dim_text();
                rendered.text_attribute = Attribute::Dim;
            } else if !line.markdown.is_empty() {
                rendered.markdown.clone_from(&line.markdown);
            } else if line.warning {
                let start = usize::from(rendered.text.starts_with("! ")) * 2;
                rendered.add_span(
                    start..rendered.text.len(),
                    self.palette.foreground,
                    Attribute::Bold,
                );
            } else if let Some(diff) = line
                .tool
                .zip(line.diff_row)
                .and_then(|(tool, index)| self.live_tool_cards.get(&tool)?.diff_rows.get(index))
            {
                rendered.surface = match diff.sign {
                    '+' => Some(tui_theme::rgb(0x0b2111)),
                    '-' => Some(tui_theme::rgb(0x300e10)),
                    _ => None,
                };
                let mut previous_end = 0;
                for (start, end, color, attribute) in &diff.spans {
                    let end = (*end).min(rendered.text.len());
                    if *start < previous_end || *start >= end {
                        continue;
                    }
                    let attribute = match attribute.as_str() {
                        "bold" => Attribute::Bold,
                        "dim" => Attribute::Dim,
                        "italic" => Attribute::Italic,
                        "underline" => Attribute::Underlined,
                        _ => Attribute::Reset,
                    };
                    let foreground = color
                        .filter(|color| *color <= 0xffffff)
                        .map_or(rendered.color, tui_theme::rgb);
                    rendered.add_span(*start..end, foreground, attribute);
                    previous_end = end;
                }
            } else if let Some(tool) = line.tool {
                let state = self
                    .live_tool_cards
                    .get(&tool)
                    .map(|card| (card.failed, card.completed && !card.pending))
                    .or_else(|| {
                        self.live_tool_groups.get(&tool).map(|group| {
                            (
                                group
                                    .rows
                                    .iter()
                                    .any(|row| self.live_tool_cards[row].failed),
                                group
                                    .rows
                                    .iter()
                                    .all(|row| self.live_tool_cards[row].completed),
                            )
                        })
                    });
                if let Some((failed, completed)) = state {
                    if line.tool_detail {
                        if plain {
                            rendered.text_attribute = Attribute::Dim;
                        } else {
                            rendered.color = self.palette.dim_text();
                        }
                    } else if line.text.starts_with(['•', '*']) {
                        let color = match (failed, completed) {
                            (true, _) => Color::Rgb {
                                r: 255,
                                g: 85,
                                b: 85,
                            },
                            (false, true) => Color::Rgb {
                                r: 85,
                                g: 255,
                                b: 85,
                            },
                            (false, false) => Color::Rgb {
                                r: 255,
                                g: 255,
                                b: 85,
                            },
                        };
                        let bullet = line
                            .text
                            .chars()
                            .next()
                            .expect("bullet is present")
                            .len_utf8();
                        rendered.add_span(0..bullet, color, Attribute::Bold);
                    }
                }
            } else if plain && line.inset == 0 {
                rendered.text_attribute = Attribute::Dim;
            }
        }
        if let Some((prompt, target)) = window.pinned {
            let row = banner_len as u16;
            frame.transcript_top = banner_len;
            frame.transcript_rows = room.saturating_sub(banner_len);
            frame.line(
                row,
                &format!("↑ {prompt}"),
                columns,
                self.palette.foreground,
            );
            frame.highlight(row, columns);
            frame.prompt_jump = Some(target);
        }
        if let Some(toggle) = diff_toggle_row {
            frame.rows[0] = Some(toggle);
        }
        if !picker_rows.is_empty() {
            let rule = "─".repeat(columns);
            let approval = inline_picker
                .is_some_and(|picker| matches!(picker.kind, PickKind::Approval { .. }));
            let border_color = if plain {
                Color::Reset
            } else if approval {
                self.palette.accent
            } else {
                self.palette.working_color(0)
            };
            let top = content_end + 1;
            frame.line_at(
                top,
                0,
                &format!("╭{rule}╮"),
                usize::from(width),
                border_color,
            );
            frame.line_at(
                composer - 2,
                0,
                &format!("╰{rule}╯"),
                usize::from(width),
                border_color,
            );
            if let Some(picker) = inline_picker
                && matches!(picker.kind, PickKind::Approval { .. })
            {
                let rows = picker.results.len();
                let header_rows = picker_rows.len().saturating_sub(rows);
                frame.picker_options = Some((top + 1 + header_rows as u16, 0, rows));
            } else if let Some(picker) = inline_picker {
                let count = picker.visible().count();
                let room = picker_rows
                    .len()
                    .saturating_sub(1 + usize::from(!picker.filter.is_empty()))
                    .min(10);
                let first = picker
                    .selected
                    .saturating_sub(room / 2)
                    .min(count.saturating_sub(room));
                let (first, rows) = mcp_option_window.unwrap_or((first, room.min(count)));
                frame.picker_options = Some((top + 2, first, rows));
            }
            for (index, (text, selected, attribute)) in picker_rows.into_iter().enumerate() {
                let row = top + index as u16 + 1;
                let color = if matches!(attribute, Attribute::Italic | Attribute::Dim) {
                    self.palette.dim_text()
                } else {
                    self.palette.foreground
                };
                frame.line_at(row, 2, &text, inner, color);
                let body = frame.rows[usize::from(row)]
                    .as_mut()
                    .expect("theme picker row");
                body.menu_border = Some((width - 1, border_color));
                body.text_attribute = if attribute == Attribute::Dim && !plain {
                    Attribute::Reset
                } else {
                    attribute
                };
                if let Some(&start) = picker_hints.get(&index)
                    && start < body.text.len()
                {
                    body.add_span(
                        start..body.text.len(),
                        self.palette.dim_text(),
                        if plain {
                            Attribute::Dim
                        } else {
                            Attribute::Reset
                        },
                    );
                }

                if let Some((footer_index, start)) = footer_detail_span
                    && footer_index == index
                    && start < body.text.len()
                {
                    body.add_span(
                        start..body.text.len(),
                        self.palette.dim_text(),
                        Attribute::Italic,
                    );
                }

                if selected {
                    frame.highlight(row, inner);
                }
            }
        }
        if menu_height > 0 {
            let selected = self.slash_index.min(choices.len() - 1);
            let first = selected
                .saturating_sub(menu_height / 2)
                .min(choices.len() - menu_height);
            let name_width = choices
                .iter()
                .map(|(name, _)| name.len())
                .max()
                .unwrap_or(0);
            let border_color = self.palette.accent;
            let rule = "─".repeat(columns);
            let top = content_end + 1;
            frame.line_at(
                top,
                0,
                &format!("╭{rule}╮"),
                usize::from(width),
                border_color,
            );
            frame.line_at(
                composer - 2,
                0,
                &format!("╰{rule}╯"),
                usize::from(width),
                border_color,
            );
            let inner = columns.saturating_sub(2);
            for (index, (name, summary)) in choices.iter().enumerate().skip(first).take(menu_height)
            {
                let row = top + 1 + (index - first) as u16;
                let marker = if index == selected { "→" } else { " " };
                let prefix = format!(" {marker} {name:<name_width$}  ");
                let prefix_width = prefix.chars().map(terminal_cells::width).sum::<usize>();
                let summary_width = inner.saturating_sub(prefix_width);
                let mut summary = *summary;
                if index == selected
                    && summary_width > 0
                    && !self.reduce_motion
                    && self.aside.is_none()
                    && summary.chars().map(terminal_cells::width).sum::<usize>() > summary_width
                {
                    let mut cells = 0;
                    let suffix_len = summary
                        .chars()
                        .rev()
                        .take_while(|&ch| {
                            cells += terminal_cells::width(ch);
                            cells <= summary_width
                        })
                        .count();
                    let target = SlashScrollTarget {
                        name: (*name).to_owned(),
                        max_offset: summary.chars().count() - suffix_len,
                        graphic: self
                            .companion
                            .kitty_display()
                            .filter(|_| !self.accessible_icons)
                            .map(|display| {
                                (
                                    Region {
                                        row,
                                        column: 2 + prefix_width as u16,
                                        columns: summary_width,
                                        cell: display.cell,
                                        // The highlighted row reverses the normal palette.
                                        foreground: match self.palette.background {
                                            Color::Reset => {
                                                display.background.unwrap_or(Color::Reset)
                                            }
                                            color => color,
                                        },
                                        background: match self.palette.foreground {
                                            Color::Reset => {
                                                display.foreground.unwrap_or(Color::Reset)
                                            }
                                            color => color,
                                        },
                                    },
                                    summary.to_owned(),
                                )
                            }),
                    };
                    if let Some(scroll) = &self.slash_scroll
                        && scroll.target == target
                    {
                        let start = summary
                            .char_indices()
                            .nth(scroll.offset / scroll.pixels_per_cell() as usize)
                            .map_or(summary.len(), |(start, _)| start);
                        summary = &summary[start..];
                    }
                    frame.slash_scroll_target = Some(target);
                }
                frame.line_at(
                    row,
                    2,
                    &format!("{prefix}{summary}"),
                    inner,
                    self.palette.foreground,
                );
                frame.rows[usize::from(row)]
                    .as_mut()
                    .expect("menu row")
                    .menu_border = Some((width - 1, border_color));
                if index == selected {
                    frame.highlight(row, inner);
                }
            }
        }
        let rule = "─".repeat(usize::from(width));
        let rule_color = if self.palette.background == Color::Reset {
            Color::Reset
        } else {
            self.palette.rule
        };
        frame.composer_border = Some(composer);
        let mut selected_input = Vec::new();
        if self.mcp_input.is_none() && self.connection_prompt.is_none() {
            let first = self.input.viewport_start(input_width, max_rows);
            frame.composer_view = Some(ComposerView {
                top: input_top,
                rows: input_rows.len() as u16,
                first,
                width: input_width,
            });
            selected_input = self
                .input
                .selected_bytes(input_width, first, input_rows.len());
        }
        let shell_lighting = self.shell_lighting();
        let shell_dim = shell_lighting == Some(true);
        let shell_color = shell_lighting.map(|dim| self.palette.shell_color(dim));
        let composer_rule_color = shell_color.unwrap_or(rule_color);
        frame.line_at(composer, 0, &rule, usize::from(width), composer_rule_color);
        for (index, row) in input_rows.iter().enumerate() {
            let prefix = if index == 0 { "❯ " } else { "  " };
            frame.line(
                input_top + index as u16,
                &format!("{prefix}{row}"),
                columns + usize::from(placeholder),
                self.palette.foreground,
            );
            let input = frame.rows[usize::from(input_top) + index]
                .as_mut()
                .expect("composer row was set");
            input.composer = true;
            input.selection = selected_input
                .get(index)
                .and_then(|range| range.as_ref())
                .map(|range| range.start + prefix.len()..range.end + prefix.len());
            input.marker = (index == 0).then_some(shell_color.unwrap_or(self.palette.accent));
            if shell_dim {
                input.text_attribute = Attribute::Dim;
            }
            let hint_start = if placeholder {
                Some(prefix.len())
            } else if index == 0 {
                aside_hint_start.map(|start| prefix.len() + start)
            } else {
                None
            };
            if let Some(start) = hint_start.filter(|&start| start < input.text.len()) {
                let color = if plain {
                    Color::DarkGrey
                } else if matches!(
                    self.theme.as_str(),
                    "solarized-light" | "gruvbox-light" | "latte"
                ) {
                    tui_theme::rgb(0x707070)
                } else {
                    tui_theme::rgb(0x777777)
                };
                input.add_span(
                    start..input.text.len(),
                    color,
                    if plain {
                        Attribute::Dim
                    } else {
                        Attribute::Reset
                    },
                );
            }
        }
        frame.line_at(
            chrome_bottom - 2,
            0,
            &rule,
            usize::from(width),
            composer_rule_color,
        );
        let access_status = if self.full_access {
            " · full access"
        } else if self.sandbox_read_only {
            " · read only"
        } else {
            ""
        };
        let mode_status = if self.input.is_shell() {
            "! shell mode".into()
        } else if self.shell_row.is_some() {
            "Running shell command  |  Esc stops".into()
        } else {
            format!(
                "{} {} mode{access_status}",
                self.mode.icon(),
                self.mode.key()
            )
        };
        let status = if let Some(model) = self.model.as_ref().or(self.active_model.as_ref()) {
            let key = self.active_provider.unwrap_or("ollama-local");
            let label = ollama::Protocol::parse(key).map_or(key, ollama::Protocol::label);
            let name = label.split_once(" (").map_or(label, |(name, _)| name);
            let fast_status = match self.fast_badge.as_ref() {
                Some(((provider, selected), tier))
                    if self.fast_enabled && provider.key() == key && selected == model =>
                {
                    if matches!(tier, ollama::FastTier::Anthropic { .. })
                        && ollama::anthropic_fast_cooling()
                    {
                        " · fast (cooling down)"
                    } else {
                        " · fast"
                    }
                }
                _ => "",
            };
            format!("{mode_status}  | {name}({model}){fast_status}")
        } else {
            mode_status
        };
        if rows_back == 0
            && let Some(note) = working.as_deref().or(note)
        {
            frame.line(
                composer - 1,
                &format!("  {note}"),
                columns,
                self.palette.dim_text(),
            );
            if plain {
                frame.rows[usize::from(composer - 1)]
                    .as_mut()
                    .expect("status note")
                    .text_attribute = Attribute::Dim;
            }
            if working.is_some() {
                frame.rows[usize::from(composer - 1)]
                    .as_mut()
                    .expect("working row")
                    .working_color = Some((
                    self.palette.working_color(self.working_level()),
                    self.working_level() == 0,
                ));
            }
        }
        let mut status = status;
        let mut status_columns = columns;
        let session = self.resume.as_deref().or(self.pending_id.as_deref());
        let mut artifacts = self.artifacts.iter().filter(|row| {
            Some(row.session.as_str()) == session || Some(row.last_session.as_str()) == session
        });
        let badge = if self.artifact_library_indicator {
            Some((crate::artifacts::LABEL.to_owned(), None))
        } else {
            artifacts.next().map(|artifact| {
                let count = artifacts.count() + 1;
                let suffix = if count > 1 {
                    format!(" ({count})")
                } else {
                    String::new()
                };
                (
                    crate::terminal_text(&format!("⧉ {}{suffix}", artifact.title)),
                    Some(artifact.id.to_string()),
                )
            })
        };
        if let Some((label, artifact_id)) = badge
            && let Some((line, start)) =
                artifact_status_line(&status, &label, usize::from(width.saturating_sub(1)))
        {
            status_columns = usize::from(width.saturating_sub(1));
            frame.artifact_hit = Some((chrome_bottom - 1, (start as u16 + 1)..width, artifact_id));
            status = line;
        }
        frame.line(
            chrome_bottom - 1,
            &format!("  {status}"),
            status_columns,
            shell_color.unwrap_or_else(|| self.palette.dim_text()),
        );
        let border_intensity = match shell_lighting {
            Some(true) => Attribute::Dim,
            Some(false) => Attribute::Bold,
            None if plain => Attribute::Dim,
            None => Attribute::Reset,
        };
        for index in [composer, chrome_bottom - 2] {
            frame.rows[usize::from(index)]
                .as_mut()
                .expect("composer border")
                .text_attribute = border_intensity;
        }
        let badge_column = frame
            .artifact_hit
            .as_ref()
            .map(|(_, columns, _)| columns.start);
        let status_row = frame.rows[usize::from(chrome_bottom - 1)]
            .as_mut()
            .expect("composer status");
        if let Some(column) = badge_column {
            let (icon, label) = self.palette.artifact_colors();
            let (prefix, _) = terminal_cells::clip(&status_row.text, usize::from(column - 1));
            let start = prefix.len();
            let icon_end = start + '⧉'.len_utf8();
            if status_row.text.get(start..icon_end) == Some("⧉") {
                if plain {
                    status_row.add_span(0..start, self.palette.dim_text(), Attribute::Dim);
                }
                status_row.add_span(start..icon_end, icon, Attribute::Bold);
                status_row.add_span(icon_end..status_row.text.len(), label, Attribute::Bold);
            }
        } else {
            status_row.text_attribute = border_intensity;
        }
        if rows_back > 0 {
            let notice = match self.picker.as_ref().map(|picker| &picker.kind) {
                Some(PickKind::Approval { .. }) => Some("Approval needed"),
                Some(PickKind::Question(Some(_))) => Some("Question waiting"),
                _ if self
                    .transcript_scroll
                    .as_ref()
                    .is_some_and(|scroll| scroll.unread_message) =>
                {
                    Some("New message")
                }
                _ => None,
            };
            let label = match notice {
                Some(notice) => format!(" ↓ {notice} · Jump to bottom (Ctrl + E) "),
                None => " ↓ Jump to bottom (Ctrl + E) ".into(),
            };
            let (label, cells) = terminal_cells::clip(&label, usize::from(width.saturating_sub(1)));
            frame.bottom_link = Some(BottomLink {
                row: composer.saturating_sub(2),
                column: width.saturating_sub(cells as u16) / 2,
                cells: cells as u16,
                label: label.to_string(),
                foreground: self.palette.sent,
                background: self.palette.surface,
            });
        }
        if let Some(device) = remote_device {
            frame.line(
                chrome_bottom,
                &format!("  ◇ {}", crate::plain(device)),
                columns,
                self.palette.dim_text(),
            );
        }
        if let Some(goal) = &goal_line {
            let icon = if self.accessible_icons { "o" } else { "◎" };
            let goal = crate::terminal_text(goal);
            let (label, detail) = goal.split_once(" · ").unwrap_or((&goal, ""));
            let prefix = format!("  {icon} {label}");
            let text = if detail.is_empty() {
                prefix.clone()
            } else {
                format!("{prefix} {detail}")
            };
            let goal_row = chrome_bottom + u16::from(remote_device.is_some());
            frame.line(goal_row, &text, columns, self.palette.foreground);
            if let Some(row) = &mut frame.rows[usize::from(goal_row)]
                && row.text.len() > prefix.len() + 1
            {
                let attribute = if plain {
                    Attribute::Dim
                } else {
                    Attribute::Reset
                };
                row.add_span(
                    prefix.len() + 1..row.text.len(),
                    self.palette.dim_text(),
                    attribute,
                );
            }
        }
        if let Some(summary) = process_bar {
            frame.process_bar = Some(height - 1);
            frame.line(height - 1, summary, columns, self.palette.dim_text());
            if let Some(row) = &mut frame.rows[usize::from(height - 1)] {
                row.text_attribute = Attribute::Dim;
            }
        }
        let snow_bottom = room.min(usize::from(content_end.saturating_sub(1)));
        let snow_top = frame.rows[..snow_bottom]
            .iter()
            .rposition(Option::is_some)
            .map_or(0, |row| row + 2)
            .min(snow_bottom);
        let snow_height = snow_bottom - snow_top;
        // A shallow gap makes flakes recycle almost immediately. Leave it
        // clear until the transcript has room for the fall again.
        let rain_room =
            rows_back == 0 && snow_height >= 3 && self.aside.is_none() && self.picker.is_none();
        if std::mem::take(&mut self.rain_requested) && rain_room {
            match Thunderstorm::start(transcript_columns, snow_height) {
                Ok(storm) => self.storm = Some(storm),
                Err(error) => {
                    self.history.push(("! ".into(), error.to_string()));
                    self.rain_requested = false;
                    // Rebuild once so the startup error is shown even when chat is idle.
                    return self.frame(width, height);
                }
            }
        }
        if let Some(storm) = &self.storm
            && rain_room
        {
            for (index, row) in storm.rows.iter().take(snow_height).enumerate() {
                if !row.text.is_empty() {
                    let y = snow_top + index;
                    frame.line(
                        y as u16,
                        &row.text,
                        transcript_columns,
                        self.palette.dim_text(),
                    );
                    frame.rows[y].as_mut().expect("rain row").foregrounds = row
                        .colors
                        .iter()
                        .copied()
                        .take(transcript_columns)
                        .collect();
                }
            }
        } else if let Some(snow) = &self.snow
            && rows_back == 0
            && snow_height >= 3
        {
            if let Some(display) = self.companion.kitty_display()
                && !self.accessible_icons
                && self.aside.is_none()
            {
                let background = match self.palette.background {
                    Color::Reset => display.background.unwrap_or(Color::Reset),
                    color => color,
                };
                frame.snow_tint = tui_snow::tint(self.palette.accent, background);
                frame.snowflakes = tui_snow::placements(
                    snow,
                    snow_top,
                    transcript_columns,
                    snow_height,
                    display.cell,
                );
            } else {
                for (index, line) in snow
                    .rows(transcript_columns, snow_height, self.accessible_icons)
                    .into_iter()
                    .enumerate()
                {
                    if !line.is_empty() {
                        let row = (snow_top + index) as u16;
                        frame.line(row, &line, transcript_columns, self.palette.dim_text());
                        frame.rows[usize::from(row)]
                            .as_mut()
                            .expect("snow row")
                            .text_attribute = Attribute::Dim;
                    }
                }
            }
        }
        if let Some(aside) = &self.aside {
            frame.overlay = Some(
                aside
                    .layout(
                        width,
                        height,
                        self.palette,
                        &self.theme,
                        self.accessible_icons,
                    )
                    .0,
            );
        }
        frame.caret = Some((
            (caret_column as u16 + 3).min(width - 1),
            input_top + caret_row as u16,
        ));
        frame
    }
}

fn effect_tick(started: Instant) -> usize {
    (started.elapsed().as_millis() * 24 / 1000) as usize
}

fn send_notification(title: &str, body: &str) -> io::Result<()> {
    let mut child = launch_notification(title, body)?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn launch_notification(title: &str, body: &str) -> io::Result<std::process::Child> {
    use std::process::Stdio;
    let platform = std::env::consts::OS;
    let icon = match platform {
        "linux" | "macos" => notification_icon().ok(),
        _ => None,
    };
    let icon = icon.as_deref().and_then(std::path::Path::to_str);
    let mut commands = match platform {
        "linux" => linux_notification_commands(title, body, icon),
        "macos" => mac_notification_commands(title, body, icon),
        _ => {
            return Err(io::Error::other(
                "desktop notifications are unavailable on this platform",
            ));
        }
    };
    let mut missing = None;
    for command in &mut commands {
        match command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => return Ok(child),
            Err(error) if error.kind() == io::ErrorKind::NotFound => missing = Some(error),
            Err(error) => {
                return Err(io::Error::other(format!(
                    "could not launch desktop notifier: {error}"
                )));
            }
        }
    }
    Err(io::Error::other(format!(
        "no desktop notification tool found: {}",
        missing.expect("all candidates failed")
    )))
}

fn notification_icon() -> io::Result<std::path::PathBuf> {
    const LOGO: &[u8] = include_bytes!("../img/Eirene.png");
    let directory = sessions::data_dir()?.join("assets");
    std::fs::create_dir_all(&directory)?;
    let path = directory.canonicalize()?.join("Eirene.png");
    if !std::fs::read(&path).is_ok_and(|contents| contents == LOGO) {
        crate::storage::replace(&path, LOGO, || Ok(()))?;
    }
    Ok(path)
}

fn linux_notification_commands(
    title: &str,
    body: &str,
    icon: Option<&str>,
) -> Vec<std::process::Command> {
    use std::process::Command;
    let mut notify = Command::new("notify-send");
    notify.arg("--app-name=Eirene");
    if let Some(icon) = icon {
        notify.args(["--icon", icon]);
    }
    notify.args(["--", title, body]);
    let mut kde = Command::new("kdialog");
    kde.args(["--title", "Eirene"]);
    if let Some(icon) = icon {
        kde.args(["--icon", icon]);
    }
    kde.args(["--passivepopup", &format!("{title}\n{body}"), "6"]);
    let mut zenity = Command::new("zenity");
    zenity.args(["--notification", &format!("--text=Eirene: {title}\n{body}")]);
    let gvariant = |text: &str| format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"));
    let mut gdbus = Command::new("gdbus");
    gdbus.args([
        "call",
        "--session",
        "--dest",
        "org.freedesktop.Notifications",
        "--object-path",
        "/org/freedesktop/Notifications",
        "--method",
        "org.freedesktop.Notifications.Notify",
        "'Eirene'",
        "0",
        &gvariant(icon.unwrap_or("dialog-information")),
        &gvariant(title),
        &gvariant(body),
        "[]",
        "{}",
        "6000",
    ]);
    let mut dbus = Command::new("dbus-send");
    dbus.args([
        "--session",
        "--type=method_call",
        "--dest=org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications.Notify",
        "string:Eirene",
        "uint32:0",
        &format!("string:{}", icon.unwrap_or("dialog-information")),
        &format!("string:{title}"),
        &format!("string:{body}"),
        "array:string:",
        "dict:string:variant:",
        "int32:6000",
    ]);
    vec![notify, kde, zenity, gdbus, dbus]
}

fn mac_notification_commands(
    title: &str,
    body: &str,
    icon: Option<&str>,
) -> Vec<std::process::Command> {
    use std::process::Command;

    let mut notifier = Command::new("terminal-notifier");
    notifier.args([
        "-title",
        "Eirene",
        "-subtitle",
        title,
        "-message",
        if body.is_empty() { " " } else { body },
    ]);
    notifier
        .arg("-group")
        .arg(format!("eirene-{}", std::process::id()));
    let terminal = std::env::var("__CFBundleIdentifier")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| match std::env::var("TERM_PROGRAM").as_deref() {
            Ok("Apple_Terminal") => Some("com.apple.Terminal".into()),
            Ok("iTerm.app") => Some("com.googlecode.iterm2".into()),
            _ => None,
        });
    if let Some(terminal) = terminal {
        notifier.arg("-activate").arg(terminal);
    }

    if let Some(icon) = icon {
        notifier.args(["-appIcon", icon]);
    }
    let mut apple_script = Command::new("osascript");
    apple_script.args([
        "-e",
        "on run argv\ndisplay notification (item 2 of argv) with title \"Eirene\" subtitle (item 1 of argv)\nend run",
        "--", title, body,
    ]);
    vec![notifier, apple_script]
}

fn quote_editor_arguments(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if !arg.is_empty()
                && arg
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte))
            {
                arg.clone()
            } else {
                format!("'{}'", arg.replace('\'', "'\"'\"'"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn editor_arguments(command: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = command.chars();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (Some(open), ch) if open == ch => quote = None,
            (None, '\'' | '"') => {
                quote = Some(ch);
                started = true;
            }
            (None | Some('"'), '\\') => {
                let escaped = chars.next()?;
                if quote.is_some() && !matches!(escaped, '"' | '\\') {
                    word.push('\\');
                }
                word.push(escaped);
                started = true;
            }
            (None, ' ' | '\t' | '\r' | '\n') => {
                if started {
                    args.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            _ => {
                word.push(ch);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        args.push(word);
    }
    Some(args)
}

fn composer_width(terminal_width: u16) -> usize {
    usize::from(terminal_width.saturating_sub(4)).max(1)
}

fn seed_prompt_history(input: &mut Composer, history: &[(String, String)]) {
    input.seed_history(
        history
            .iter()
            .filter_map(|(prefix, text)| match prefix.as_str() {
                "❯ " => Some(text.clone()),
                "$ " => Some(format!("!{text}")),
                _ => None,
            }),
    );
}

fn active_connection(
    config: &config::Config,
    explicit: Option<&str>,
    transcript: Option<&sessions::Transcript>,
) -> (Option<&'static str>, Option<String>) {
    let saved_provider = transcript.and_then(|row| row.provider.as_deref());
    let Ok(connection) = config.connection(explicit.or(saved_provider)) else {
        return (None, None);
    };
    let provider = connection.protocol.key();
    let saved_model = transcript
        .filter(|_| saved_provider.is_none_or(|saved| saved == provider))
        .and_then(|row| row.model.as_deref());
    (
        Some(provider),
        saved_model.or(connection.model).map(str::to_owned),
    )
}

fn update_tool_card(
    history: &mut Vec<(String, String)>,
    cards: &mut HashMap<usize, ToolCard>,
    groups: &mut HashMap<usize, ToolGroup>,
    existing: Option<usize>,
    event: &serde_json::Value,
    completed: bool,
    accessible: bool,
) -> Option<usize> {
    let auto = event["auto_group"] == true;
    let native = crate::tool_cards::presentation(event, completed, accessible);
    let event = native.as_ref().unwrap_or(event);
    let standalone = CardText::from_event(event)?;
    let kind = event["group_kind"].as_str();
    let (row, group, open) = if let Some(row) = existing {
        (row, cards[&row].group, cards[&row].open)
    } else {
        let group = (auto || kind.is_some()).then(|| {
            let previous_group = if auto {
                history
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(_, (prefix, text))| !prefix.is_empty() || !text.is_empty())
                    .and_then(|(row, _)| cards.get(&row))
                    .and_then(|card| card.group)
                    .filter(|row| groups[row].auto)
            } else {
                history
                    .len()
                    .checked_sub(1)
                    .and_then(|row| cards.get(&row))
                    .and_then(|card| card.group)
                    .filter(|row| !groups[row].auto)
            };
            let group = previous_group.unwrap_or_else(|| {
                let row = history.len();
                history.push(("tool group".into(), String::new()));
                groups.insert(
                    row,
                    ToolGroup {
                        auto,
                        ..ToolGroup::default()
                    },
                );
                row
            });
            groups
                .get_mut(&group)
                .expect("group exists")
                .rows
                .push(history.len());
            group
        });
        let row = history.len();
        history.push(("tool".into(), String::new()));
        (row, group, false)
    };
    cards.insert(
        row,
        ToolCard {
            standalone,
            diff_rows: serde_json::from_value(event["diff_rows"].clone()).unwrap_or_default(),
            first: CardText::from_event(&event["first"]),
            following: CardText::from_event(&event["following"]),
            group,
            kind: kind.unwrap_or_default().to_owned(),
            open,
            completed,
            pending: event["pending"] == true,
            failed: event["error"] == true,
        },
    );
    Some(row)
}

fn transcript_history(
    transcript: sessions::Transcript,
    output: &mut HashMap<usize, String>,
    cards: &mut HashMap<usize, ToolCard>,
    groups: &mut HashMap<usize, ToolGroup>,
    accessible: bool,
) -> Vec<(String, String)> {
    let mut history = Vec::with_capacity(transcript.messages.len() + transcript.tool_rows.len());
    let mut tools = transcript.tool_rows.into_iter().peekable();
    let mut insert = |history: &mut Vec<(String, String)>, tool: sessions::SavedTool| {
        if let Some(event) = tool.presentation {
            if event["auto_group"] == true
                || !event["name"]
                    .as_str()
                    .is_some_and(crate::tool_cards::hidden)
            {
                update_tool_card(history, cards, groups, None, &event, true, accessible);
            }
        } else {
            output.insert(history.len(), tool.output);
            history.push(("◆ ".into(), tool.summary));
        }
    };
    for (index, message) in transcript.messages.into_iter().enumerate() {
        while tools.peek().is_some_and(|(position, _)| *position == index) {
            let (_, tool) = tools.next().expect("tool row was present");
            insert(&mut history, tool);
        }
        if message.role == "user" {
            if let Some((command, output)) = crate::user_shell::display_record(&message.content) {
                history.push(("❯ ".into(), format!("!{command}")));
                history.push(("ⓘ ".into(), output));
                continue;
            }
        }
        let label = if message.role == "user" { "❯ " } else { "" };
        history.push((label.into(), message.content));
    }
    for (_, tool) in tools {
        insert(&mut history, tool);
    }
    history
}

enum DiffRowPaint<'a> {
    Plain,
    Note,
    Listing { counts: String, untracked: bool },
    FileHeader { path_len: usize, label_len: usize },
    Patch(&'a git_diff::Row, Option<Color>),
}

#[derive(PartialEq)]
struct TextSpan {
    bytes: std::ops::Range<usize>,
    color: Color,
    attribute: Attribute,
}

#[derive(PartialEq)]
struct PatchPaint {
    gutter: usize,
    syntax: Vec<(std::ops::Range<usize>, u32)>,
    width: usize,
    background: Option<Color>,
    padding_color: Color,
}

#[derive(PartialEq)]
struct Row {
    column: u16,
    text: String,
    color: Color,
    reverse: bool,
    marker: Option<Color>,
    composer: bool,
    menu_border: Option<(u16, Color)>,
    text_attribute: Attribute,
    selection: Option<std::ops::Range<usize>>,
    foregrounds: Vec<Color>,
    surface: Option<Color>,
    patch: Option<PatchPaint>,
    spans: Vec<TextSpan>,
    markdown: Vec<(std::ops::Range<usize>, crate::aside_markup::Style)>,
    copy: CopyText,
    working_color: Option<(Color, bool)>,
    welcome: Option<(Color, Color, bool)>,
}

fn paint_markup(
    output: &mut impl Write,
    text: &str,
    spans: &[(std::ops::Range<usize>, crate::aside_markup::Style)],
    mut start: usize,
    foreground: Color,
    background: Color,
) -> io::Result<usize> {
    for (span, style) in spans {
        let end = span.end.min(text.len());
        let Some(gap) = text.get(start..span.start) else {
            continue;
        };
        let Some(styled) = text
            .get(span.start..end)
            .filter(|styled| !styled.is_empty())
        else {
            continue;
        };
        queue!(output, Print(gap))?;
        for attribute in &style.attributes {
            queue!(output, SetAttribute(*attribute))?;
        }
        if let Some(color) = style.foreground {
            queue!(output, SetForegroundColor(color))?;
        }
        if let Some(color) = style.background {
            queue!(output, SetBackgroundColor(color))?;
        }
        let link = style
            .link
            .as_deref()
            .filter(|url| crate::chat_markdown::external_link(url));
        if let Some(link) = link {
            queue!(output, Print(format!("\x1b]8;;{link}\x1b\\")))?;
        }
        queue!(output, Print(styled))?;
        if link.is_some() {
            queue!(output, Print("\x1b]8;;\x1b\\"))?;
        }
        queue!(
            output,
            SetAttribute(Attribute::Reset),
            SetBackgroundColor(background),
            SetForegroundColor(foreground)
        )?;
        start = end;
    }
    Ok(start)
}

impl Row {
    fn add_span(&mut self, bytes: std::ops::Range<usize>, color: Color, attribute: Attribute) {
        if !bytes.is_empty()
            && self.text.is_char_boundary(bytes.start)
            && self.text.is_char_boundary(bytes.end)
        {
            self.spans.push(TextSpan {
                bytes,
                color,
                attribute,
            });
        }
    }

    fn style_diff_counts(&mut self, mut start: usize, counts: &str) {
        for token in counts.split(' ') {
            let color = match token.as_bytes().first() {
                Some(b'+') => tui_theme::rgb(0x55ff55),
                Some(b'-') => tui_theme::rgb(0xff5555),
                _ => continue,
            };
            self.add_span(start..start + token.len(), color, Attribute::Reset);
            start += token.len() + 1;
        }
    }

    fn paint_text(&self, mut start: usize, output: &mut impl Write) -> io::Result<()> {
        let base_reset = match self.text_attribute {
            Attribute::Bold | Attribute::Dim => Some(Attribute::NormalIntensity),
            Attribute::Italic => Some(Attribute::NoItalic),
            _ => None,
        };
        if base_reset.is_some() {
            queue!(output, SetAttribute(self.text_attribute))?;
        }
        for span in &self.spans {
            queue!(
                output,
                Print(&self.text[start..span.bytes.start]),
                SetForegroundColor(span.color)
            )?;
            let reset = match span.attribute {
                Attribute::Bold | Attribute::Dim => Some(Attribute::NormalIntensity),
                Attribute::Italic => Some(Attribute::NoItalic),
                Attribute::Underlined => Some(Attribute::NoUnderline),
                _ => None,
            };
            if reset.is_some() {
                queue!(output, SetAttribute(span.attribute))?;
            }
            queue!(output, Print(&self.text[span.bytes.clone()]))?;
            if let Some(reset) = reset {
                queue!(output, SetAttribute(reset))?;
                if Some(reset) == base_reset {
                    queue!(output, SetAttribute(self.text_attribute))?;
                }
            }
            queue!(output, SetForegroundColor(self.color))?;
            start = span.bytes.end;
        }
        queue!(output, Print(&self.text[start..]))?;
        if let Some(reset) = base_reset {
            queue!(output, SetAttribute(reset))?;
        }
        Ok(())
    }

    fn paint_patch(
        &self,
        patch: &PatchPaint,
        background: Color,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let (gutter, code) = self.text.split_at(patch.gutter.min(self.text.len()));
        if let Some(fill) = patch.background {
            queue!(output, SetBackgroundColor(fill))?;
        }
        queue!(
            output,
            Print(gutter),
            SetForegroundColor(tui_theme::rgb(0xffffff))
        )?;
        let mut start = 0;
        for (span, color) in &patch.syntax {
            if span.start >= code.len() {
                break;
            }
            let end = span.end.min(code.len());
            queue!(
                output,
                Print(&code[start..span.start]),
                SetForegroundColor(tui_theme::rgb(*color)),
                Print(&code[span.start..end]),
                SetForegroundColor(tui_theme::rgb(0xffffff))
            )?;
            start = end;
        }
        queue!(output, Print(&code[start..]))?;
        if patch.background.is_some() {
            let width = self.text.chars().map(terminal_cells::width).sum();
            queue!(
                output,
                SetForegroundColor(patch.padding_color),
                Print(" ".repeat(patch.width.saturating_sub(width))),
                SetBackgroundColor(background)
            )?;
        }
        Ok(())
    }

    fn input_offset(&self) -> usize {
        if self.marker.is_some() {
            "❯ ".len()
        } else {
            "  ".len()
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ScrollTarget {
    Transcript,
    Popup,
    Diff,
    Process,
}

#[derive(Clone, Copy)]
struct ScrollbarDrag {
    target: ScrollTarget,
    start_row: u16,
    start_offset: usize,
    grab: usize,
}

impl ScrollbarDrag {
    fn offset(self, bar: &Scrollbar, row: u16) -> usize {
        if row == self.start_row {
            return self.start_offset.min(bar.max_offset);
        }
        let travel = bar.height - bar.thumb_rows.len();
        let pointer = i64::from(row) - i64::from(bar.top) - self.grab as i64;
        if pointer <= 0 {
            return 0;
        }
        if pointer >= travel as i64 {
            return bar.max_offset;
        }
        let delta = i64::from(row) - i64::from(self.start_row);
        let distance = (delta.unsigned_abs() as usize * (bar.max_offset + bar.height)
            + bar.height / 2)
            / bar.height;
        if delta < 0 {
            self.start_offset.saturating_sub(distance)
        } else {
            (self.start_offset + distance).min(bar.max_offset)
        }
    }
}

#[derive(PartialEq)]
struct BottomLink {
    row: u16,
    column: u16,
    cells: u16,
    label: String,
    foreground: Color,
    background: Color,
}

impl BottomLink {
    fn hits(&self, row: u16, column: u16) -> bool {
        row == self.row && (self.column..self.column + self.cells).contains(&column)
    }
}

#[derive(PartialEq)]
struct Scrollbar {
    column: u16,
    top: u16,
    height: usize,
    thumb_rows: std::ops::Range<usize>,
    thumb_units: std::ops::Range<usize>,
    offset: usize,
    max_offset: usize,
    active: bool,
    thumb: Color,
    track: Color,
}

impl Scrollbar {
    fn new(
        column: u16,
        top: u16,
        height: usize,
        length: usize,
        offset: usize,
        thumb: Color,
        track: Color,
    ) -> Option<Self> {
        if height == 0 || length <= height {
            return None;
        }
        let size = (8 * height * height).div_ceil(length).clamp(8, 8 * height);
        let start = (8 * height - size) * offset.min(length - height) / (length - height);
        let end = start + size;
        Some(Self {
            column,
            top,
            height,
            thumb_rows: start / 8..end.div_ceil(8),
            thumb_units: start..end,
            offset: offset.min(length - height),
            max_offset: length - height,
            active: false,
            thumb,
            track,
        })
    }

    fn cell(&self, row: u16) -> Option<(Color, Color, char)> {
        const LOWER_BLOCKS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        let index = usize::from(row.checked_sub(self.top)?);
        if index >= self.height {
            return None;
        }
        let thumb = if self.active {
            Color::White
        } else {
            self.thumb
        };
        let start = index * 8;
        let end = start + 8;
        let covered = end
            .min(self.thumb_units.end)
            .saturating_sub(start.max(self.thumb_units.start));
        if covered == 0 {
            Some((self.track, self.track, ' '))
        } else if covered < 8 && start >= self.thumb_units.start {
            Some((self.track, thumb, LOWER_BLOCKS[8 - covered]))
        } else {
            Some((thumb, self.track, LOWER_BLOCKS[covered]))
        }
    }

    fn paint(&self, row: u16, background: Color, output: &mut impl Write) -> io::Result<()> {
        if let Some((foreground, surface, glyph)) = self.cell(row) {
            queue!(
                output,
                SetBackgroundColor(surface),
                MoveTo(self.column, row),
                SetForegroundColor(foreground),
                Print(glyph),
                SetForegroundColor(Color::Reset),
                SetBackgroundColor(background)
            )?;
        }
        Ok(())
    }
}

// The caller supplies the writable width after the status row's starting column.
fn artifact_status_line(status: &str, label: &str, columns: usize) -> Option<(String, usize)> {
    let width = columns.saturating_sub(2);
    let (badge, badge_cells) = terminal_cells::clip(label, width / 2);
    if badge_cells < 3 {
        return None;
    }
    let start = columns - badge_cells;
    let (mut left, left_cells) =
        terminal_cells::clip(status, width.saturating_sub(badge_cells + 3));
    left.extend(std::iter::repeat_n(' ', start - 2 - left_cells));
    left.push_str(&badge);
    Some((left, start))
}

#[derive(PartialEq)]
struct Frame {
    width: u16,
    background: Color,
    rows: Vec<Option<Row>>,
    dock_rows: Vec<Option<Row>>,
    overlay: Option<MenuOverlay>,
    dock_start: Option<u16>,
    dock_border: Color,
    diff_toggle: Option<u16>,
    diff_full: bool,
    diff_controls: u16,
    diff_ask: HashMap<u16, String>,
    diff_max_offset: usize,
    diff_room: usize,
    caret: Option<(u16, u16)>,
    composer_border: Option<u16>,
    process_bar: Option<u16>,
    composer_view: Option<ComposerView>,
    companion: Option<Placement>,
    previews: Vec<ImagePlacement>,
    art: Option<(u16, &'static str)>,
    picker_options: Option<(u16, usize, usize)>,
    transcript_scrollbar: Option<Scrollbar>,
    secondary_scrollbar: Option<Scrollbar>,
    process_scroll: bool,
    bottom_link: Option<BottomLink>,
    copy_badge: Option<BottomLink>,
    artifact_hit: Option<(u16, std::ops::Range<u16>, Option<String>)>,
    transcript_top: usize,
    transcript_rows: usize,
    transcript_length: usize,
    transcript_back: usize,
    prompt_jump: Option<usize>,
    tool_links: HashMap<usize, usize>,
    slash_scroll_target: Option<SlashScrollTarget>,
    snowflakes: Vec<FlakePlacement>,
    snow_tint: [u8; 3],
}

impl Frame {
    fn remote_view(&self, palette: Palette) -> serde_json::Value {
        let rows: Vec<_> = self.rows.iter().map(|row| row.as_ref().and_then(|row| {
            if row.composer {
                return None;
            }
            let mut boundaries = vec![0, row.text.len()];
            boundaries.extend(row.spans.iter().flat_map(|span| [span.bytes.start, span.bytes.end]));
            boundaries.extend(row.markdown.iter().flat_map(|(range, _)| [range.start, range.end]));
            boundaries.retain(|&byte| row.text.is_char_boundary(byte));
            boundaries.sort_unstable();
            boundaries.dedup();
            let parts: Vec<_> = boundaries.windows(2).map(|range| {
                let start = range[0];
                let style = row.markdown.iter().rev().find(|(range, _)| range.contains(&start)).map(|(_, style)| style);
                let span = row.spans.iter().rev().find(|span| span.bytes.contains(&start));
                let color = style.and_then(|style| style.foreground)
                    .or_else(|| span.map(|span| span.color)).unwrap_or(row.color);
                let attribute = span.map_or(row.text_attribute, |span| span.attribute);
                let has = |value| attribute == value || style.is_some_and(|style| style.attributes.contains(&value));
                serde_json::json!({
                    "text": &row.text[start..range[1]],
                    "color": remote_css(color),
                    "background": style.and_then(|style| style.background).and_then(remote_css),
                    "bold": has(Attribute::Bold),
                    "dim": has(Attribute::Dim),
                    "italic": has(Attribute::Italic),
                    "underline": has(Attribute::Underlined),
                })
            }).collect();
            Some(serde_json::json!({
                "column": row.column, "parts": parts, "reverse": row.reverse,
                "surface": row.surface.and_then(remote_css),
                "border": row.menu_border.map(|(_, color)| remote_css(color)),
            }))
        })).collect();
        let overlay = self.overlay.as_ref().map(|overlay| serde_json::json!({
            "left": overlay.left, "top": overlay.top, "width": overlay.width,
            "background": remote_css(overlay.background), "foreground": remote_css(overlay.foreground),
            "border": remote_css(overlay.border), "body": overlay.body,
        }));
        serde_json::json!({
            "background": remote_css(self.background), "rows": rows, "overlay": overlay,
            "foreground": remote_css(palette.foreground), "accent": remote_css(palette.accent),
            "composer": self.composer_border,
            "footer": self.rows.iter().rposition(|row| row.as_ref().is_some_and(|row| row.composer)).map(|row| row + 1),
            "dismissible": self.overlay.is_some() || self.diff_full || self.dock_start.is_some(),
        })
    }

    fn markdown_link(&self, row: u16, column: u16) -> Option<&str> {
        let row = self.rows.get(usize::from(row))?.as_ref()?;
        let cell = usize::from(column.checked_sub(row.column)?);
        let mut start = 0;
        let byte = row.text.char_indices().find_map(|(byte, ch)| {
            start += terminal_cells::width(ch);
            (cell < start).then_some(byte)
        })?;
        row.markdown.iter().find_map(|(range, style)| {
            range
                .contains(&byte)
                .then(|| style.link.as_deref())
                .flatten()
        })
    }

    fn new(width: u16, height: u16, background: Color) -> Self {
        Self {
            width,
            background,
            rows: (0..height).map(|_| None).collect(),
            dock_rows: Vec::new(),
            overlay: None,
            dock_start: None,
            dock_border: Color::Reset,
            diff_toggle: None,
            diff_full: false,
            diff_controls: 0,
            diff_ask: HashMap::new(),
            diff_max_offset: 0,
            diff_room: 0,
            caret: None,
            composer_border: None,
            process_bar: None,
            composer_view: None,
            companion: None,
            previews: Vec::new(),
            art: None,
            picker_options: None,
            transcript_scrollbar: None,
            secondary_scrollbar: None,
            process_scroll: false,
            bottom_link: None,
            copy_badge: None,
            artifact_hit: None,
            transcript_top: 0,
            transcript_rows: 0,
            transcript_length: 0,
            transcript_back: 0,
            prompt_jump: None,
            tool_links: HashMap::new(),
            slash_scroll_target: None,
            snowflakes: Vec::new(),
            snow_tint: [0; 3],
        }
    }

    fn line(&mut self, row: u16, text: &str, width: usize, color: Color) {
        self.line_at(row, 1, text, width, color);
    }

    fn line_at(&mut self, row: u16, column: u16, text: &str, width: usize, color: Color) {
        let (text, _) = terminal_cells::clip(text, width);
        self.rows[usize::from(row)] = Some(Row {
            column,
            text,
            color,
            reverse: false,
            marker: None,
            composer: false,
            menu_border: None,
            text_attribute: Attribute::Reset,
            selection: None,
            foregrounds: Vec::new(),
            surface: None,
            patch: None,
            spans: Vec::new(),
            markdown: Vec::new(),
            copy: CopyText::All,
            working_color: None,
            welcome: None,
        });
    }

    fn diff_hit(&self, column: u16, row: u16) -> bool {
        if row == 0 {
            self.diff_toggle.is_some_and(|start| column >= start)
        } else {
            self.diff_full || self.dock_start.is_some_and(|start| column >= start)
        }
    }

    fn diff_line(&mut self, row: u16, text: &str, width: usize, color: Color) -> &mut Row {
        if self.diff_full {
            self.line(row, text, width, color);
            self.rows[usize::from(row)].as_mut().expect("full diff row")
        } else {
            self.dock_line(row, text, width, color)
        }
    }

    fn dock_line(&mut self, row: u16, text: &str, width: usize, color: Color) -> &mut Row {
        self.dock_rows.resize_with(self.rows.len(), || None);
        let (text, _) = terminal_cells::clip(text, width);
        self.dock_rows[usize::from(row)] = Some(Row {
            column: 0,
            text,
            color,
            reverse: false,
            marker: None,
            composer: false,
            menu_border: None,
            text_attribute: Attribute::Reset,
            selection: None,
            foregrounds: Vec::new(),
            surface: None,
            patch: None,
            spans: Vec::new(),
            markdown: Vec::new(),
            copy: CopyText::All,
            working_color: None,
            welcome: None,
        });
        self.dock_rows[usize::from(row)]
            .as_mut()
            .expect("docked diff row")
    }

    fn style_welcome(&mut self, row: u16, palette: Palette, has_divider: bool) {
        if let Some(row) = &mut self.rows[usize::from(row)] {
            row.welcome = Some((palette.accent, palette.rule, has_divider));
        }
    }

    fn highlight(&mut self, row: u16, width: usize) {
        if let Some(row) = &mut self.rows[usize::from(row)] {
            let padding = width.saturating_sub(row.text.chars().map(terminal_cells::width).sum());
            row.text.extend(std::iter::repeat_n(' ', padding));
            row.reverse = true;
        }
    }

    fn comparable_to(&self, old: &Self) -> bool {
        old.width == self.width
            && old.dock_start == self.dock_start
            && old.dock_border == self.dock_border
            && old.rows.len() == self.rows.len()
            && old.background == self.background
    }

    fn scrollbar(&self, target: ScrollTarget) -> Option<&Scrollbar> {
        match target {
            ScrollTarget::Transcript => self.transcript_scrollbar.as_ref(),
            ScrollTarget::Popup => self.overlay.as_ref()?.scrollbar.as_ref(),
            ScrollTarget::Diff if !self.process_scroll => self.secondary_scrollbar.as_ref(),
            ScrollTarget::Process if self.process_scroll => self.secondary_scrollbar.as_ref(),
            _ => None,
        }
    }

    fn scrollbar_at(&self, row: u16, column: u16) -> Option<(ScrollTarget, &Scrollbar)> {
        if let Some(popup) = &self.overlay
            && (popup.top..popup.top + popup.body.len() as u16 + 2).contains(&row)
            && (popup.left..popup.left + popup.width).contains(&column)
        {
            return self
                .scrollbar(ScrollTarget::Popup)
                .filter(|bar| bar.column == column && bar.cell(row).is_some())
                .map(|bar| (ScrollTarget::Popup, bar));
        }
        [
            ScrollTarget::Transcript,
            ScrollTarget::Diff,
            ScrollTarget::Process,
        ]
        .into_iter()
        .find_map(|target| {
            let bar = self.scrollbar(target)?;
            (bar.column == column && bar.cell(row).is_some()).then_some((target, bar))
        })
    }

    fn row_changed(&self, old: &Self, index: usize) -> bool {
        let row = index as u16;
        let previews_changed = self.previews != old.previews
            && self
                .previews
                .iter()
                .chain(&old.previews)
                .any(|preview| preview.rows().contains(&row));
        let overlay_changed = self.overlay != old.overlay
            && [&self.overlay, &old.overlay]
                .into_iter()
                .flatten()
                .any(|popup| (popup.top..popup.top + popup.body.len() as u16 + 2).contains(&row));
        let scrollbar_cell = |frame: &Self| {
            let bar = frame.transcript_scrollbar.as_ref()?;
            Some((bar.column, bar.cell(row)?))
        };
        let secondary_cell = |frame: &Self| {
            let bar = frame.secondary_scrollbar.as_ref()?;
            Some((bar.column, bar.cell(row)?))
        };
        let bottom_changed = self.bottom_link != old.bottom_link
            && [&self.bottom_link, &old.bottom_link]
                .into_iter()
                .flatten()
                .any(|link| link.row == row);
        let copy_changed = self.copy_badge != old.copy_badge
            && [&self.copy_badge, &old.copy_badge]
                .into_iter()
                .flatten()
                .any(|badge| badge.row == row);
        self.rows.get(index) != old.rows.get(index)
            || self.dock_rows.get(index) != old.dock_rows.get(index)
            || overlay_changed
            || scrollbar_cell(self) != scrollbar_cell(old)
            || secondary_cell(self) != secondary_cell(old)
            || bottom_changed
            || copy_changed
            || previews_changed
            || self.caret != old.caret && old.caret.is_some_and(|(_, y)| y == row)
    }

    fn paint(&self, previous: Option<&Self>, output: impl Write) -> io::Result<()> {
        self.paint_rows(previous, None, output)
    }

    fn paint_rows(
        &self,
        previous: Option<&Self>,
        erase: Option<Placement>,
        mut output: impl Write,
    ) -> io::Result<()> {
        if previous == Some(self) && erase.is_none() {
            return Ok(());
        }
        let comparable = previous.filter(|old| self.comparable_to(old));
        if comparable.is_none() {
            queue!(
                output,
                SetForegroundColor(Color::Reset),
                SetBackgroundColor(self.background),
                Clear(ClearType::All)
            )?;
        }
        let dirty = |index: usize| {
            comparable.is_none_or(|old| self.row_changed(old, index))
                || erase.is_some_and(|placement| placement.rows().contains(&(index as u16)))
        };
        for (index, row) in self.rows.iter().enumerate() {
            if !dirty(index) {
                continue;
            }
            if let Some(old) = comparable {
                if self.dock_start.is_none()
                    && erase.is_none()
                    && old.overlay == self.overlay
                    && old.transcript_scrollbar == self.transcript_scrollbar
                    && let (Some(row), Some(old_row)) = (row, old.rows[index].as_ref())
                    && row.composer
                    && old_row.composer
                    && row.selection.is_none()
                    && old_row.selection.is_none()
                    && row.marker == old_row.marker
                    && row.column == old_row.column
                {
                    queue!(
                        output,
                        MoveTo(row.column + 2, index as u16),
                        SetForegroundColor(if row.spans.is_empty() {
                            row.color
                        } else {
                            Color::Reset
                        }),
                        Clear(ClearType::UntilNewLine)
                    )?;
                    row.paint_text(row.input_offset(), &mut output)?;
                    continue;
                }
                queue!(
                    output,
                    SetForegroundColor(Color::Reset),
                    MoveTo(0, index as u16),
                    Clear(ClearType::CurrentLine)
                )?;
            }
            if let Some(row) = row {
                if let Some(surface) = row.surface {
                    queue!(
                        output,
                        MoveTo(0, index as u16),
                        SetForegroundColor(Color::Reset),
                        SetBackgroundColor(surface)
                    )?;
                    if let Some(start) = self.diff_toggle.filter(|_| index == 0) {
                        queue!(
                            output,
                            MoveTo(start, 0),
                            Print(" ".repeat(usize::from(self.width.saturating_sub(start + 1))))
                        )?;
                    } else if let Some(width) = self.dock_start {
                        queue!(output, Print(" ".repeat(usize::from(width))))?;
                    } else {
                        queue!(output, Clear(ClearType::UntilNewLine))?;
                    }
                }
                queue!(
                    output,
                    MoveTo(row.column, index as u16),
                    SetForegroundColor(row.color)
                )?;
                if row.reverse {
                    queue!(output, SetAttribute(Attribute::Reverse))?;
                }
                if row.composer {
                    if let Some(color) = row.marker {
                        queue!(
                            output,
                            SetForegroundColor(color),
                            SetAttribute(if row.text_attribute == Attribute::Dim {
                                Attribute::Dim
                            } else {
                                Attribute::Bold
                            }),
                            Print("❯"),
                            SetAttribute(Attribute::NormalIntensity)
                        )?;
                    }
                    queue!(
                        output,
                        MoveTo(row.column + 2, index as u16),
                        SetForegroundColor(row.color)
                    )?;
                    if self.dock_start.is_none()
                        && row.color != Color::Reset
                        && row.spans.is_empty()
                    {
                        queue!(output, Clear(ClearType::UntilNewLine))?;
                    }
                    row.paint_text(row.input_offset(), &mut output)?;
                } else if let Some(patch) = &row.patch {
                    row.paint_patch(patch, self.background, &mut output)?;
                } else if let Some((accent, rule, has_divider)) = row.welcome {
                    let mut chars = row.text.chars();
                    if let Some(icon) = chars.next() {
                        queue!(
                            output,
                            SetForegroundColor(accent),
                            Print(icon),
                            SetForegroundColor(row.color)
                        )?;
                    }
                    if has_divider && let Some((left, right)) = chars.as_str().rsplit_once('│') {
                        queue!(output, Print(left), SetForegroundColor(rule), Print("│"))?;
                        if let Some(tip) = right.strip_prefix(" Tip:") {
                            queue!(
                                output,
                                SetForegroundColor(accent),
                                Print(" "),
                                SetForegroundColor(row.color),
                                SetAttribute(Attribute::Bold),
                                Print("Tip:"),
                                SetAttribute(Attribute::NormalIntensity),
                                SetForegroundColor(accent),
                                Print(tip)
                            )?;
                        } else {
                            queue!(output, SetForegroundColor(accent), Print(right))?;
                        }
                    } else {
                        queue!(output, Print(chars.as_str()))?;
                    }
                } else if !row.foregrounds.is_empty() {
                    let mut current = row.color;
                    for (glyph, &color) in row.text.chars().zip(&row.foregrounds) {
                        if color != current {
                            queue!(output, SetForegroundColor(color))?;
                            current = color;
                        }
                        queue!(output, Print(glyph))?;
                    }
                } else if let Some((color, bold)) = row.working_color {
                    let end = row
                        .text
                        .find('…')
                        .map_or(row.text.len(), |index| index + '…'.len_utf8());
                    let (headline, detail) = row.text.split_at(end);
                    queue!(output, SetForegroundColor(color))?;
                    if bold {
                        queue!(output, SetAttribute(Attribute::Bold))?;
                    }
                    queue!(output, Print(headline))?;
                    if bold {
                        queue!(output, SetAttribute(Attribute::NormalIntensity))?;
                    }
                    queue!(output, SetForegroundColor(row.color))?;
                    if row.text_attribute == Attribute::Dim {
                        queue!(
                            output,
                            SetAttribute(Attribute::Dim),
                            Print(detail),
                            SetAttribute(Attribute::NormalIntensity)
                        )?;
                    } else {
                        queue!(output, Print(detail))?;
                    }
                } else if row.surface.is_some()
                    && let Some(text) = row.text.strip_prefix("❯ ")
                {
                    queue!(
                        output,
                        SetAttribute(Attribute::Bold),
                        Print("❯ "),
                        SetAttribute(Attribute::NormalIntensity),
                        Print(text)
                    )?;
                } else if !row.markdown.is_empty() {
                    let end = paint_markup(
                        &mut output,
                        &row.text,
                        &row.markdown,
                        0,
                        row.color,
                        row.surface.unwrap_or(self.background),
                    )?;
                    queue!(output, Print(&row.text[end..]))?;
                } else {
                    row.paint_text(0, &mut output)?;
                }
                if let Some(range) = &row.selection {
                    let offset: usize = row.text[..range.start]
                        .chars()
                        .map(terminal_cells::width)
                        .sum();
                    queue!(
                        output,
                        MoveTo(row.column + offset as u16, index as u16),
                        SetAttribute(Attribute::Reset),
                        SetForegroundColor(row.color),
                        SetBackgroundColor(row.surface.unwrap_or(self.background)),
                        SetAttribute(Attribute::Reverse),
                        Print(&row.text[range.clone()]),
                        SetAttribute(Attribute::NoReverse)
                    )?;
                }
                if row.surface.is_some() {
                    queue!(
                        output,
                        SetBackgroundColor(self.background),
                        SetForegroundColor(Color::Reset)
                    )?;
                }
                if row.reverse {
                    queue!(output, SetAttribute(Attribute::NoReverse))?;
                }
            }
            if let Some((edge, color)) = row.as_ref().and_then(|row| row.menu_border) {
                queue!(
                    output,
                    SetForegroundColor(color),
                    MoveTo(0, index as u16),
                    Print("│"),
                    MoveTo(edge, index as u16),
                    Print("│")
                )?;
            }
            if let Some(scrollbar) = &self.transcript_scrollbar {
                scrollbar.paint(index as u16, self.background, &mut output)?;
            }
            if let Some(column) = self.dock_start {
                queue!(
                    output,
                    MoveTo(column, index as u16),
                    SetForegroundColor(self.dock_border),
                    Print("▏")
                )?;
                if let Some(Some(row)) = self.dock_rows.get(index) {
                    queue!(
                        output,
                        MoveTo(column + 2, index as u16),
                        SetForegroundColor(row.color)
                    )?;
                    if let Some(patch) = &row.patch {
                        row.paint_patch(patch, self.background, &mut output)?;
                    } else {
                        row.paint_text(0, &mut output)?;
                    }
                }
            }
        }
        if let Some(bar) = &self.secondary_scrollbar {
            for row in bar.top..bar.top + bar.height as u16 {
                if dirty(usize::from(row)) {
                    bar.paint(row, self.background, &mut output)?;
                }
            }
        }
        for link in [&self.bottom_link, &self.copy_badge]
            .into_iter()
            .flatten()
            .filter(|link| dirty(usize::from(link.row)))
        {
            queue!(
                output,
                MoveTo(link.column, link.row),
                SetForegroundColor(link.foreground),
                SetBackgroundColor(link.background),
                SetAttribute(if link.background == Color::Reset {
                    Attribute::Reverse
                } else {
                    Attribute::NoReverse
                }),
                Print(&link.label),
                SetAttribute(Attribute::NoReverse),
                SetForegroundColor(Color::Reset),
                SetBackgroundColor(self.background)
            )?;
        }
        if let Some(overlay) = &self.overlay {
            let rule = "─".repeat(usize::from(overlay.width - 2));
            if dirty(usize::from(overlay.top)) {
                queue!(
                    output,
                    SetBackgroundColor(overlay.background),
                    SetForegroundColor(overlay.border),
                    MoveTo(overlay.left, overlay.top),
                    Print(format!("╭{rule}╮"))
                )?;
            }
            for (index, line) in overlay.body.iter().enumerate() {
                let row = overlay.top + index as u16 + 1;
                if !dirty(usize::from(row)) {
                    continue;
                }
                queue!(
                    output,
                    MoveTo(overlay.left, row),
                    SetBackgroundColor(overlay.background),
                    SetForegroundColor(overlay.border),
                    Print("│"),
                    SetForegroundColor(Color::Reset),
                    Print(" "),
                    SetForegroundColor(overlay.detail)
                )?;
                let (detail, italic) = overlay.aside_colors.map_or(
                    (overlay.detail, false),
                    |(color, offset, asking)| {
                        let row = index + offset;
                        (
                            if row == 0 || asking && row == 1 {
                                color
                            } else {
                                overlay.detail
                            },
                            asking && row == 1,
                        )
                    },
                );
                queue!(output, SetForegroundColor(detail))?;
                let mut start = 0;
                if overlay.aside_colors.is_none()
                    && line.starts_with(['━', '╸'])
                    && line.contains("% in · ")
                {
                    let mut filled = true;
                    for (at, glyph) in line
                        .char_indices()
                        .take_while(|(_, ch)| matches!(ch, '━' | '╸'))
                    {
                        let color = match glyph {
                            '╸' => {
                                filled = false;
                                tui_theme::rgb(0x92a9c0)
                            }
                            _ if filled && !line.starts_with("━━━━━━━━━━━━  0%") => {
                                tui_theme::rgb(0xdbe7f3)
                            }
                            _ => tui_theme::rgb(0x303844),
                        };
                        queue!(output, SetForegroundColor(color), Print(glyph))?;
                        start = at + glyph.len_utf8();
                    }
                    queue!(output, SetForegroundColor(detail))?;
                }
                for span in &overlay.bold[index] {
                    if span.start >= line.len() {
                        break;
                    }
                    let end = span.end.min(line.len());
                    if overlay.dim_detail && start < span.start {
                        queue!(output, SetAttribute(Attribute::Dim))?;
                    }
                    queue!(output, Print(&line[start..span.start]))?;
                    if overlay.dim_detail && start < span.start {
                        queue!(output, SetAttribute(Attribute::NormalIntensity))?;
                    }
                    queue!(
                        output,
                        SetForegroundColor(
                            if index == 0
                                || line.ends_with(" API rate limits")
                                || matches!(
                                    line.as_str(),
                                    "Models"
                                        | "DeepSeek account"
                                        | "Kimi account"
                                        | "Ollama Cloud account"
                                        | "OpenRouter account"
                                )
                            {
                                overlay.heading
                            } else {
                                overlay.foreground
                            }
                        ),
                        SetAttribute(Attribute::Bold),
                        Print(&line[span.start..end]),
                        SetAttribute(Attribute::NormalIntensity),
                        SetForegroundColor(detail)
                    )?;
                    start = end;
                }
                if overlay.dim_detail && start < line.len() {
                    queue!(output, SetAttribute(Attribute::Dim))?;
                }
                if italic {
                    queue!(output, SetAttribute(Attribute::Italic))?;
                }
                if let Some(markup) = overlay.aside_markup.get(index) {
                    start = paint_markup(
                        &mut output,
                        line,
                        &markup.spans,
                        start,
                        detail,
                        overlay.background,
                    )?;
                }
                queue!(output, Print(&line[start..]))?;
                if italic {
                    queue!(output, SetAttribute(Attribute::NoItalic))?;
                }
                if overlay.dim_detail && start < line.len() {
                    queue!(output, SetAttribute(Attribute::NormalIntensity))?;
                }
                let cells: usize = line.chars().map(terminal_cells::width).sum();
                queue!(
                    output,
                    SetForegroundColor(Color::Reset),
                    Print(" ".repeat(usize::from(overlay.width - 3).saturating_sub(cells))),
                    SetForegroundColor(overlay.border),
                    Print("│")
                )?;
                if let Some(scrollbar) = &overlay.scrollbar {
                    scrollbar.paint(row, overlay.background, &mut output)?;
                }
                if index == 0 {
                    queue!(
                        output,
                        MoveTo(overlay.left + overlay.width - 5, row),
                        SetForegroundColor(overlay.foreground),
                        SetAttribute(Attribute::Bold),
                        Print("[x]"),
                        SetAttribute(Attribute::NormalIntensity)
                    )?;
                }
            }
            let bottom = overlay.top + overlay.body.len() as u16 + 1;
            if dirty(usize::from(bottom)) {
                queue!(
                    output,
                    MoveTo(overlay.left, bottom),
                    SetBackgroundColor(overlay.background),
                    SetForegroundColor(overlay.border),
                    Print(format!("╰{rule}╯"))
                )?;
            }
            queue!(output, SetBackgroundColor(self.background))?;
        }
        if let Some((column, row)) = self.caret
            && self.overlay.as_ref().is_none_or(|overlay| {
                !(overlay.top..overlay.top + overlay.body.len() as u16 + 2).contains(&row)
                    || !(overlay.left..overlay.left + overlay.width).contains(&column)
            })
        {
            let input = self.rows[usize::from(row)]
                .as_ref()
                .expect("caret has an input row");
            let offset = usize::from(column.saturating_sub(input.column));
            let (before, _) = terminal_cells::clip(&input.text, offset);
            let tail = &input.text[before.len()..];
            let end = tail
                .char_indices()
                .skip(1)
                .find(|&(_, ch)| terminal_cells::width(ch) > 0)
                .map_or(tail.len(), |(index, _)| index);
            let cell = if end == 0 { " " } else { &tail[..end] };
            queue!(output, MoveTo(column, row))?;
            if self.background == Color::Reset {
                queue!(
                    output,
                    SetForegroundColor(input.color),
                    SetAttribute(Attribute::Reverse),
                    Print(cell),
                    SetAttribute(Attribute::NoReverse)
                )?;
            } else {
                queue!(
                    output,
                    SetForegroundColor(self.background),
                    SetBackgroundColor(input.color),
                    Print(cell),
                    SetBackgroundColor(self.background)
                )?;
            }
            queue!(output, MoveTo(column, row))?;
        } else if self.diff_full {
            queue!(output, MoveTo(3, self.rows.len().saturating_sub(3) as u16))?;
        }
        output.flush()
    }
}

fn remote_css(color: Color) -> Option<String> {
    let value = match color {
        Color::Reset => return None,
        Color::Rgb { r, g, b } => return Some(format!("#{r:02x}{g:02x}{b:02x}")),
        Color::Black => "000000",
        Color::DarkGrey => "767676",
        Color::Red => "ff5555",
        Color::DarkRed => "cd3131",
        Color::Green => "50fa7b",
        Color::DarkGreen => "0dbc79",
        Color::Yellow => "f1fa8c",
        Color::DarkYellow => "b59c48",
        Color::Blue => "79aaff",
        Color::DarkBlue => "4772c6",
        Color::Magenta => "ff79c6",
        Color::DarkMagenta => "bc3fbc",
        Color::Cyan => "8be9fd",
        Color::DarkCyan => "11a8cd",
        Color::White => "ffffff",
        Color::Grey => "cccccc",
        Color::AnsiValue(index) => {
            let base = [
                "000000", "800000", "008000", "808000", "000080", "800080", "008080", "c0c0c0",
                "808080", "ff0000", "00ff00", "ffff00", "0000ff", "ff00ff", "00ffff", "ffffff",
            ];
            return Some(if index < 16 {
                format!("#{}", base[usize::from(index)])
            } else if index >= 232 {
                let grey = (index - 232) * 10 + 8;
                format!("#{grey:02x}{grey:02x}{grey:02x}")
            } else {
                let cube = [0, 95, 135, 175, 215, 255];
                let index = usize::from(index - 16);
                format!(
                    "#{:02x}{:02x}{:02x}",
                    cube[index / 36],
                    cube[index / 6 % 6],
                    cube[index % 6]
                )
            });
        }
    };
    Some(format!("#{value}"))
}

fn welcome_path(path: &std::path::Path, width: usize) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let text = match home.as_ref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) if home.as_deref() != Some(std::path::Path::new("/")) => {
            format!("~/{}", rest.display())
        }
        _ => path.to_string_lossy().into_owned(),
    };
    let (clipped, _) = terminal_cells::clip(&text, width);
    if clipped == text {
        return text;
    }
    let parts: Vec<_> = text.split('/').collect();
    if parts.len() <= 2 {
        return format!("{}…", terminal_cells::clip(&text, width - 1).0);
    }
    let prefix = format!("{}/…/", parts[0]);
    let mut suffix = parts[parts.len() - 1].to_owned();
    for part in parts[1..parts.len() - 1].iter().rev() {
        let candidate = format!("{part}/{suffix}");
        if terminal_cells::clip(&format!("{prefix}{candidate}"), width).1
            < prefix
                .chars()
                .chain(candidate.chars())
                .map(terminal_cells::width)
                .sum()
        {
            break;
        }
        suffix = candidate;
    }
    let shortened = format!("{prefix}{suffix}");
    if terminal_cells::clip(&shortened, width).0 == shortened {
        return shortened;
    }
    let mut start = shortened.len();
    let mut remaining = width - 1;
    for (index, ch) in shortened.char_indices().rev() {
        let cells = terminal_cells::width(ch);
        if cells > remaining {
            break;
        }
        remaining -= cells;
        start = index;
    }
    format!("…{}", &shortened[start..])
}

fn wrap_notice(text: &str, width: usize) -> Vec<String> {
    let mut result = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut cells = 0;
        for chunk in paragraph.split_inclusive(char::is_whitespace) {
            let word = chunk.trim_end();
            let word_width = word.chars().map(terminal_cells::width).sum::<usize>();
            if word_width > 0 && cells > 0 && cells + word_width > width {
                line.truncate(line.trim_end().len());
                result.push(std::mem::take(&mut line));
                cells = 0;
            }
            if word_width > width {
                let mut pieces = wrap(word, width);
                line = pieces.pop().expect("nonempty word");
                cells = line.chars().map(terminal_cells::width).sum();
                result.extend(pieces);
            } else {
                line.push_str(word);
                cells += word_width;
            }
            let spacing = &chunk[word.len()..];
            line.push_str(spacing);
            cells += spacing.chars().map(terminal_cells::width).sum::<usize>();
        }
        line.truncate(line.trim_end().len());
        result.push(line);
    }
    result
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut result = Vec::new();
    for line in text.split('\n') {
        wrap_line(line, width, &mut result);
    }
    result
}

fn wrap_line(line: &str, width: usize, result: &mut Vec<String>) {
    let mut chunk = String::new();
    let mut cells = 0;
    for ch in line.chars().filter(|ch| !ch.is_control()) {
        let width_of_ch = terminal_cells::width(ch);
        if cells > 0 && cells + width_of_ch > width {
            result.push(std::mem::take(&mut chunk));
            cells = 0;
        }
        cells += width_of_ch;
        chunk.push(ch);
    }
    result.push(chunk);
}

#[cfg(test)]
mod tests {
    #[test]
    fn pins_artifact_label_to_the_right_edge_in_terminal_cells() {
        for columns in [22, 80, 140] {
            let (line, start) = super::artifact_status_line(
                "auto mode | ChatGPT(model)",
                "⧉ Coastal Town Studio",
                columns,
            )
            .unwrap();
            assert_eq!(
                line.chars()
                    .map(crate::terminal_cells::width)
                    .sum::<usize>()
                    + 2,
                columns
            );
            assert_eq!(
                line.chars()
                    .take_while(|ch| *ch != '⧉')
                    .map(crate::terminal_cells::width)
                    .sum::<usize>()
                    + 2,
                start
            );
        }
    }

    use super::{Color, Frame};

    #[test]
    fn auto_activity_folds_consecutive_calls_and_keeps_progress_between_groups() {
        let mut history = vec![("❯ ".into(), "first request".into())];
        let mut cards = std::collections::HashMap::new();
        let mut groups = std::collections::HashMap::new();
        for name in ["read_file", "apply_patch"] {
            let event = serde_json::json!({"auto_group":true,"name":name,"label":"example","result":"done"});
            super::update_tool_card(
                &mut history,
                &mut cards,
                &mut groups,
                None,
                &event,
                true,
                false,
            )
            .unwrap();
        }
        assert_eq!(groups.len(), 1);
        let group = groups.values_mut().next().unwrap();
        assert_eq!(group.hidden(), 2);
        group.open = true;
        assert_eq!(group.hidden(), 0);
        history.push((String::new(), "interleaved response".into()));
        let event = serde_json::json!({"auto_group":true,"name":"run_command","label":"check","result":"done"});
        super::update_tool_card(
            &mut history,
            &mut cards,
            &mut groups,
            None,
            &event,
            true,
            false,
        )
        .unwrap();
        assert_eq!(groups.len(), 2);
    }

    #[test]
    fn chat_drag_copies_visible_text_in_both_directions() {
        let _locale = crate::terminal_cells::Utf8Locale::enter().unwrap();
        let mut frame = Frame::new(80, 10, Color::Reset);
        frame.transcript_top = 2;
        frame.transcript_rows = 5;
        frame.line_at(2, 3, "first 界", 60, Color::Reset);
        frame.line_at(4, 3, "second line", 60, Color::Reset);
        frame.line_at(7, 3, "composer", 60, Color::Reset);

        let mut selection = super::ChatSelection::start(&frame, 4, 8).unwrap();
        selection.extend(2, 9);
        assert_eq!(selection.text(), "界\n\nsecond");
        selection.apply(&mut frame);
        assert_eq!(frame.rows[2].as_ref().unwrap().selection, Some(6..9));
        assert_eq!(frame.rows[4].as_ref().unwrap().selection, Some(0..6));

        let mut selection = super::ChatSelection::start(&frame, 2, 3).unwrap();
        selection.extend(2, 9);
        assert_eq!(selection.text(), "first 界");
        assert!(super::ChatSelection::start(&frame, 7, 3).is_none());
    }

    #[test]
    fn copying_fenced_code_omits_the_frame_and_rejoins_wrapped_lines() {
        let _locale = crate::terminal_cells::Utf8Locale::enter().unwrap();
        let source = "    let alpha = 42;\n\n    let beta = alpha;";
        let mut colors = Vec::new();
        for theme in ["dracula", "solarized-light"] {
            let palette = crate::tui_theme::THEMES
                .iter()
                .find(|(name, _, _)| *name == theme)
                .unwrap()
                .2;
            let lines = crate::chat_markdown::render(
                &format!("```rust\n{source}\n```"),
                14,
                super::wrap_notice,
                super::wrap,
                palette,
            );
            assert!(
                lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .all(|(_, style)| style.background.is_none())
            );
            let (_, keyword) = lines[1]
                .spans
                .iter()
                .find(|(range, _)| &lines[1].text[range.clone()] == "let")
                .unwrap();
            colors.push(keyword.foreground);
            let mut frame = Frame::new(40, lines.len() as u16, palette.background);
            frame.transcript_rows = lines.len();
            for (row, line) in lines.iter().enumerate() {
                frame.line_at(row as u16, 3, &line.text, 14, palette.foreground);
                frame.rows[row].as_mut().unwrap().copy = line.copy;
            }
            let mut selection = super::ChatSelection::start(&frame, 0, 3).unwrap();
            selection.extend(lines.len() as u16 - 1, 16);
            assert_eq!(selection.text(), source);
            selection.apply(&mut frame);
            assert!(frame.rows[0].as_ref().unwrap().selection.is_none());
            assert_eq!(
                frame.rows[1]
                    .as_ref()
                    .unwrap()
                    .selection
                    .as_ref()
                    .unwrap()
                    .start,
                "│ ".len()
            );
        }
        assert_ne!(colors[0], colors[1]);
    }

    #[test]
    fn assistant_prose_renders_one_sentence_per_paragraph() {
        let source = "First **sentence. Second** uses `Wait. Retry.`. Third ends here!\n\n- Keep this item. It stays together.";
        let lines = crate::chat_markdown::render(
            source,
            80,
            super::wrap_notice,
            super::wrap,
            crate::tui_theme::THEMES[0].2,
        );
        let text: Vec<_> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            [
                "First sentence.",
                "",
                "Second uses Wait. Retry..",
                "",
                "Third ends here!",
                "",
                "• Keep this item. It stays together.",
            ]
        );
        assert!(lines[0].spans.iter().any(|(span, _)| span.start == 6));
        assert!(lines[2].spans.iter().any(|(span, _)| span.start == 0));
    }

    #[test]
    fn model_markdown_renders_tables_links_and_code() {
        let source = "# Report\n\n**bold and *italic*** · \x60x < y\x60 · [docs][ref] \
                      · [unsafe](javascript:alert)\n\n[ref]: https://example.com/a_(b)\n\n\
                      | Name | Value |\n| :--- | ---: |\n| **item** | \x60yes\x60 |\n| second | longer |\n\n\
                      - [x] Done\n\n\x60\x60\x60rust\nlet n = 42; // **literal**\n\x60\x60\x60";
        let palette = crate::tui_theme::THEMES
            .iter()
            .find(|(name, _, _)| *name == "dracula")
            .unwrap()
            .2;
        let lines =
            crate::chat_markdown::render(source, 72, super::wrap_notice, super::wrap, palette);
        let text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("bold and italic · x < y · docs · unsafe"));
        assert!(text.contains(" Name       Value"));
        assert!(text.contains("━━━━━━━━  ━━━━━━━━"));
        assert!(text.contains(" item         yes"));
        assert!(text.contains("────────  ────────"));
        let narrow = crate::chat_markdown::render(
            "| Name | Value |\n| --- | --- |\n| long_identifier | second_identifier |",
            24,
            super::wrap_notice,
            super::wrap,
            palette,
        );
        assert!(
            narrow
                .iter()
                .any(|line| line.text == " Name   long_identifier")
        );
        assert!(text.contains("☑ Done"));
        assert!(text.contains("let n = 42; // **literal**"));
        assert!(
            lines
                .iter()
                .any(|line| line.spans.iter().any(|(range, style)| {
                    &line.text[range.clone()] == "x < y"
                        && style.inline_code
                        && style.foreground == Some(palette.inline_code())
                        && style.background == Some(palette.inline_code_background())
                }))
        );
        for theme in ["hackerman", "solarized-light"] {
            let palette = crate::tui_theme::THEMES
                .iter()
                .find(|(name, _, _)| *name == theme)
                .unwrap()
                .2;
            let rows = crate::chat_markdown::render(
                "`inline`",
                72,
                super::wrap_notice,
                super::wrap,
                palette,
            );
            let style = &rows[0].spans[0].1;
            assert_ne!(style.foreground, Some(palette.foreground));
            assert_ne!(style.foreground, Some(palette.background));
            assert_ne!(style.background, Some(palette.background));
            assert_eq!(style.background, Some(palette.inline_code_background()));
            assert!(
                style
                    .attributes
                    .contains(&crossterm::style::Attribute::Bold)
            );
        }

        let mut ansi = Vec::new();
        for line in &lines {
            let end = super::paint_markup(
                &mut ansi,
                &line.text,
                &line.spans,
                0,
                Color::Reset,
                Color::Reset,
            )
            .unwrap();
            ansi.extend_from_slice(&line.text.as_bytes()[end..]);
        }
        let ansi = String::from_utf8(ansi).unwrap();
        assert!(
            lines
                .iter()
                .any(|line| line.spans.iter().any(|(range, style)| {
                    &line.text[range.clone()] == "italic"
                        && style
                            .attributes
                            .contains(&crossterm::style::Attribute::Bold)
                        && style
                            .attributes
                            .contains(&crossterm::style::Attribute::Italic)
                        && style.foreground == Some(palette.accent)
                }))
        );
        assert_eq!(lines[0].spans[0].1.foreground, Some(palette.accent));
        assert!(ansi.contains("\x1b]8;;https://example.com/a_(b)\x1b\\docs\x1b]8;;\x1b\\"));
        assert!(!ansi.contains("javascript:"));
        assert!(lines.iter().any(|line| {
            line.text.contains("let n =")
                && line
                    .spans
                    .iter()
                    .any(|(_, style)| style.foreground.is_some())
        }));
        assert_eq!(
            crate::chat_markdown::plain(
                "**Recap:** We used \x60cargo\x60. Next, read [the report](https://example.com)."
            )
            .trim(),
            "Recap: We used cargo. Next, read the report."
        );
    }

    #[test]
    fn dim_rows_stay_dim_across_bold_and_italic_spans() {
        use super::Attribute;

        let mut frame = Frame::new(80, 10, Color::Reset);
        let heading = "※ recap: ";
        let text = "Next, review the results. ";
        let hint = "(/recap off to disable)";
        for (index, line) in [format!("{heading}{text}{hint}"), hint.into()]
            .iter()
            .enumerate()
        {
            frame.line(index as u16, line, 78, Color::Grey);
            let row = frame.rows[index].as_mut().unwrap();
            row.text_attribute = Attribute::Dim;
            if index == 0 {
                row.add_span(0..heading.len(), row.color, Attribute::Bold);
            }
            let start = line.find(hint).unwrap();
            row.add_span(start..line.len(), row.color, Attribute::Italic);

            let mut output = Vec::new();
            row.paint_text(0, &mut output).unwrap();
            let output = String::from_utf8(output).unwrap();
            let hint_style = output.split(hint).next().unwrap();
            let last_dim = hint_style.rfind("\x1b[2m").unwrap();
            assert!(!hint_style[last_dim..].contains("\x1b[22m"));
            assert!(hint_style[last_dim..].contains("\x1b[3m"));
        }
    }

    #[test]
    fn mac_notification_keeps_user_text_out_of_the_script() {
        let icon = "/assets/Eirene.png";
        let commands =
            super::mac_notification_commands("quoted \"title\"", "first\nsecond", Some(icon));
        assert!(commands[0].get_args().any(|arg| arg == icon));
        assert_eq!(commands[0].get_program(), "terminal-notifier");
        assert_eq!(commands[1].get_program(), "osascript");
        let args: Vec<_> = commands[1]
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert!(!args[1].contains("quoted"));
        assert_eq!(&args[2..], ["--", "quoted \"title\"", "first\nsecond"]);
    }

    #[test]
    fn parses_editor_arguments_without_shell_expansion() {
        assert_eq!(
            super::editor_arguments(
                r#""my editor" --flag='a b' empty"" "" literal\ value "$HOME""#
            )
            .unwrap(),
            [
                "my editor",
                "--flag=a b",
                "empty",
                "",
                "literal value",
                "$HOME"
            ]
        );
        assert!(super::editor_arguments("editor 'unfinished").is_none());
    }

    #[test]
    fn repaint_keeps_an_unchanged_popup_and_updates_its_scrollbar_in_place() {
        let palette = super::Palette::named("dracula");
        let mut popup = super::ReferencePopup::new(false, false);
        let mut previous = Frame::new(80, 24, Color::Reset);
        previous.overlay = Some(popup.overlay(80, 24, palette));
        assert_eq!(
            previous.overlay.as_ref().unwrap().background,
            palette.background
        );
        let aside = super::Aside {
            question: "a side question".into(),
            answer: String::new(),
            asking: true,
            position: None,
            drag: None,
            offset: 0,
        };
        assert_eq!(
            aside.layout(80, 24, palette, "dracula", false).0.background,
            palette.background
        );
        let mut current = Frame::new(80, 24, Color::Reset);
        current.overlay = Some(popup.overlay(80, 24, palette));
        current.line(0, "new background text", 78, Color::White);
        let mut output = Vec::new();
        current.paint(Some(&previous), &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("new background text"));
        assert!(!output.contains("ⓘ Help"));
        assert!(!output.contains("\x1b[2J"));

        popup.scroll(crossterm::event::KeyCode::PageDown, 80, 24);
        current.overlay = Some(popup.overlay(80, 24, palette));
        let before = previous
            .overlay
            .as_ref()
            .unwrap()
            .scrollbar
            .as_ref()
            .unwrap();
        let after = current
            .overlay
            .as_ref()
            .unwrap()
            .scrollbar
            .as_ref()
            .unwrap();
        assert!(after.thumb_rows.start > before.thumb_rows.start);
        let mut output = Vec::new();
        current.paint(Some(&previous), &mut output).unwrap();
        assert!(!String::from_utf8(output).unwrap().contains("\x1b[2J"));
    }

    #[test]
    fn redraws_changed_and_removed_rows_and_repaints_after_resize() {
        let mut previous = Frame::new(80, 30, Color::Reset);
        previous.line(1, "unchanged", 78, Color::White);
        previous.line(2, "to remove", 78, Color::White);
        let mut current = Frame::new(80, 30, Color::Reset);
        current.line(1, "unchanged", 78, Color::White);
        current.line(3, "new content", 78, Color::White);

        let mut output = Vec::new();
        current.paint(Some(&previous), &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(!output.contains("unchanged"));
        assert!(!output.contains("\x1b[2J"));
        assert!(output.contains(&format!(
            "{}\x1b[3;1H\x1b[2K",
            crossterm::style::SetForegroundColor(Color::Reset)
        )));
        assert!(output.contains("new content"));

        let mut resized = Frame::new(100, 30, Color::Reset);
        resized.line(1, "unchanged", 98, Color::White);
        let mut output = Vec::new();
        resized.paint(Some(&current), &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("\x1b[2J"));
        assert!(output.contains("unchanged"));
    }
}

#[cfg(test)]
mod banner_tests {
    use super::{Effect, STARTUP_ART};

    #[test]
    fn click_effects_match_the_frozen_reference() {
        // Hash glyphs and heat (to six decimal places) at tick 24 for the
        // line-drawing banner, using eirene.ui.art.frame from the frozen source archive.
        let fixtures = [
            (Effect::Ignite, 0x31fc7bfb),
            (Effect::Ripple, 0x670d4dd0),
            (Effect::Glitch, 0xbccff5ff),
            (Effect::Rain, 0xac012b3f),
            (Effect::Assemble, 0x75323b34),
            (Effect::Scan, 0x3d8d4c8c),
        ];
        for (effect, expected) in fixtures {
            let hash = effect.frame(STARTUP_ART, 24).into_iter().flatten().fold(
                2_166_136_261_u32,
                |hash, (glyph, heat)| {
                    let heat = if glyph == ' ' {
                        0
                    } else {
                        (heat * 1_000_000.0).round_ties_even() as u32
                    };
                    ((hash ^ u32::from(glyph)).wrapping_mul(16_777_619) ^ heat)
                        .wrapping_mul(16_777_619)
                },
            );
            assert_eq!(hash, expected);
        }
    }
}
