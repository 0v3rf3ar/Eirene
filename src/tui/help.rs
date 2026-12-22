use super::{
    COMMAND_ALIASES, HELP_SECTIONS, KeyCode, MenuOverlay, Palette, Scrollbar, wrap_notice,
};
use crate::aside_markup::{Line, Style};
use crate::terminal_cells::{cells, fit, pair};
use crossterm::style::{Attribute, Color};

const KEYS: &str = "Keybindings";
const TIPS: &str = "Tips";

const SHORTCUTS: &[(&str, &str, &str)] = &[
    (
        "F1",
        "Open help",
        "Browse commands, keyboard shortcuts and tips. Press Tab to jump between sections or type a keyword to search all entries.",
    ),
    (
        "Ctrl + K",
        "Show keybindings",
        "Open this section directly from chat. Search by key or action, then press Enter for details. In /help, press Tab to switch sections.",
    ),
    (
        "F2",
        "Choose a model",
        "Open the model picker between turns. Use the arrows to select a model, Enter to confirm or Esc to keep the current one.",
    ),
    (
        "F3",
        "Switch sessions",
        "Open saved conversations between turns. For a text search, try /sessions search followed by a phrase.",
    ),
    (
        "F4",
        "Switch mouse mode",
        "Switch between Eirene mouse controls and native terminal selection. Switch back to use clickable controls and scrollbars.",
    ),
    (
        "F5",
        "Switch chat and diff",
        "When /diff is open on a narrow terminal, alternate between chat and the Git changes view. Wider terminals show both together.",
    ),
    (
        "Ctrl + T",
        "Choose a theme",
        "Open the theme picker from chat. You can also set a theme by name with /theme dracula.",
    ),
    (
        "Shift + Tab",
        "Cycle approval modes",
        "In chat, cycle through manual, accept, auto and plan modes between turns. In Help, jump to the previous section.",
    ),
    (
        "Ctrl + O",
        "Expand or collapse activity",
        "Toggle the latest group of Auto or MCP activity to inspect tool calls without leaving the conversation.",
    ),
    (
        "Ctrl + P",
        "Toggle prompt suggestions",
        "Enable or disable suggested follow-ups. When a suggestion appears, accept it with Tab or the right arrow.",
    ),
    (
        "Shift + Enter",
        "Insert a new line",
        "Continue writing a multiline draft without sending it. Alt + Enter also works. If your terminal sends plain Enter, type a backslash before pressing Enter.",
    ),
    (
        "Alt + Enter",
        "Insert a new line",
        "Use this alternative to Shift + Enter for multiline drafts. A trailing backslash followed by Enter also inserts a line break.",
    ),
    (
        "Enter",
        "Submit or queue a prompt",
        "Send the draft. During a turn, a normal message queues a follow-up. In Help, Enter opens the selected topic without running a command.",
    ),
    (
        "Tab",
        "Complete a slash command",
        "Type / and part of a name, select a match with ↑ or ↓ and press Tab to complete it. In Help, Tab jumps to the next section.",
    ),
    (
        "Tab / →",
        "Accept a suggestion",
        "With an empty draft, copy the suggested follow-up into the input. Edit it before pressing Enter to send.",
    ),
    (
        "↑ / ↓",
        "Move through prompt history",
        "Move through wrapped draft lines or recall earlier prompts at the edges. With a slash menu open, move between matches.",
    ),
    (
        "Home / End",
        "Move to a line boundary",
        "Jump to the beginning or end of the current line. Hold Shift to select to that boundary. In Help, jump to the first or last item.",
    ),
    (
        "Ctrl + A",
        "Move to line start",
        "Move to the beginning of the current line. To select the whole draft, use F7.",
    ),
    (
        "Ctrl + ← / →",
        "Move by word",
        "Move left or right by a word. Alt also works as the modifier. Add Shift to extend the selection by words.",
    ),
    (
        "Ctrl + W",
        "Delete the previous word",
        "Erase the word before the cursor or remove the current selection. Ctrl + Backspace is another way to erase backwards by word.",
    ),
    (
        "Ctrl + Delete",
        "Delete the next word",
        "Erase forwards by word. Alt + Delete also works. To erase backwards use Ctrl + Backspace or Ctrl + W.",
    ),
    (
        "Shift + arrows",
        "Select text",
        "Extend the selection horizontally or vertically in the draft. Use Ctrl + C to copy, Ctrl + X to cut or Esc to clear the selection.",
    ),
    (
        "F6",
        "Select the current line",
        "Select the line containing the cursor. Type to replace it, or copy it to reuse elsewhere.",
    ),
    (
        "F7",
        "Select the whole draft",
        "Select the entire input, including multiple lines. Esc clears the selection without deleting the draft.",
    ),
    (
        if cfg!(target_os = "macos") {
            "Cmd + C / Ctrl + C"
        } else {
            "Ctrl + C"
        },
        "Copy selected text",
        "Copy selected text from the input or chat. Ctrl + Insert also copies. With no selection, Ctrl + C can cancel work or exit an idle session.",
    ),
    (
        "Ctrl + X",
        "Cut selected input",
        "Select part of the draft first. Cut removes the selection from the input and copies it to the clipboard.",
    ),
    (
        "Ctrl + V / Alt + V",
        "Paste from the clipboard",
        "Paste into the draft. A clipboard image can be attached as a file. Terminal shortcuts may intercept these keys.",
    ),
    (
        "PgUp / PgDn",
        "Scroll the conversation",
        "Read older or newer output one page at a time. In Help these keys move a page through results or scroll a long guide.",
    ),
    (
        "Ctrl + E",
        "Jump to the latest output",
        "Return to the bottom after scrolling through earlier messages. This also lets you follow new output as it arrives.",
    ),
    (
        "Esc",
        "Go back or cancel",
        "Close a popup, clear a selection, hide slash choices or leave shell mode. In chat, Esc can interrupt active work. In Help, it backs out of details, clears search, then closes the menu.",
    ),
    (
        "Ctrl + D",
        "Exit",
        if cfg!(windows) {
            "Leave Eirene when idle."
        } else {
            "Leave Eirene when idle. Use /bg instead if you need to keep a session running in the background."
        },
    ),
];

