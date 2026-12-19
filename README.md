# eirene 0.1.0

eirene is a terminal coding agent that works in your project with the model you choose. It can read and edit files, run commands, review changes, and create interactive HTML artifacts. Execution modes control when eirene asks for approval.

[Downloads](https://github.com/0v3rf3ar/eirene/releases)

## Background sessions

On Linux and macOS, enter `/bg` during a turn to return to the shell while Eirene keeps working. Run `eirene ls` to see detached sessions, including idle ones, and `eirene --resume ID` to reconnect from another terminal on the same machine. Use `eirene sessions` for saved history.

## Install

| Platform | Release builds | Default install directory |
| --- | --- | --- |
| Linux | AMD64 and ARM64, for glibc and musl | `~/.local/bin` |
| macOS | Intel and Apple Silicon | `~/.local/bin` |
| Windows | AMD64 and ARM64 | `%LOCALAPPDATA%\Programs\eirene` |

On Linux and macOS, run this in Bash.

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/0v3rf3ar/eirene/master/install.sh)
```

On Windows, run this in PowerShell.

```powershell
irm https://raw.githubusercontent.com/0v3rf3ar/eirene/master/install.ps1 | iex
```

The installers select the matching archive and verify it against the release checksum manifest.

### Tab completion

The installers set up completion for detected shells. Open a new terminal after
installing. Try typing `eirene --resu` and pressing Tab to get `eirene --resume`.
On Linux and macOS, `eirene mc` completes to `eirene mcp`. The native Windows
build currently lacks the MCP and plugin subcommands.

For a source build, put the new binary on PATH and load completion for the
current shell with one of these commands.

| Shell | Command |
| --- | --- |
| Bash, including Git Bash | `source <(eirene completions bash)` |
| Zsh | `source <(eirene completions zsh)` |
| Fish | `eirene completions fish \| source` |
| PowerShell | `eirene completions powershell \| Out-String \| Invoke-Expression` |

Completion reads local names and IDs without contacting providers. Set
`EIRENE_NO_COMPLETIONS=1` during installation to skip completion setup.
Skipping PATH setup also skips completion setup.

## Start a session

```sh
eirene --version
eirene doctor
eirene -C ./my-project
```

Run `/connect` to choose a model provider. In the Linux and macOS terminal interface, open `/help` or press F1 to browse commands. Press Tab to jump between commands, keybindings and tips, or Shift + Tab to go back. Ctrl + K and `/keybindings` open the shortcut list directly. Type to filter by name, alias, key combination or description. Use ↑ and ↓ to select a command and Enter to read its guide and examples. Esc returns to the list, clears a filter or closes help.

eirene prints a resume command when you leave a terminal session. Run `eirene --resume` to choose a saved session, or pass its ID to open it directly.

Eirene names new sessions locally from the first prompt, without a model request. It keeps existing names and uses a short prompt preview when it cannot identify a subject. Repeated prompts get alternate phrasings. If those run out, a word label such as `· Amber Finch` distinguishes the session.

### From planning to implementation

In interactive Plan mode, Eirene asks a few questions before finalizing the plan. Choose a suggested option or type your own answer to continue the interview. Eirene then asks whether to implement the finished plan. Choose Yes and select a reasoning level to continue in the same conversation in Auto mode. The level applies to that implementation turn only. If the model has no adjustable levels, confirm the current setting. Decline or cancel either prompt to keep planning.

### Automatic context compaction

Eirene checks the context budget before each turn and between tool calls. When the next request reaches the threshold, it summarizes older conversation turns and keeps recent turns intact when space permits. The summary is saved with the session. During tool use, Eirene shortens older outputs and preserves tool call and result pairs.

Use `/compact` to summarize sooner. To set an earlier automatic trigger, set `context.compact_at` in `config.json` to a token count. The current request, instructions and tools also consume space. If the current request alone exceeds the model window, shortening history may still leave it too large.

### Control a session from your phone

On Linux and macOS, run `/rc` in the session you want to share. The Windows build uses the Windows console interface.

1. Connect the phone to the same trusted network. The default HTTPS mode shows the local CA certificate path in the terminal. Transfer that certificate securely and trust it on your phone.
2. Copy the private link or choose **Show QR code** if `qrencode` is installed. If your phone cannot scan the dotted code, use **Copy link**. Open the link within 10 minutes.
3. Name the phone and request access. Compare the six digits on both screens before approving in eirene.
4. Tap **/** for commands, **+** to attach a file, or the arrow to send. Run `/rc stop` in the terminal to disconnect all devices.

Swipe through recent messages directly on the phone. Tap **Earlier messages** or **Newer messages** at the edge of the transcript to load another page. **↓ Latest** returns to the live reply.

Use `/rc setup` to change the address, service port, or URL path. Each choice saves immediately. If remote control is active, run `/rc stop` and then `/rc` to apply changes. Localhost is limited to this computer. Direct domain mode uses unencrypted HTTP. For a reverse proxy, forward the original Host header to the local upstream shown by eirene.

### Diagnose an installation

In chat, run `/doctor` to check the active workspace. It accepts the same
`--json` and `--live-mcp` flags as the CLI.

Run `eirene doctor` from the workspace you want to check. The older
`eirene --doctor` form still works. Use `eirene doctor --json` for automation.
The exit code is 1 for failed checks and 0 for a report with only warnings or
informational findings. Unavailable platform features are marked as skipped.

Doctor checks local configuration, storage, provider settings, shell tools,
runner availability, routines, plugins, skills and MCP definitions. It attempts
a read-only sandbox launch on Linux and macOS. On Windows it probes workspace
file tools and checks for PowerShell. Host commands require separate approval.

By default, doctor does not send model requests or start MCP servers.
In a trusted workspace, `eirene doctor --live-mcp` starts or contacts enabled
MCP servers and requests their tool or resource lists. This may run configured
commands and use saved authentication. Disabled and untrusted connectors are
skipped. Reports include local paths and extension names. Review before sharing.

### Custom OpenAI-compatible endpoints

Select a model with `/connect custom-openai` or `/model` to choose its reasoning level. Eirene remembers the selection per model. For unfamiliar aliases without capability details, the picker offers low, medium and high. Choose **model default** to omit the effort field. Explicit model restrictions take precedence.

Eirene sends the conversation UUID as `prompt_cache_key` for both Chat Completions and Responses. Chat Completions also requests streaming usage. If the endpoint rejects either field by name with HTTP 400 or 422 before output, Eirene retries without that field. The endpoint controls cache hits and usage reporting.

### Compare provider cache usage

Run `python3 scripts/bench-provider-cache.py` to summarize saved usage for your configured models. It uses the local release build if present. Pass `--binary PATH` to select another executable.

Use `--live` to send three potentially billable questions per provider. The first question includes a synthetic inventory. Two different follow-ups reference the same table in the saved session. The benchmark checks each answer and leaves the sessions in your normal history. Repeat `--provider ID` to select providers, or omit it to include all configured providers. Add `--json` for per-turn usage.

```sh
python3 scripts/bench-provider-cache.py --live --provider deepseek --provider kimi
```

Hit rate divides total cached input by total input. Follow-up rate excludes the first turn. A dash indicates missing data. Model tokenizers and cache policies vary, so these percentages alone cannot determine cost.

### ChatGPT cache diagnostics

With the ChatGPT plan provider, eirene sends the same conversation UUID in the `session-id` and `thread-id` headers and the `prompt_cache_key` field. Tool calls, retries and resumed conversations reuse that UUID. New conversations get a fresh UUID. The provider decides which input tokens to reuse. To experiment with an explicit user prompt marker on GPT-5.6 and later, set `EIRENE_CHATGPT_CACHE_BREAKPOINT=1`. If the endpoint rejects the cache marker, eirene retries without it before running tools.

For per-request usage, set `EIRENE_HARNESS_DIAGNOSTICS=1` and look for `eirene.response` events on stderr. The `cached` field counts input tokens read from cache. The `cache_write_tokens` field counts writes. A null value means the provider omitted that measurement. The `eirene.cache_breakpoint_rejected` event identifies retries caused by an unsupported marker.

Separately, eirene saves the last model’s numeric limits and capability flags for up to five minutes in `chatgpt-model-limits.json` in its data directory. A change of model or access token triggers a fresh lookup.

### macOS permissions

Use `/sandbox` to check Seatbelt in the current project. Sandboxed commands require `/usr/bin/sandbox-exec`. Read-only mode blocks file creation, and workspace-write confines ordinary file writes to the project. Tools that need scratch space can use a project-local temporary directory in workspace-write mode, for example `mkdir -p .tmp && TMPDIR="$PWD/.tmp" make`. Keep unrelated secrets outside the project. Shell reads extend beyond the workspace.

### Windows permissions

Run `/sandbox` to check the current workspace. Use `/permissions read-only` to list directories and read UTF-8 files, or `/permissions workspace-write` to also create and replace files in existing directories. These tools accept relative paths on local drives and files up to 256 KiB. Plan mode keeps file access read-only.

PowerShell commands run with your Windows account permissions. In workspace-write mode, review each command before approving it. Headless runs require explicit full access for PowerShell. A timeout ends the foreground job. Commands you type with `!` run directly on the host.

### Artifacts

Artifacts start off. Use `/artifacts on`, `/artifacts off`, or `/artifacts status`. The setting persists across projects in `interface.artifacts`. Choose **Open Artifact Library** in `/artifacts` to browse saved work, or go straight there with `/artifacts library`. Choose **Open library in browser** for visual previews, workspace filters and adjustable card sizes. Turning artifacts off stops the preview server and hides the footer badge. Saved work stays on disk.

Use `/artifacts setup` to choose a random or fixed service port and library path independently of `/rc`. The default is local HTTP on `127.0.0.1` with a random port and path. Run `/artifacts close` to stop an active server, then `/artifacts gallery-link` to start it with the saved settings and show the URL.

- **All interfaces** binds HTTP to `0.0.0.0` and uses the computer’s LAN IPv4 address in links. Use only on a trusted network.
- **Reverse proxy** asks for the public hostname, public HTTPS port and local HTTP port. Forward the complete path and original Host header (including any nonstandard public port) to `127.0.0.1` on the service port. For a fixed path such as `/work/apps/`, forward everything under that path.

The library has no login. Anyone with access to its URL can view and delete artifacts. A fixed URL can work again after restart. Require authentication at the proxy before exposing the library.

Ask for an interactive report, visual study or small app. The agent can check drafts in local Chromium before publication. Set `EIRENE_CHROMIUM` to a browser executable if discovery fails. Draft checks use temporary data. Only vision-capable models can review screenshots.

Use the browser viewer to compare revisions, switch to phone width, enter fullscreen or export the selected HTML. Restore an earlier HTML version from the terminal revision history or with `/artifacts restore ID REVISION`. This appends a revision and keeps current saved data. Exported HTML runs offline without the viewer's storage bridge.

## Manage plugins

On Linux and macOS, `eirene plugin` and `eirene plugins` use the same user-wide storage as the in-session `/plugins` menu. Run `eirene plugin --help` for commands and `eirene plugin marketplace --help` for marketplace sources.

```sh
eirene plugin list --available --json
eirene plugin install eirene-skills@eirene-bundled
eirene plugin details eirene-skills
eirene plugin enable eirene-skills
eirene plugin disable eirene-skills
eirene plugin uninstall eirene-skills
```

Only enable plugins you trust. Enabling permits their scripts and connectors to run. Installing a plugin or updating its contents resets trust. Use `eirene plugin marketplace add ./catalog` to register a local marketplace, then `eirene plugin install name@marketplace` to select an entry. Each plugin name can have one installation. Only `--scope user` is supported.

`eirene plugin init NAME` creates an editable manifest in the installed plugins directory. Keep a separate copy of your work before uninstalling, since uninstall deletes that directory. Use `eirene plugin validate PATH --strict` to check basic manifest fields and treat missing metadata as errors.

## Build from source

Install the stable Rust toolchain. Unix builds also need OpenSSL development headers and libraries. Linux builds additionally need OpenSSL 3: the Copilot provider's SDK (`copilot-sdk`) links the system's dynamic OpenSSL 3 and rejects OpenSSL 4 until upstream adds it. Linux musl builds exclude the GitHub Copilot provider because the SDK cannot be used from fully static binaries. On Windows, install the Visual Studio C++ Build Tools and Windows SDK.

```sh
cargo test --locked
cargo build --locked --release
```

The executable is `target/release/eirene` on Unix and `target/release/eirene.exe` on Windows.

### Working on providers

Start in [src/providers/mod.rs](src/providers/mod.rs) for the shared request loop. Provider modules contain service-specific code. For example, [chatgpt.rs](src/providers/chatgpt.rs) handles ChatGPT session headers and cache markers, [chatgpt/auth.rs](src/providers/chatgpt/auth.rs) handles sign-in, and [ollama.rs](src/providers/ollama.rs) handles Ollama model discovery.

| Area | Files in `src/providers/` |
| --- | --- |
| Provider IDs, endpoints and model discovery | `protocol.rs`, `catalog.rs`, `limits.rs`, `metadata.rs` |
| Request construction and tool calls | `request.rs`, `reasoning.rs`, `tool_wire.rs` |
| HTTP, retries and streaming | `http.rs`, `transport.rs`, `stream.rs` |
| Token usage, rate limits and account status | `metrics.rs`, `rate_limits.rs`, `accounts.rs` |

On Unix, run `python3 scripts/check-provider-protocols.py target/release/eirene` after building to exercise the provider protocols with synthetic responses and no live credentials.

## Releases

A Git tag matching the Cargo version, such as `v0.1.0`, runs the release workflow. GitHub Actions tests and packages all eight platform builds, checks their executable formats, and publishes the archives, both installers, and `SHA256SUMS`.

See the [security policy](SECURITY.md) for reporting issues and the [Apache 2.0 license](LICENSE) for licensing.
