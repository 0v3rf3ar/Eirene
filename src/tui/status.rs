//! A fixed-height overview of the configured MCP servers, like the memory and
//! sandbox panels. Each enabled, trusted server is probed live with
//! `extensions::probe_server`. Rows carry the server name on the left and its
//! state on the right — a green ● Connected, a grey ○ Disabled, an amber-orange
//! ⚠ Failed — painted with [`Palette::status_colors`] so every theme keeps the
//! same meaning in its own colors. A remote server that turns the probe away
//! for want of credentials reads Needs sign-in instead. Arrow keys move a
//! selection: the detail pane spells out the selected server's failure error,
//! and Tab expands a connected server into a summary of its tools. `c` writes
//! a ready-to-send prompt — the server's name, how it is configured, and the
//! failure's error — into the composer, but only for servers that need fixing
//! (failed or untrusted); `l` starts the sign-in flow for a failed remote
//! server: eirene opens its OAuth page in the browser, or asks for a Bearer
//! token when it advertises no OAuth.

use super::wrap_notice;
use crate::aside_markup::{Line, Style};
use crate::terminal_cells::{cells, fit};
use crate::tui_theme::Palette;
use crossterm::style::Attribute;
use std::io;
use std::ops::Range;

/// A popup body line: its text plus the bold ranges it keeps.
type Body = (String, Vec<Range<usize>>);
/// A laid-out line before its spans become styled markup.
type Styled = (String, Vec<(Range<usize>, Style)>);

/// How many detail lines the selected server may occupy before the panel gives
/// the space back to the server list.
const DETAIL_LIMIT: usize = 8;

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

/// One configured MCP server. `probe` is `None` until the live test finishes (or
/// for servers that are never probed because they are disabled or untrusted);
/// a successful probe carries the discovered `(name, description)` tool pairs.
pub(super) struct Server {
    pub name: String,
    /// How the server is launched (its command or URL), for the fix-it prompt.
    pub spec: String,
    pub enabled: bool,
    pub untrusted: bool,
    /// Whether the server is remote (a URL). Only remote servers can sign in
    /// through OAuth or an Authorization header.
    pub remote: bool,
    pub probe: Option<io::Result<Vec<(String, String)>>>,
}

/// Which of [`Palette::status_colors`] a row's state paints in.
#[derive(Clone, Copy)]
enum Tint {
    /// Connected: green.
    Ok,
    /// Failed or waiting on trust: the amber-orange warning color.
    Warn,
    /// Disabled or still testing: the theme's neutral grey.
    Muted,
}

impl Server {
    /// The row's state: its tint, its glyph, and its label. A failed probe
    /// warns with `⚠` rather than a circle — unless a remote server turned
    /// the probe away for want of credentials, which reads Needs sign-in —
    /// and the label carries no tool count; the detail pane lists the tools.
    fn state(&self) -> (Tint, &'static str, String) {
        if self.untrusted {
            return (Tint::Warn, "●", "Needs trust".to_owned());
        }
        if !self.enabled {
            return (Tint::Muted, "○", "Disabled".to_owned());
        }
        match &self.probe {
            None => (Tint::Muted, "●", "Testing…".to_owned()),
            Some(Ok(_)) => (Tint::Ok, "●", "Connected".to_owned()),
            Some(Err(error)) => {
                if self.remote && crate::routines::extensions::needs_sign_in(&error.to_string()) {
                    (Tint::Warn, "●", "Needs sign-in".to_owned())
                } else {
                    (Tint::Warn, "⚠", "Failed".to_owned())
                }
            }
        }
    }

    /// Whether this server has something for `c` to fix: it failed its probe
    /// or waits on trust. Connected and disabled servers get no prompt.
    fn debuggable(&self) -> bool {
        self.untrusted || matches!(self.probe, Some(Err(_)))
    }

    /// Whether `l` (sign in) applies: a remote, enabled, trusted server whose
    /// probe failed — signing in is the most likely fix, whether it wants
    /// OAuth or a Bearer token.
    fn signable(&self) -> bool {
        self.remote && self.enabled && !self.untrusted && matches!(self.probe, Some(Err(_)))
    }