const HINTS: &[(&str, &str, &str)] = &[
    (
        "Shell mode",
        "Run a command with !",
        "Start a draft with ! to run a shell command. Try !pwd to check the directory. The model sees the command and its output, so avoid secrets. Esc leaves shell mode.",
    ),
    (
        "Queue or steer",
        "Choose when to send a correction",
        "Send a normal follow-up to queue it for the next turn. To change the current task while it runs, use /steer followed by the correction.",
    ),
    (
        "Side questions",
        "Ask without losing your place",
        "Use /btw followed by a question to open a separate answer. For example, try /btw What is a merge base? Press Esc to return to chat.",
    ),
    (
        "Multiline drafts",
        "Write several lines before sending",
        "Type a backslash and press Enter to continue on a new line. Repeat for each line, then press Enter without a trailing backslash to submit.",
    ),
    (
        "Mouse selection",
        "Copy text or control the UI",
        "Use F4 to switch mouse modes. In Eirene mode you can drag a popup by its header, click a help topic or use the wheel to navigate.",
    ),
    (
        "Review changes",
        "Inspect edits before committing",
        "Use /diff to view changes. Try /review for feedback or /security-review for a security-focused review. Inspect the patch before using /undo.",
    ),
    (
        "Long chats",
        "Manage context and save history",
        "Check /usage for context use and /compact to summarize earlier messages. Use /sessions export ID PATH to save a copy before clearing a conversation.",
    ),
];

#[derive(Clone, Copy)]
struct Topic {
    note: Option<&'static str>,
    group: &'static str,
    name: &'static str,
    summary: &'static str,
}

impl Topic {
    fn aliases(self) -> impl Iterator<Item = &'static str> {
        COMMAND_ALIASES
            .iter()
            .filter_map(move |&(alias, name)| (name == self.name).then_some(alias))
    }

    fn details(self, width: usize) -> Vec<(String, Tone, bool)> {
        let mut lines = Vec::new();
        let mut add = |text: &str, color, bold| {
            for part in wrap_notice(text, width) {
                lines.push((fit(&part, width), color, bold));
            }
        };
        add(self.group, Tone::Muted, false);
        add("", Tone::Muted, false);
        if let Some(note) = self.note {
            add(self.summary, Tone::Accent, true);
            add("", Tone::Muted, false);
            add(note, Tone::Text, false);
            return lines;
        }
        let (description, examples) = guide(self.name);
        add(description, Tone::Text, false);
        let aliases = self.aliases().collect::<Vec<_>>();
        if !aliases.is_empty() {
            add(
                &format!("Aliases  {}", aliases.join("  ")),
                Tone::Accent,
                true,
            );
        }
        add("", Tone::Muted, false);
        add("Usage", Tone::Accent, true);
        add(examples, Tone::Text, true);
        lines
    }
}

#[derive(Clone, Copy)]
enum Tone {
    Muted,
    Text,
    Accent,
}

fn styled(text: String, color: Color, bold: bool) -> Line {
    let attributes = if bold {
        vec![Attribute::Bold]
    } else {
        Vec::new()
    };
    let spans = vec![(
        0..text.len(),
        Style {
            foreground: Some(color),
            attributes,
            ..Style::default()
        },
    )];
    Line {
        text,
        spans,
        ..Line::default()
    }
}

pub(super) struct Browser {
    topics: Vec<Topic>,
    query: String,
    selected: usize,
    detail: Option<usize>,
}

impl Browser {
    pub(super) fn new(companion: bool, fast: bool) -> Self {
        let topics = HELP_SECTIONS
            .iter()
            .flat_map(|&(group, rows)| {
                rows.iter().map(move |&(name, summary)| Topic {
                    note: None,
                    group,
                    name,
                    summary,
                })
            })
            .filter(|topic| {
                (topic.name != "/snow" || crate::tui_snow::december())
                    && (companion || topic.name != "/companion")
                    && (fast || topic.name != "/fast")
            })
            .chain(
                [(KEYS, SHORTCUTS), (TIPS, HINTS)]
                    .into_iter()
                    .flat_map(|(group, rows)| {
                        rows.iter().map(move |&(name, summary, note)| Topic {
                            group,
                            name,
                            summary,
                            note: Some(note),
                        })
                    }),
            )
            .collect();
        Self {
            topics,
            query: String::new(),
            selected: 0,
            detail: None,
        }
    }

    fn matches(&self) -> Vec<Topic> {
        let query = self.query.to_lowercase();
        let compact = query.replace(' ', "");
        self.topics
            .iter()
            .copied()
            .filter(|t| {
                query.is_empty()
                    || t.name.to_lowercase().contains(&query)
                    || (t.group == KEYS
                        && t.name.to_lowercase().replace(' ', "").contains(&compact))
                    || t.summary.to_lowercase().contains(&query)
                    || t.group.to_lowercase().contains(&query)
                    || t.aliases().any(|a| a.contains(&query))
            })
            .collect()
    }

    pub(super) fn next_section(&mut self, reverse: bool) {
        let keys = self.topics.len() - SHORTCUTS.len() - HINTS.len();
        let tips = keys + SHORTCUTS.len();
        let current = if self.selected < keys {
            0
        } else if self.selected < tips {
            1
        } else {
            2
        };
        self.query.clear();
        self.selected = [0, keys, tips][(current + if reverse { 2 } else { 1 }) % 3];
    }

    pub(super) fn filter(&mut self, text: &str) {
        if self.detail.is_none() {
            self.query.extend(
                text.chars()
                    .filter(|c| !c.is_control())
                    .take(64usize.saturating_sub(self.query.chars().count())),
            );
            self.selected = 0;
        }
    }

    fn size(width: u16, height: u16) -> (usize, usize) {
        let inner = usize::from(width).saturating_sub(8).clamp(4, 88);
        let room = (usize::from(height) * 4 / 5).saturating_sub(2).clamp(1, 26);
        (inner, room)
    }

    pub(super) fn seek(&mut self, offset: usize, max: usize) {
        if let Some(first) = &mut self.detail {
            *first = offset;
        } else {
            let length = self.matches().len();
            self.selected = if offset == 0 {
                0
            } else if offset >= max {
                length.saturating_sub(1)
            } else {
                offset + length.saturating_sub(max) / 2
            };
        }
    }