    /// The detail pane's lines for this server. `expanded` (→ on a connected
    /// server) swaps the status blurb for a summary of its tools.
    fn detail_lines(&self, expanded: bool, width: usize) -> Vec<String> {
        if self.untrusted {
            return wrap_notice(
                "Review native host access in /mcp. Plugin servers also require plugin trust in /plugins.",
                width,
            );
        }
        if !self.enabled {
            return wrap_notice(
                &format!(
                    "Disabled in configuration. Enable it with /mcp enable {}.",
                    self.name
                ),
                width,
            );
        }
        match &self.probe {
            None => wrap_notice("Testing the connector…", width),
            Some(Err(error)) => {
                if self.remote && crate::routines::extensions::needs_sign_in(&error.to_string()) {
                    return wrap_notice(
                        "The server rejected the connection — it wants credentials. \
                         Press l to sign in: eirene opens its OAuth page in the browser, \
                         or asks for a Bearer token when it offers no OAuth.",
                        width,
                    );
                }
                wrap_notice(&crate::plain(&error.to_string()), width)
            }
            Some(Ok(tools)) => {
                if tools.is_empty() {
                    return wrap_notice("Connected — no tools exposed.", width);
                }
                if !expanded {
                    return wrap_notice(
                        &format!(
                            "Connected — {} tool{}. Press Tab to list {}.",
                            tools.len(),
                            plural(tools.len()),
                            if tools.len() == 1 { "it" } else { "them" }
                        ),
                        width,
                    );
                }
                tools
                    .iter()
                    .take(DETAIL_LIMIT)
                    .map(|(name, description)| {
                        if description.is_empty() {
                            fit(&format!("• {name}"), width)
                        } else {
                            fit(&format!("• {name}: {description}"), width)
                        }
                    })
                    .collect()
            }
        }
    }

    /// A ready-to-send prompt asking the model to diagnose or fix this server,
    /// carrying its name, how it is configured, and the failure's error.
    fn debug_prompt(&self) -> String {
        let mut prompt = format!("The MCP server \"{}\" needs your help.\n\n", self.name);
        prompt.push_str(&format!("It is configured to run:\n  {}\n\n", self.spec));
        if self.untrusted {
            prompt.push_str("It has no native trust approval and cannot run.\n\n");
            prompt.push_str(
                "Explain native host permissions and the steps I can take to \
                 review this server safely. Do not grant trust for me.",
            );
        } else if !self.enabled {
            prompt.push_str("It is currently disabled in configuration.\n\n");
            prompt.push_str(
                "Please explain what this server provides, how to enable it, and whether \
                 enabling it is safe.",
            );
        } else {
            match &self.probe {
                None => {
                    prompt
                        .push_str("It is still being tested, so I do not have its result yet.\n\n");
                    prompt.push_str(
                        "Please help me troubleshoot why this MCP server may be slow or \
                         hanging on startup.",
                    );
                }
                Some(Err(error)) => {
                    prompt.push_str(&format!(
                        "It failed to start with this error:\n  {}\n\n",
                        crate::plain(&error.to_string())
                    ));
                    prompt.push_str(
                        "Please help me diagnose and fix it. Explain the likely cause and give \
                         me concrete steps or configuration changes to resolve it. If you \
                         cannot fix it directly, tell me exactly what to check and where.",
                    );
                }
                Some(Ok(tools)) => {
                    prompt.push_str(&format!(
                        "It is connected and exposes {} tool{}:\n",
                        tools.len(),
                        plural(tools.len())
                    ));
                    for (name, description) in tools {
                        if description.is_empty() {
                            prompt.push_str(&format!("  - {name}\n"));
                        } else {
                            prompt.push_str(&format!(
                                "  - {}: {}\n",
                                name,
                                crate::plain(description)
                            ));
                        }
                    }
                    prompt.push_str(
                        "\nPlease summarize what these tools do and how I should use them \
                         together to be effective.",
                    );
                }
            }
        }
        prompt
    }
}

pub(super) struct Panel {
    pub servers: Vec<Server>,
    pub selected: usize,
    /// Whether → has expanded the selected connected server into its tool list.
    pub expanded: bool,
}