    pub(super) fn click(&mut self, index: usize) {
        if self.detail.is_none() && index < self.matches().len() {
            self.selected = index;
            self.detail = Some(0);
        }
    }

    // Only the top-level Escape closes the popup.
    pub(super) fn key(&mut self, key: KeyCode, width: u16, height: u16) -> bool {
        let (inner, room) = Self::size(width, height);
        let topics = self.matches();
        if let Some(first) = &mut self.detail {
            let count = topics[self.selected].details(inner).len();
            let end = count.saturating_sub(room);
            *first = (*first).min(end);
            match key {
                KeyCode::Esc | KeyCode::Left | KeyCode::Backspace => self.detail = None,
                KeyCode::Up => *first = first.saturating_sub(1),
                KeyCode::Down => *first = (*first + 1).min(end),
                KeyCode::PageUp => *first = first.saturating_sub(room),
                KeyCode::PageDown => *first = (*first + room).min(end),
                KeyCode::Home => *first = 0,
                KeyCode::End => *first = end,
                _ => {}
            }
            return false;
        }
        let last = topics.len().saturating_sub(1);
        match key {
            KeyCode::Tab | KeyCode::BackTab => self.next_section(key == KeyCode::BackTab),
            KeyCode::Esc if self.query.is_empty() => return true,
            KeyCode::Esc => {
                self.query.clear();
                self.selected = 0;
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.selected = 0;
            }
            KeyCode::Char(c) => self.filter(&c.to_string()),
            KeyCode::Up => self.selected = self.selected.checked_sub(1).unwrap_or(last),
            KeyCode::Down => {
                self.selected = if self.selected >= last {
                    0
                } else {
                    self.selected + 1
                }
            }
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = last,
            KeyCode::PageUp => self.selected = self.selected.saturating_sub(room),
            KeyCode::PageDown => self.selected = (self.selected + room).min(last),
            KeyCode::Enter | KeyCode::Right if !topics.is_empty() => self.detail = Some(0),
            _ => {}
        }
        false
    }

    pub(super) fn overlay(
        &self,
        width: u16,
        height: u16,
        p: Palette,
        position: Option<(i32, i32)>,
    ) -> MenuOverlay {
        let (inner, room) = Self::size(width, height);
        let topics = self.matches();
        let (title, footer, mut rows, first, length) = if let Some(offset) = self.detail {
            let topic = topics[self.selected];
            let lines = topic.details(inner);
            let length = lines.len();
            let first = offset.min(length.saturating_sub(room));
            let footer = if length > room {
                "Esc  Back    ↑ ↓  Scroll    PgUp PgDn  Page"
            } else {
                "Esc  Back to list"
            };
            (
                format!("Help   ›   {}", topic.name),
                footer,
                lines
                    .into_iter()
                    .skip(first)
                    .take(room)
                    .map(|(text, tone, bold)| {
                        styled(
                            text,
                            match tone {
                                Tone::Muted => p.detail,
                                Tone::Text => p.foreground,
                                Tone::Accent => p.reply_accent(),
                            },
                            bold,
                        )
                    })
                    .collect::<Vec<_>>(),
                first,
                length,
            )
        } else {
            let length = topics.len();
            let first = self
                .selected
                .saturating_sub(room / 2)
                .min(length.saturating_sub(room));
            let label = if self.query.is_empty() {
                topics.get(self.selected).map_or("", |t| t.group).to_owned()
            } else {
                format!("Search  {}", self.query)
            };
            let title = pair(
                &format!("ⓘ Help   {label}"),
                &format!(
                    "{} / {length}",
                    if length == 0 { 0 } else { self.selected + 1 }
                ),
                if inner >= 24 { inner - 4 } else { inner },
            );
            let mut rows = Vec::new();
            for (index, t) in topics.iter().enumerate().skip(first).take(room) {
                let active = index == self.selected;
                let marker = if active { "› " } else { "  " };
                let label = if inner >= 34 {
                    format!("{marker}{:<23}{}", t.name, t.summary)
                } else {
                    format!("{marker}{}", t.name)
                };
                let mut text = fit(&label, inner);
                let mut line = if active {
                    text.push_str(&" ".repeat(inner.saturating_sub(cells(&text))));
                    styled(text, p.foreground, true)
                } else {
                    let end = if inner < 34 {
                        text.len()
                    } else {
                        marker.len() + t.name.len()
                    };
                    let mut line = styled(text, p.reply_accent(), true);
                    line.spans[0].0.end = end;
                    line
                };
                if active {
                    let style = &mut line.spans[0].1;
                    if p.background == Color::Reset {
                        style.attributes.push(Attribute::Reverse);
                    } else {
                        style.background = Some(p.accent);
                        style.foreground = Some(p.background);
                    }
                }
                rows.push(line);
            }
            if length == 0 {
                rows.push(styled(
                    fit("No matches. Press Esc to clear the filter.", inner),
                    p.foreground,
                    false,
                ));
            }
            let footer = if inner < 60 {
                "↑↓ Move  Enter Open  Tab Sections  Esc Back"
            } else if self.query.is_empty() {
                "↑↓ Move   Enter Details   Tab Sections   Type to search   Esc Close"
            } else {
                "↑ ↓  Move    Enter  Details    Esc  Clear search"
            };
            (title, footer, rows, first, length)
        };
        if self.detail.is_some() {
            rows.resize_with((rows.len() + 1).min(room), Line::default);
        } else {
            rows.resize_with(room, Line::default);
        }
        let title = if inner >= 24 {
            pair(&title, " × ", inner)
        } else {
            fit(&title, inner)
        };
        rows.insert(0, styled(title, p.reply_accent(), true));
        rows.push(styled(fit(footer, inner), p.detail, false));
        let width_used = (inner + 4) as u16;
        let x = i32::from(width - width_used);
        let y = i32::from(height - rows.len() as u16 - 2);
        let (left, top) = position.unwrap_or((x / 2, y / 2));
        let left = left.clamp(0, x) as u16;
        let top = top.clamp(0, y) as u16;
        MenuOverlay {
            left,
            top,
            width: width_used,
            background: p.background,
            foreground: p.foreground,
            detail: p.detail,
            dim_detail: false,
            heading: p.reply_accent(),
            border: p.accent,
            body: rows.iter().map(|line| line.text.clone()).collect(),
            bold: vec![Vec::new(); rows.len()],
            scrollbar: Scrollbar::new(
                left + width_used - 2,
                top + 2,
                room,
                length,
                first,
                p.foreground,
                p.rule,
            ),
            aside_colors: None,
            aside_markup: rows,
        }
    }
}