impl Panel {
    pub fn size(width: u16, height: u16) -> (usize, usize) {
        let w = usize::from(width.saturating_sub(4)).clamp(1, 68);
        let h = usize::from(height.saturating_sub(2)).clamp(2, 20);
        (w, h)
    }

    /// Move the selection, wrapping at both ends; each server starts collapsed.
    pub fn move_selection(&mut self, delta: isize) {
        if self.servers.is_empty() {
            self.selected = 0;
            return;
        }
        let len = self.servers.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
        self.expanded = false;
    }

    /// → toggles the selected connected server's tool summary.
    pub fn toggle_tools(&mut self) {
        self.expanded = !self.expanded;
    }

    /// Record a probe result by server name. Returns false when no such server
    /// is listed (the popup was closed or the list changed under us).
    pub fn apply(&mut self, name: &str, result: io::Result<Vec<(String, String)>>) -> bool {
        match self.servers.iter_mut().find(|server| server.name == name) {
            Some(server) => {
                server.probe = Some(result);
                true
            }
            None => false,
        }
    }

    fn selected_server(&self) -> Option<&Server> {
        self.servers
            .get(self.selected.min(self.servers.len().saturating_sub(1)))
    }

    /// The fix-it prompt for the selected server, or `None` when nothing is listed.
    pub fn debug_prompt(&self) -> Option<String> {
        self.selected_server().map(Server::debug_prompt)
    }

    /// Whether `c` applies to the selected server: only failed or untrusted
    /// servers have something to fix. Connected and disabled servers do not.
    pub fn debuggable(&self) -> bool {
        self.selected_server().is_some_and(Server::debuggable)
    }

    /// Whether `l` (sign in) applies to the selected server: a failed remote
    /// server that can still be reached is the one case signing in fixes.
    pub fn signable(&self) -> bool {
        self.selected_server().is_some_and(Server::signable)
    }

    /// The selected server's name, for starting its sign-in flow.
    pub fn sign_in_name(&self) -> Option<String> {
        self.selected_server().map(|server| server.name.clone())
    }