fn guide(name: &str) -> (&'static str, &'static str) {
    match name {
        "/btw" => (
            "Ask a side question in a separate popup. Use this for a quick explanation while keeping your place in the main conversation. Esc dismisses the answer.",
            "/btw What does this compiler warning mean?",
        ),
        "/steer" => (
            "Send a correction while a turn is running. Start the message with /steer to change the current work. A regular follow-up waits in the queue.",
            "/steer Keep the public API unchanged",
        ),
        "/clear" => (
            "Erase the current session history and reset the chat. Export a copy with /sessions export before clearing a conversation you want to keep. Workspace files stay in place.",
            "/clear",
        ),
        "/voice" => (
            "Choose On or Off for offline English dictation with Whisper Small. Eirene saves your choice. Hold Space to speak, release to finish, or press Esc to cancel. Gray words may change. Tap Space to type a space. Review the draft and press Enter to send.",
            "/voice\n/voice off",
        ),
        "/compact" => (
            "Summarize earlier messages to reduce the context used by a long conversation. Check /usage first to see how much context the session is using.",
            "/compact",
        ),
        "/plan" => (
            "Inspect the current session plan. The clear option asks for confirmation before removing it. To switch to read-only planning, use /mode plan.",
            "/plan\n/plan clear",
        ),
        "/artifacts" => (
            "Browse saved artifacts, search by title, or open the browser library. Use setup to change the preview address, port and URL path. Turning artifacts off stops previews and hides the footer badge. Saved work stays on disk.",
            "/artifacts\n/artifacts library\n/artifacts setup\n/artifacts close\n/artifacts gallery-link\n/artifacts search dashboard\n/artifacts status\n/artifacts on\n/artifacts off\n/artifacts restore ID REVISION",
        ),
        "/sessions" => (
            "Open the session picker with F3 or search saved conversations. Export takes a session ID and destination path. Import reads a session file.",
            "/sessions\n/sessions search release notes\n/sessions export ID PATH\n/sessions import PATH",
        ),
        "/radio" => (
            "Fetch Lofi Girl’s live stream directory each time you open the menu. Choose a stream and press Enter to open it in your browser.",
            "/radio",
        ),
        "/heatmap" => (
            "Explore daily token use across saved chats, streaks, tools and your most used model. Lifetime includes undated usage. The calendar uses dated records only. Model and Fast Mode percentages use turns with recorded values. Artifacts matches your library.",
            "/heatmap",
        ),
        "/usage" => (
            "Inspect token use for this session and the context occupied by the latest request. The panel updates during a turn. A ~ marks an estimate until the provider reports counts.",
            "/usage",
        ),
        "/connect" => (
            "Choose a provider and follow its sign-in prompts. Select a model with /model once connected. Enter credentials only in the provider prompt.",
            "/connect\n/connect ollama",
        ),
        "/model" => (
            "Open the model picker with F2 or supply a model name directly. Available models depend on the connected provider.",
            "/model\n/model MODEL_NAME",
        ),
        "/fast" => (
            "Request faster serving or routing from a supported provider. Availability and pricing depend on your provider and model.",
            "/fast\n/fast on\n/fast off",
        ),
        "/think" => (
            "Set the thinking preference for a compatible local model. Use on or off to save an explicit preference for the provider.",
            "/think on\n/think off",
        ),
        "/prompt-suggest" => (
            "Show suggested follow-ups after replies. Press Tab or → on an empty input to accept a suggestion. Ctrl + P toggles suggestions.",
            "/prompt-suggest on\n/prompt-suggest off",
        ),
        "/recap" => (
            "Control automatic session recaps. Use this when you want a short reminder of earlier work on returning to a conversation.",
            "/recap on\n/recap off",
        ),
        "/mode" => (
            "Choose how Eirene handles actions and approvals. Shift + Tab cycles through manual, accept, auto and plan. Use list to inspect trusted specialist profiles.",
            "/mode\n/mode manual\n/mode accept\n/mode auto\n/mode plan\n/mode list",
        ),
        "/theme" => (
            "Open the theme picker with Ctrl + T or enter a theme name. Check how the preview looks against your terminal background.",
            "/theme\n/theme dracula",
        ),
        "/diff" => (
            "Inspect pending Git changes in the active workspace. Wide terminals show a side panel above the input. On narrow screens press F5 to switch between chat and diff.",
            "/diff\n/diff on\n/diff off",
        ),
        "/review" => (
            "Ask for a review of staged, unstaged and untracked changes. Supply a Git revision to change the comparison base. Use /diff to inspect the patch yourself.",
            "/review\n/review main\n/review HEAD~1",
        ),
        "/security-review" => (
            "Review Git changes for security defects. Without a revision the review covers pending changes. Supply a branch or commit to choose a comparison base.",
            "/security-review\n/security-review main",
        ),
        "/undo" => (
            "Restore files changed by the last recorded turn. Check /diff first to see pending changes and save any edits you need to keep.",
            "/undo",
        ),
        "/companion" => (
            "Show or hide the terminal companion. This option appears when the terminal supports the companion display.",
            "/companion\n/companion on\n/companion off",
        ),
        "/notification" => (
            "Toggle desktop notifications or choose a setting explicitly. Send a test notification to verify that your desktop can display it.",
            "/notification test\n/notification on\n/notification off",
        ),
        "/config" => (
            "Open the configuration file in your editor. Save your changes before returning to Eirene. Use /doctor to check the configuration.",
            "/config",
        ),
        "/rc" => (
            "Copy the private link or scan the QR code. Pair within 10 minutes and approve only matching codes. Use setup to change the address, port and URL path for the next start. Stop disconnects all devices.",
            "/rc\n/rc setup\n/rc stop",
        ),
        "/doctor" => (
            "Check runtime health in this workspace. The default check stays local. Use --json for structured output. In a trusted workspace, --live-mcp starts or contacts enabled MCP servers.",
            "/doctor\n/doctor --json\n/doctor --live-mcp\n/doctor --json --live-mcp",
        ),
        "/pwd" => (
            if cfg!(windows) {
                "Print the full path of the active workspace."
            } else {
                "Print the full path of the active workspace. Check this before reviewing Git changes, managing workspace notes or scheduling a routine."
            },
            "/pwd",
        ),
        "/help" => (
            "Press F1 to open Help. Use Tab or Shift + Tab to switch between commands, keybindings and tips. Ctrl + K opens keybindings directly from chat. Type a name, alias or keyword to filter. Use ↑ and ↓ to select, Enter to read details and Esc to go back. In chat, type / and press Tab to complete a command.",
            "/help",
        ),
        #[cfg(unix)]
        "/bg" => (
            "Return to the shell while this session keeps running. List detached sessions with eirene ls and reconnect with eirene --resume ID.",
            "/bg",
        ),
        "/ps" => (
            "Open the background command list with /ps. Select a process with the arrow keys and press S to request a stop.",
            "/ps",
        ),
        "/subagents" => (
            "Browse agent sessions linked to the active conversation. Select an entry to switch to it and inspect the delegated work.",
            "/subagents",
        ),
        "/sandbox" => (
            "Inspect the execution environment, active permissions, network access and workspace restrictions. Use /permissions to change access.",
            "/sandbox",
        ),
        "/status" => (
            "Inspect MCP servers and connection states. Select a server with ↑ or ↓ and press Tab to toggle its tools. For a failed or untrusted server, C prepares a troubleshooting prompt.",
            "/status",
        ),
        "/goal" => (
            "Set an objective for this session. Use the bare command to check progress. Pause to interrupt pursuit of the goal, resume to continue or edit to change the objective.",
            "/goal Add tests for the parser\n/goal\n/goal pause\n/goal edit Cover empty inputs too\n/goal resume\n/goal clear",
        ),
        "/permissions" => (
            "Choose where commands can write. Read-only restricts edits and workspace-write allows project edits. Full access removes sandbox isolation. Check /sandbox after changing permissions.",
            "/permissions\n/permissions read-only\n/permissions workspace-write\n/permissions danger-full-access",
        ),
        "/update" if cfg!(windows) => (
            "Download and verify the Windows installer. Save your work and exit Eirene in all terminals when prompted. Use check for availability only.",
            "/update check\n/update\n/update edge",
        ),
        "/update" => (
            "Check for a newer release or start an update. Use check to inspect availability before installing. The edge channel offers development builds.",
            "/update check\n/update\n/update edge check",
        ),
        "/restart" => (
            "Reopen the current session in a new Eirene process. Finish or stop the active turn and wait for any update check to complete first.",
            "/restart",
        ),
        "/exit" => (
            if cfg!(windows) {
                "Leave the terminal interface. Ctrl + D also exits."
            } else {
                "Leave the terminal interface. Ctrl + D also exits. Use /bg instead when you need the session to keep running."
            },
            "/exit",
        ),
        "/memory" => (
            "Manage notes for the active workspace. List notes to find their numbers. Omit the replacement text when editing to open the editor. Clear removes all workspace notes.",
            "/memory\n/memory add Use cargo test\n/memory edit 1\n/memory delete 1\n/memory clear",
        ),
        "/skills" => (
            "Browse skills and manage which ones are available. Review a skill’s instructions before enabling it. Use /plugins to manage the sources that provide additional skills.",
            "/skills",
        ),
        "/plugins" => (
            "Browse available plugins and manage marketplaces. Review the source and capabilities before enabling a plugin. Check /doctor for plugin configuration issues.",
            "/plugins",
        ),
        "/mcp" => (
            "Manage Model Context Protocol servers. Enter toggles the selected server and Delete asks before removing it. Use add to configure a server or /status to inspect its tools.",
            "/mcp\n/mcp add\n/status",
        ),
        "/search-api" => (
            "Choose a web search provider and enter the API key in the dedicated prompt. Leave keys out of slash commands and chat history.",
            "/search-api",
        ),
        #[cfg(unix)]
        "/schedule" => (
            "Set up a recurring routine with the system scheduler. Supply the task now or enter it in the wizard, then choose a name, working directory and schedule.",
            "/schedule\n/schedule Summarize recent commits",
        ),
        #[cfg(unix)]
        "/routines" => (
            "Inspect scheduled routines, previous runs and saved outputs. Create a routine with /schedule if the list is empty.",
            "/routines",
        ),
        "/snow" => (
            "Toggle the snowfall effect for this session. Run the same command again to switch it back.",
            "/snow",
        ),
        _ => unreachable!("missing command guide for {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_available_commands() {
        let browser = Browser::new(true, true);
        for name in ["/bg", "/background", "/schedule", "/routines"] {
            assert!(!browser.matches().iter().any(|topic| topic.name == name));
            assert!(crate::routines::command_args(name).is_none());
        }
        assert!(browser.matches().iter().any(|topic| topic.name == "/ps"));
    }

    #[test]
    fn every_topic_has_a_guide_and_fits_after_resize() {
        let mut browser = Browser::new(true, true);
        let palette = Palette::named("dracula");
        for (index, topic) in browser.matches().into_iter().enumerate() {
            if topic.note.is_none() {
                assert!(guide(topic.name).1.contains(topic.name));
            }
            browser.selected = index;
            for (width, height) in [(8, 6), (26, 12), (80, 24), (120, 40)] {
                for detail in [None, Some(0), Some(100)] {
                    browser.detail = detail;
                    let overlay = browser.overlay(width, height, palette, None);
                    assert!(overlay.left + overlay.width <= width);
                    assert!(overlay.top + overlay.body.len() as u16 + 2 <= height);
                    for row in overlay.aside_markup {
                        assert!(cells(&row.text) <= usize::from(overlay.width - 4));
                        for (range, _) in row.spans {
                            assert!(row.text.get(range).is_some());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn scrolling_across_keybindings_moves_one_row_at_a_time() {
        let mut browser = Browser::new(true, true);
        let offset = |browser: &Browser| {
            browser
                .overlay(80, 24, Palette::named("dracula"), None)
                .scrollbar
                .unwrap()
                .offset
        };
        browser.next_section(false);
        let first = offset(&browser);
        browser.key(KeyCode::Up, 80, 24);
        assert_eq!(offset(&browser), first - 1);
        browser.key(KeyCode::Down, 80, 24);
        assert_eq!(offset(&browser), first);
        browser.key(KeyCode::Down, 80, 24);
        assert_eq!(offset(&browser), first + 1);
    }

    #[test]
    fn browse_search_and_return_without_losing_selection() {
        let mut browser = Browser::new(false, false);
        assert!(
            browser
                .matches()
                .iter()
                .all(|t| !matches!(t.name, "/companion" | "/fast"))
        );
        browser.key(KeyCode::Up, 80, 24);
        assert_eq!(browser.selected, browser.topics.len() - 1);
        browser.key(KeyCode::Down, 80, 24);
        assert_eq!(browser.selected, 0);
        browser.filter("git");
        browser.key(KeyCode::Down, 80, 24);
        let name = browser.matches()[browser.selected].name;
        browser.key(KeyCode::Enter, 80, 24);
        assert_eq!(browser.detail, Some(0));
        assert!(!browser.key(KeyCode::Esc, 80, 24));
        assert_eq!(browser.matches()[browser.selected].name, name);
        assert!(!browser.key(KeyCode::Esc, 80, 24));
        browser.filter("/quit");
        assert_eq!(browser.matches()[0].name, "/exit");
        browser.filter("zzz");
        browser.key(KeyCode::Enter, 80, 24);
        assert_eq!(browser.detail, None);
        assert!(!browser.key(KeyCode::Esc, 80, 24));
        assert!(browser.key(KeyCode::Esc, 80, 24));
    }
}