    pub fn render(&self, width: u16, height: u16, palette: Palette) -> (Vec<Body>, Vec<Line>) {
        let (w, h) = Self::size(width, height);
        let (accent, second) = palette.panel_pair();
        let (ok, warn, neutral) = palette.status_colors();
        let label = Style {
            attributes: vec![Attribute::NormalIntensity, Attribute::Bold],
            foreground: Some(accent),
            ..Style::default()
        };
        let value = Style {
            attributes: vec![Attribute::NormalIntensity],
            foreground: Some(second),
            ..Style::default()
        };
        let muted = Style {
            attributes: vec![Attribute::Dim],
            ..Style::default()
        };
        let state_style = |tint: Tint| {
            let color = match tint {
                Tint::Ok => ok,
                Tint::Warn => warn,
                Tint::Muted => neutral,
            };
            Style {
                attributes: vec![Attribute::NormalIntensity],
                foreground: Some(color),
                ..Style::default()
            }
        };
        let mut lines: Vec<Styled> = Vec::new();

        let mut title = String::from("Status");
        match self.servers.len() {
            0 => {}
            1 => title.push_str(" · 1 MCP server"),
            count => title.push_str(&format!(" · {count} MCP servers")),
        }
        let title = fit(&title, w);
        lines.push((title.clone(), vec![(0..title.len(), label.clone())]));

        if self.servers.is_empty() {
            lines.push(("no MCP servers are configured yet".to_owned(), Vec::new()));
            lines.push((
                "/mcp add <name> sets one up interactively".to_owned(),
                Vec::new(),
            ));
        } else {
            let selected = self.selected.min(self.servers.len() - 1);
            let server = &self.servers[selected];
            let detail = server.detail_lines(self.expanded, w);
            let detail = detail.into_iter().take(DETAIL_LIMIT).collect::<Vec<_>>();
            let detail_cost = if detail.is_empty() {
                0
            } else {
                1 + detail.len()
            };
            let server_room = h.saturating_sub(1 + detail_cost + 1);
            let total = self.servers.len();
            let clipped = total > server_room;
            let shown = if clipped {
                server_room.saturating_sub(1).min(total)
            } else {
                server_room.min(total)
            };
            for (index, server) in self.servers.iter().take(shown).enumerate() {
                let (tint, glyph, state) = server.state();
                let marker = if index == selected { "→ " } else { "  " };
                let prefix = format!("{marker}{glyph} ");
                let name = fit(
                    &server.name,
                    w.saturating_sub(cells(&prefix) + cells(&state) + 1),
                );
                let gap = w
                    .saturating_sub(cells(&prefix) + cells(&name) + cells(&state))
                    .max(1);
                let head = format!("{prefix}{name}");
                let text = format!("{head}{}{state}", " ".repeat(gap));
                let marker_len = marker.len();
                let glyph_len = glyph.len();
                let head_len = head.len();
                let text_len = text.len();
                let painted = state_style(tint);
                lines.push((
                    text,
                    vec![
                        (0..marker_len, label.clone()),
                        (marker_len..marker_len + glyph_len, painted.clone()),
                        (marker_len + glyph_len + 1..head_len, label.clone()),
                        (text_len - state.len()..text_len, painted),
                    ],
                ));
            }
            if clipped {
                lines.push((
                    format!("({} more servers are not shown.)", total - shown),
                    Vec::new(),
                ));
            }
            if !detail.is_empty() {
                lines.push(("─".repeat(w), Vec::new()));
                for row in detail {
                    let len = row.len();
                    lines.push((row, vec![(0..len, value.clone())]));
                }
            }
            // The hint offers only the actions that apply to the selected
            // server: sign-in for a failed remote server, the fix-it prompt
            // for failed or untrusted ones, the tool summary for a connected
            // server with tools.
            let hint = if server.signable() {
                "l sign in · c ask AI · esc close"
            } else if server.debuggable() {
                "c ask AI · esc close"
            } else if server.enabled
                && !server.untrusted
                && matches!(server.probe.as_ref(), Some(Ok(tools)) if !tools.is_empty())
            {
                "tab tools · esc close"
            } else {
                "esc close"
            };
            let hint_len = hint.len();
            lines.push((hint.to_owned(), vec![(0..hint_len, muted)]));
        }
        lines.truncate(h);
        let body = lines
            .iter()
            .map(|(text, _)| (text.clone(), Vec::new()))
            .collect();
        let markup = lines
            .into_iter()
            .map(|(text, spans)| Line {
                text,
                spans,
                ..Line::default()
            })
            .collect();
        (body, markup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routines::extensions::needs_sign_in;
    use crate::tui_theme::Palette;

    fn server(
        name: &str,
        enabled: bool,
        untrusted: bool,
        probe: Option<io::Result<Vec<(String, String)>>>,
    ) -> Server {
        Server {
            name: name.to_owned(),
            spec: format!("{name}-cmd"),
            enabled,
            untrusted,
            remote: false,
            probe,
        }
    }

    fn remote_server(
        name: &str,
        enabled: bool,
        untrusted: bool,
        probe: Option<io::Result<Vec<(String, String)>>>,
    ) -> Server {
        Server {
            name: name.to_owned(),
            spec: format!("https://{name}.example/mcp"),
            enabled,
            untrusted,
            remote: true,
            probe,
        }
    }

    fn texts(panel: &Panel, width: u16, height: u16) -> Vec<String> {
        let (body, _) = panel.render(width, height, Palette::named("dracula"));
        body.into_iter().map(|(text, _)| text).collect()
    }

    fn panel(servers: Vec<Server>, selected: usize) -> Panel {
        Panel {
            servers,
            selected,
            expanded: false,
        }
    }

    #[test]
    fn shows_probe_results_and_the_selected_error() {
        let panel = panel(
            vec![
                server(
                    "github",
                    true,
                    false,
                    Some(Ok(vec![("issue".into(), "File an issue".into())])),
                ),
                server(
                    "docs",
                    true,
                    false,
                    Some(Err(io::Error::other("connection refused"))),
                ),
                server("figma", false, false, None),
                server("linear", true, true, None),
            ],
            1,
        );
        let rows = texts(&panel, 80, 30);
        let joined = rows.join("\n");
        assert!(joined.contains("4 MCP servers"));
        let github = rows.iter().find(|row| row.contains("github")).expect("row");
        assert!(github.ends_with("Connected"));
        assert!(github.contains("●"));
        let docs = rows.iter().find(|row| row.contains("docs")).expect("row");
        assert!(docs.ends_with("Failed"));
        assert!(
            docs.contains("⚠"),
            "a failed server warns instead of circling"
        );
        assert!(joined.contains("figma") && joined.contains("Disabled"));
        assert!(joined.contains("linear") && joined.contains("Needs trust"));
        assert!(joined.contains("connection refused"));
        assert!(!joined.contains("Connected ·"), "rows drop the tool count");
    }

    #[test]
    fn tab_expands_a_connected_servers_tools() {
        let mut panel = panel(
            vec![server(
                "github",
                true,
                false,
                Some(Ok(vec![
                    ("create_issue".into(), "File an issue".into()),
                    ("search".into(), "Search issues".into()),
                ])),
            )],
            0,
        );
        let collapsed = texts(&panel, 80, 30).join("\n");
        assert!(collapsed.contains("Press Tab to list them"));
        assert!(!collapsed.contains("create_issue"));
        panel.toggle_tools();
        let expanded = texts(&panel, 80, 30).join("\n");
        assert!(expanded.contains("create_issue") && expanded.contains("File an issue"));
        assert!(expanded.contains("search") && expanded.contains("Search issues"));
    }

    #[test]
    fn empty_panel_points_at_mcp() {
        let joined = texts(&panel(Vec::new(), 0), 80, 30).join("\n");
        assert!(joined.contains("no MCP servers"));
        assert!(joined.contains("/mcp add"));
    }

    #[test]
    fn selection_moves_and_marks() {
        let mut panel = panel(
            vec![
                server("alpha", true, false, Some(Ok(vec![]))),
                server("beta", true, false, Some(Ok(vec![]))),
            ],
            0,
        );
        assert!(texts(&panel, 80, 30).iter().any(|t| t.starts_with("→")));
        panel.move_selection(1);
        assert_eq!(panel.selected, 1);
        assert!(
            texts(&panel, 80, 30)
                .iter()
                .any(|t| t.contains("→") && t.contains("beta"))
        );
    }

    #[test]
    fn keeps_the_state_visible_for_long_names() {
        let panel = panel(
            vec![server(
                "a-very-long-server-name-that-overflows",
                true,
                false,
                Some(Ok(vec![])),
            )],
            0,
        );
        let row = texts(&panel, 40, 30)
            .into_iter()
            .find(|text| text.contains("Connected"))
            .expect("server row");
        assert!(row.ends_with("Connected"));
        assert!(row.contains("…"), "the name clips, the state stays whole");
        assert!(cells(&row) <= 36);
    }

    #[test]
    fn states_paint_the_themes_status_colors() {
        let panel = panel(
            vec![
                server("up", true, false, Some(Ok(vec![]))),
                server("down", true, false, Some(Err(io::Error::other("boom")))),
                server("off", false, false, None),
            ],
            0,
        );
        let palette = Palette::named("dracula");
        let (ok, warn, neutral) = palette.status_colors();
        let (_, markup) = panel.render(80, 30, palette);
        let painted = |needle: &str| {
            for line in &markup {
                for (range, style) in &line.spans {
                    if line.text[range.clone()] == *needle {
                        return style.foreground;
                    }
                }
            }
            None
        };
        assert_eq!(painted("Connected"), Some(ok));
        assert_eq!(painted("●"), Some(ok));
        assert_eq!(painted("Failed"), Some(warn));
        assert_eq!(painted("⚠"), Some(warn));
        assert_eq!(painted("Disabled"), Some(neutral));
    }

    #[test]
    fn only_broken_servers_offer_the_fix_it_prompt() {
        let mut panel = panel(
            vec![
                server("up", true, false, Some(Ok(vec![]))),
                server("down", true, false, Some(Err(io::Error::other("boom")))),
                server("off", false, false, None),
                server("untrusted", true, true, None),
            ],
            0,
        );
        assert!(!panel.debuggable(), "connected servers get no prompt");
        panel.move_selection(1);
        assert!(panel.debuggable(), "a failed server can be fixed");
        panel.move_selection(1);
        assert!(!panel.debuggable(), "disabled servers get no prompt");
        panel.move_selection(1);
        assert!(panel.debuggable(), "untrusted servers can be fixed");
    }

    #[test]
    fn hints_match_the_selected_servers_state() {
        let servers = || {
            vec![
                server(
                    "up",
                    true,
                    false,
                    Some(Ok(vec![("issue".into(), "File an issue".into())])),
                ),
                server("down", true, false, Some(Err(io::Error::other("boom")))),
                server("off", false, false, None),
            ]
        };
        let hint_of = |selected: usize| {
            let rows = texts(&panel(servers(), selected), 80, 30);
            rows.last().cloned().unwrap_or_default()
        };
        assert_eq!(hint_of(0), "tab tools · esc close");
        assert_eq!(hint_of(1), "c ask AI · esc close");
        assert_eq!(hint_of(2), "esc close");
    }

    #[test]
    fn auth_failures_of_remote_servers_read_needs_sign_in() {
        let panel = panel(
            vec![
                remote_server(
                    "hosted",
                    true,
                    false,
                    Some(Err(io::Error::other(
                        "curl: (22) The requested URL returned error: 401",
                    ))),
                ),
                server(
                    "local",
                    true,
                    false,
                    Some(Err(io::Error::other("executable not found"))),
                ),
            ],
            0,
        );
        let rows = texts(&panel, 80, 30);
        let hosted = rows.iter().find(|row| row.contains("hosted")).expect("row");
        assert!(hosted.ends_with("Needs sign-in"));
        assert!(hosted.contains("●"));
        let local = rows.iter().find(|row| row.contains("local")).expect("row");
        assert!(local.ends_with("Failed"));
        assert!(local.contains("⚠"));
    }

    #[test]
    fn detection_reads_like_credentials_problems() {
        assert!(needs_sign_in(
            "curl: (22) The requested URL returned error: 401"
        ));
        assert!(needs_sign_in("MCP initialize: HTTP 403 forbidden"));
        assert!(needs_sign_in("MCP initialize: unauthorized"));
        assert!(needs_sign_in(
            "MCP credentials expired; run /mcp login hosted"
        ));
        assert!(!needs_sign_in("MCP executable is not on PATH"));
        assert!(!needs_sign_in("connection refused"));
        assert!(!needs_sign_in("MCP tools/list: timed out"));
    }

    #[test]
    fn sign_in_is_offered_for_failed_remote_servers() {
        let mut selection = panel(
            vec![
                remote_server("hosted", true, false, Some(Err(io::Error::other("401")))),
                server("local", true, false, Some(Err(io::Error::other("boom")))),
                remote_server("up", true, false, Some(Ok(vec![]))),
                remote_server("off", false, false, None),
            ],
            0,
        );
        assert!(selection.signable());
        assert_eq!(selection.sign_in_name().as_deref(), Some("hosted"));
        selection.move_selection(1);
        assert!(!selection.signable(), "local servers cannot sign in");
        selection.move_selection(1);
        assert!(!selection.signable(), "connected servers need no sign-in");
        selection.move_selection(1);
        assert!(!selection.signable(), "disabled servers are never probed");

        let rows = texts(
            &panel(
                vec![remote_server(
                    "hosted",
                    true,
                    false,
                    Some(Err(io::Error::other("401"))),
                )],
                0,
            ),
            80,
            30,
        );
        assert_eq!(
            rows.last().map(String::as_str),
            Some("l sign in · c ask AI · esc close")
        );
    }

    #[test]
    fn debug_prompt_names_the_server_and_its_error() {
        let panel = panel(
            vec![server(
                "broken",
                true,
                false,
                Some(Err(io::Error::other("executable not found"))),
            )],
            0,
        );
        let prompt = panel.debug_prompt().expect("a prompt");
        assert!(prompt.contains("broken"));
        assert!(prompt.contains("broken-cmd"));
        assert!(prompt.contains("executable not found"));
    }

    #[test]
    fn notes_when_more_servers_than_fit() {
        let servers = (0..25)
            .map(|i| server(&format!("server-{i:02}"), true, false, Some(Ok(vec![]))))
            .collect();
        let rows = texts(&panel(servers, 0), 80, 12);
        assert!(
            rows.iter()
                .any(|t| t.contains("more servers are not shown"))
        );
        assert!(rows.len() <= 12);
    }
}
