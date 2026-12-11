# Rust migration acceptance checklist

Reference commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d` on `python-reference`.
An unchecked item needs passing Rust evidence.

## Phase gates

- [x] Freeze Python source and inventory its commands.
- [ ] Capture exact terminal cells and browser screenshots for fixed UI fixtures.
- [ ] Record packaged Python startup, rendering, streaming, session browsing, and memory baselines.
- [ ] Verify CLI, configuration, and session interchange against Python fixtures.
- [ ] Verify provider, agent, permission, and sandbox behavior.
- [ ] Verify terminal and web appearance and interactions on supported platforms.
- [ ] Verify background sessions, integrations, and automation.
- [ ] Verify Linux glibc/musl AMD64/ARM64, macOS Intel/Apple Silicon, and Windows AMD64/ARM64 packages, upgrades, and rollback.
- [ ] Measure 30% faster median startup, 25% lower peak memory, 2× faster warm listing at 10,000 logs, and no p95 interaction or streaming regression.

## Python command inventory

### Connections and access

- [ ] `/connect [provider]`
- [ ] `/model [name]`
- [ ] `/fast [on|off|status]`
- [ ] `/think [think|nothink]`
- [ ] `/agents [auto|manual|accept|plan]`
- [ ] `/agents list`
- [ ] `/permissions [sandboxed|full-access]`
- [ ] `/sandbox`
### Conversation and project work

- [ ] `/review [base]`
- [ ] `/security-review [base]`
- [ ] `/diff [on|off]`
- [ ] `/undo`
- [ ] `/memory`, `/memory add <text>`, `/memory edit <n> <text>`, `/memory delete <n>`, `/memory clear`
- [ ] `/plan`, `/plan clear`
- [ ] `/sessions`
- [ ] `/sessions search TEXT`
- [ ] `/sessions export ID PATH`
- [ ] `/sessions import PATH`
- [ ] `/subagents [parent|root|SESSION_ID]`
- [ ] `/compact`
- [ ] `/clear`
- [ ] `/bg`
- [ ] `/btw QUESTION`
- [ ] `/webui [port|stop|status]`
- [ ] `/remote [telegram|share|stop]`
- [ ] `/usage`
### Skills, plugins and external tools

- [x] `/skills` manages shipped-format skill files natively. Local bundles and GitHub repository sources can be installed on Unix.
- [x] `/plugins` manages manifest bundles and their trust settings in Rust. Trusted plugin Markdown commands are available in the Unix terminal.
- [x] Trusted manifest `SessionStart` and `UserPromptSubmit` hooks run from Rust using the platform sandbox. Plan mode skips hook execution.
- [x] Ponytail session controls and default settings use the upstream hooks and require Node.js.
- [x] `/mcp` manages native connector configuration, JSON import, connection testing, and manual bearer credentials on Unix.
- [x] Enabled MCP tools are discovered and called by Rust during interactive turns and routines.
- [x] `/search-api` configuration is native. Keyring mode uses Secret Service or the macOS Keychain.
### Automation

- [ ] `/schedule [prompt]`
- [ ] `/routines`
### Interface and Eirene itself

- [ ] `/theme [name]`
- [x] `/companion [on|off]` in the Linux terminal fixtures
- [ ] `/notification [on|off|test]`
- [ ] `/prompt-suggest [on|off]`
- [ ] `/recap [on|off]`
- [ ] `/keybindings`
- [ ] `/config`
- [ ] `/help`
- [ ] `/update [edge] [check]`
- [ ] `/restart`
- [ ] `/pwd`
- [ ] `/exit`
### Launch options

### General

- [ ] `-h`, `--help`
- [ ] `-v`, `--version`
- [ ] `-C DIR`, `--directory DIR`
- [ ] `--resume [UUID]`
- [ ] `ls`
- [ ] `--continue`
- [ ] `--doctor`
- [ ] `--no-color`
- [ ] `--reduce-motion`
- [ ] `--debug`
### Headless runs

- [ ] `-p TEXT`, `--prompt TEXT`
- [ ] `--provider NAME`, `--model NAME`
- [ ] `--mode auto|manual|accept|plan`
- [ ] `--tools LIST`
- [ ] `--mcp SERVERS`
- [ ] `--skills NAMES`
- [ ] `--access sandboxed|full-access`
- [ ] `--timeout SECONDS`
- [ ] `--max-steps N`
- [ ] `--max-tokens N`
- [ ] `-q`, `--quiet`
- [ ] `--json`
- [ ] `--stream-json`
- [ ] `--choice KEY`
- [ ] `--command-input TEXT`
- [ ] `--task ID`
### Discovery

- [ ] `--list-providers`
- [ ] `--configured-providers`
- [ ] `--list-models [PROVIDER]`

## Provider inventory

- [ ] `anthropic`
- [ ] `chatgpt`
- [ ] `chatgpt-plan`
- [ ] `copilot`
- [ ] `custom-anthropic`
- [ ] `custom-openai`
- [ ] `deepseek`
- [ ] `gemini`
- [ ] `kimi`
- llama.cpp support was removed from the Rust port. The entries below describe earlier builds.
- [ ] `ollama`
- [ ] `ollama-local`
- [ ] `omniroute`
- [ ] `perplexity`
- [ ] `xai`

## Verification evidence

### Reference and local regression runs

- `cargo test --offline` passed all seven Rust tests.
- `cargo clippy --offline --all-targets -- -D warnings` passed.
- From a temporary extraction of `git archive python-reference`, run `PYTHONPATH="$PWD" /home/s3p/Projects/Eirene/.venv/bin/python -m pytest -q tests/test_session_index.py tests/test_session_portability.py`. All eight Python tests passed.
- Run `/home/s3p/Projects/Eirene/.venv/bin/python scripts/capture-python-terminal.py REF_DIR OUTPUT.svg` twice against the extracted reference. The two SVGs matched byte for byte with `cmp`. The [100×32 transcript frame](images/rust-parity/python-terminal-100x32.svg) fixes the provider response and random seed and normalizes temporary paths, session IDs, and SVG IDs. This covers one terminal state. The remaining terminal states, browser screenshots, and Rust comparisons are pending.

### Session import

- `cargo test --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `cargo build --offline` passed after adding session import.
- `target/debug/eirene sessions import FIXTURE.json` returned a new ID in an isolated `EIRENE_HOME`. The frozen Python reference reopened it with `Session.resume(id)` and recovered the user context state, assistant tool call, and tool result. `target/debug/eirene sessions show ID` displayed the imported conversation. Importing an object without a messages array failed and created no session.
- This verifies JSON import and on-disk replay. The Python slash-command interface and full-fidelity Rust export remain pending.

### Session export

- `target/debug/eirene sessions export reference --json` matched the frozen Python `export_session("reference", destination, format="json")` as parsed JSON on a fixture with compaction, attachments, user context state, assistant tool calls, provider response metadata, and a tool result with an artifact ID.
- The Markdown export rendered the compacted summary and tool result. `sessions show` continued to include the original pre-compaction turn.
- Both export comparison and the repeated import replay used `python -P` with `PYTHONPATH` pointing to the extracted reference and an assertion on the loaded module path. This avoids resolving Python files from the Rust branch.
- `cargo test --offline` passed eight tests, including the export replay regression. `cargo clippy --offline --all-targets -- -D warnings` and `git diff --check` passed. Export parity for malformed record repair and exact Markdown formatting still needs broader fixtures.

### Workspace selection and continuation

- `target/debug/eirene -C WORKSPACE -p TEXT --model demo --json` saved a new prompt in that workspace with a simulated Ollama response.
- `target/debug/eirene -C WORKSPACE -p TEXT --continue --json` reused the matching session ID and model even with a newer session in a different workspace. A missing directory failed, an empty workspace printed the Python-style message, and combining `--resume` with `--continue` failed.
- `cargo test --offline` passed eight tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --offline`, and `git diff --check` passed. Workspace selection for the future interactive UI is still pending.

### Headless stdin and Python UI reference run

- `cargo test --offline` passed nine tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --offline`, and `git diff --check` passed.
- With a simulated Ollama response, `target/debug/eirene -p - --model demo --json` used piped input as the prompt. A regular prompt appended input in a `<stdin>` block. Empty input and input above 4 MiB exited with status 2. A regular prompt with an open, idle pipe proceeded after the three-second grace period.
- The frozen-reference run of `python -m pytest -q tests/test_tui.py tests/test_webui.py tests/test_session_index.py tests/test_session_portability.py` completed with 282 passed, 9 failed, and 69 errors. Web UI fixtures require a local listener. A separate IPv4 socket probe in this sandbox returned `PermissionError` (errno 1). The combined UI baseline remains unaccepted. Separate terminal failures still need diagnosis, and network-backed checks require an environment that permits loopback sockets.

### Local Ollama configuration

- `cargo test --offline` passed ten tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --offline`, and `git diff --check` passed.
- In an isolated `EIRENE_HOME`, a simulated transport verified that `target/debug/eirene -p TEXT --json` selected the saved provider-scoped model and base URL from sectioned config. Additional checks verified `--model` precedence, `OLLAMA_HOST` precedence for model discovery, and rejection of the unsupported Ollama cloud provider.
- Config loading is read-only and currently covers local Ollama provider, model, and base URL. Python config migration, credential lookup, and other settings remain pending.

### Provider discovery

- Compared `--list-providers --json` and `--configured-providers --json` between `target/debug/eirene` and the frozen Python entry point (`python -P -m eirene` with the extracted reference on `PYTHONPATH`). In a fixture with a local provider and a saved cloud connection, discovery rows matched in order and value after removing the Rust-specific `supported` field. The fixture credential was absent from output.
- Rust currently marks only local Ollama as supported. OmniRoute discovery still depends on the future plugin port. The rest of the Python headless JSON envelope is pending.
- `cargo test --offline` passed ten tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --offline`, and `git diff --check` passed.

### Explicit model discovery

- `target/debug/eirene --list-models ollama-local --json` and `--list-models=ollama-local --json` returned the simulated local model list even with a different provider selected in config. A provider named directly after `--list-models` took precedence over `--provider`, following the Python entry point's explicit command argument.
- Smoke checks also covered the `local-ollama` alias, unsupported providers, and conflicting discovery flags. The existing Rust model-list JSON array is preserved. Additional provider adapters and the Python JSON envelope remain pending.
- `cargo test --offline` passed ten tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --offline`, and `git diff --check` passed.

### Installation diagnostics

- Compared `target/debug/eirene --doctor --json` with frozen Python `python -P -m eirene --doctor --json` using an isolated home. Readiness, schema, provider summary, data paths, counts, crash list, and scheduler tool detection matched on the local Ollama fixture. The fixture credential was absent from output, and the config hash stayed the same.
- `target/debug/eirene --doctor` reported ready for the fixture. An unknown provider returned status 1 and a JSON report with `ok: false`. Rust reports the Rust runtime and its current transport requirement. Keyring and sandbox status still depend on their future integrations. Windows writability currently uses filesystem metadata and needs platform verification.
- `cargo test --offline` passed ten tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --offline`, and `git diff --check` passed.

### Headless event output

- `target/debug/eirene -p TEXT --model fixture --stream-json` emitted start, text, and result JSON lines against a simulated Ollama stream. The session IDs agreed and the result included the provider's input and output token counts. A simulated provider failure emitted an error and a failed result, then exited with status 1.
- `-q` suppressed the session notice while keeping the answer. Combining `--json` and `--stream-json` returned status 2. The original Rust `--json` format is still available. Tool events, preflight error events, and timeout and interruption status parity remain pending.
- `cargo test --offline` passed ten tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --offline`, and `git diff --check` passed.

### Prompt deadline status

- A simulated Ollama transfer exceeded `--timeout 1` after emitting a partial answer. Plain output and `--stream-json` exited with status 124. The stream emitted an error and final result with `timeout`, retained the partial answer in the result, and created no session.
- Simulated connection timeouts before the prompt deadline still returned status 1, with or without `--timeout`. This check used a transport shim because local socket setup is restricted in the sandbox. Signal interruption parity remains pending.
- `cargo test --offline` passed ten tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --offline`, and `git diff --check` passed.

### Ollama reply token limit

- A simulated Ollama transport verified that `target/debug/eirene -p TEXT --model fixture --max-tokens 12` sent `options.num_predict: 12`. Additional cases verified sectioned `agent.reply_tokens`, a legacy flat override, clamping saved settings to the Python config range, omission when unset, and rejection of zero and discovery-only usage.
- The limit currently caps a single Ollama reply. Python's cumulative token budget across agent steps and its model profile defaults remain pending.
- `cargo test --offline` passed ten tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --offline`, and `git diff --check` passed.

### Saved Ollama context and thinking settings

- A simulated Ollama request confirmed that saved `think: false` is sent as an explicit boolean and that `num_ctx` uses the provider-specific model setting before the shared model setting, then the provider-wide setting. An invalid boolean window limit fell back to the shared setting. The request retained `num_predict` independently.
- Automatic context profiles, model-advertised limit clamping, and context shifting remain pending. The current implementation forwards explicitly configured settings.
- `cargo test --offline` passed ten tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --offline`, and `git diff --check` passed.

### Ollama model context negotiation

- Simulated `/api/show` and `/api/chat` responses verified that an advertised 8,192-token context caps a configured 16,384-token window. Missing model metadata falls back to the configured window. Model lookup consumes the same explicit prompt deadline, and expiry before chat returns status 124.
- `cargo test --offline` passed eleven tests, including selection of the smallest positive advertised context length. Clippy, the offline build, and `git diff --check` passed. Automatic hardware profiles and live transport validation remain pending.

### Warm session-listing benchmark

- Run `cargo build --release --offline`, then `python3 scripts/bench-session-list.py --python PYTHON --reference REF_DIR --rust target/release/eirene`. The harness creates 10,000 synthetic logs, warms Python's SQLite index and filesystem caches, and verifies identical ordered rows on every sample. Timings include process launch and JSON serialization for both implementations.
- Linux x86_64, 21 alternating samples per implementation. Frozen Python source with Python 3.14.10 measured **151.3 ms median, 154.0 ms p95**. Rust release measured **34.6 ms median, 38.1 ms p95**, a **4.37× median speedup**. This establishes the source-reference comparison. The packaged Python and full performance acceptance gate remain pending.
- No Rust HTTP client crate was present in the local Cargo source cache. `cargo search ureq --limit 1` failed to resolve crates.io. The current transport was retained while independent verification continued.
- `cargo test --offline` passed eleven tests. Clippy and `git diff --check` passed.
- Started the frozen Linux x86_64 PyInstaller build from the extracted reference with `build.py --no-install --skip-tests --skip-smoke`. Build session `29395` was still running at the last poll. Skipping smoke here separates creation of the benchmark artifact from packaging acceptance.

### Local package and packaged startup reference

- Frozen Python `build.py --no-install --skip-tests --skip-smoke` completed on Linux x86_64. The 39.7 MB executable reported `eirene 0.2.0b4` through its bundled entry point.
- `python3 scripts/package-rust.py target/release/eirene --target Linux-amd64 --version 0.1.0 --output STAGING_DIR` produced a tarball with the executable at the path expected by the reference installer and a per-artifact SHA-256 file. `sha256sum -c` passed. The extracted binary passed `--version`, `--help`, and `--doctor` with a clean environment and isolated data directory.
- On the same Linux x86_64 host, 11 alternating warm runs of the packaged `--doctor --json` process measured **1,203.4 ms median / 1,244.0 ms p95** in Python and **1.6 ms median / 2.2 ms p95** in Rust. This is a diagnostic startup measurement. Time to first usable terminal frame still requires the Rust TUI.
- This validates one local archive. The other target binaries, release-wide `SHA256SUMS`, and installation, upgrade, and rollback acceptance remain pending.

### Release checksum and local installer transition

- `python3 scripts/package-rust.py --manifest --version 0.1.0 --output STAGING_DIR` rejected a fixture missing its Windows archive without creating a manifest. With all six synthetic archives and the frozen `install.sh` present, `sha256sum -c SHA256SUMS` verified all seven entries. This checks manifest structure and completeness checks, independently of foreign-target builds.
- Ran the frozen `install.sh` with `EIRENE_NO_PATH=1`, a temporary home and install directory, an explicit version, and a download shim serving local files. A bad checksum left the installed Python binary byte-identical. A valid Linux AMD64 Rust archive replaced it and passed the installer's executable checks. Reinstalling the frozen Python archive restored the original bytes and reported version `0.2.0b4`.
- This covers Linux AMD64 binary replacement, failed-install preservation, and reinstall-based rollback in isolation. Release transport, the other real target binaries, data compatibility across rollback, and Windows installer validation remain pending.
- Eleven Rust tests, Clippy, and the working-tree whitespace check passed.

### Compacted prompt continuation

- A simulated Ollama run using `target/debug/eirene -p TEXT --resume ID --model fixture --json` carried the active summary as conversation background. It dropped superseded pre-compaction text and unanswered tool-only prompts from the request. A second follow-up on the new Rust ID retained the summary and kept the latest prompt last.
- The Python source log stayed byte-for-byte unchanged. The new log retained the original transcript for `sessions show` and the compaction record for `sessions export --json`. Resume still sends a text conversation. Provider-specific tool and attachment replay remain pending.
- Eleven Rust tests, Clippy, the offline build, and `git diff --check` passed.

### Shared headless result envelope

- With a simulated Ollama response, `target/debug/eirene -p hello --model fixture --json` returned the reference headless result keys, plus Rust's existing `text` and `session_id` aliases. Compared the key set with `python -P -m eirene -p hello --json` from the frozen reference. The Rust success fixture also verified actual token counts, output, and saved session ID.
- `--stream-json` emitted start, text, and result on success. A missing resume ID returned an error and result in stream mode and a single failed report in JSON mode. The process and reported exit codes agreed. Parser errors still use stderr, and exact failure kinds and agent-generated events remain pending.
- Eleven Rust tests, Clippy, the offline build, and `git diff --check` passed.

### Persisted session usage

- Simulated two Ollama replies using different models. `target/debug/eirene sessions usage ID --json` aggregated 18 input and 6 output tokens and supplied two model rows. Frozen Python `Session.resume` reopened the same file and recovered output token count and completed turn count from Rust's `turn_status` record.
- A legacy record with only output tokens reported those tokens while leaving the input-count coverage at zero. Live provider validation, cost estimation, and interactive `/usage` remain pending.
- Eleven Rust tests, Clippy, the offline build, and `git diff --check` passed.

### Configured token cost estimates

- Simulated Ollama usage verified that `target/debug/eirene -p TEXT --model fixture --json` and `sessions usage ID --json` return estimates from sectioned `context.costs`. The cached-input fixture matched frozen Python's `Usage.estimated_cost` at USD 0.003750.
- Older output-only usage records still contribute to token totals. Incomplete token counts or invalid prices leave the estimate unavailable. Interactive `/usage` and provider-specific live cached-token telemetry remain pending.
- Eleven Rust tests, Clippy, the offline build, and `git diff --check` passed.

### Shared prompt turn lifecycle

- The CLI now delegates model selection, provider request setup, response accumulation, usage cost, and successful session persistence to the shared Rust turn module. The CLI owns stdin and output formatting. Failed provider turns leave saved sessions untouched and preserve partial response text for structured output.
- Simulated Ollama CLI regression covered a saved first turn with cost, a failed resumed JSON stream with partial text and an unchanged log, and a successful resumed stream with the same session ID and cumulative usage.
- Eleven Rust tests, Clippy, the offline build, and `git diff --check` passed. This extracts the current Ollama turn lifecycle for reuse. The multi-step agent loop, TUI, and Web UI remain pending.

### Unix terminal entry point

- Run `cargo build --offline` and `python3 scripts/check-rust-terminal.py target/debug/eirene`. A 100×32 PTY with a simulated provider verified launcher behavior, two interactive prompts, streamed answer display, reuse of conversation context, one session with two completed turns, and alternate-screen restoration on Ctrl+D.
- The Rust terminal uses the shared turn code, displays a transcript and composer, and accepts terminal resize and paste events. It is an initial implementation for Unix. Exact reference layout and styles, editor and command parity, cancellation, accessibility, and Windows terminal support remain pending.
- Eleven Rust tests, Clippy, and `git diff --check` passed.

### Terminal composer editing

- `python3 scripts/check-rust-terminal.py target/debug/eirene` now verifies cursor movement and Delete in the first draft, then a two-line bracketed paste in the second. It asserts that the corrected first draft and both pasted lines reached the provider and were saved.
- The composer tracks a cursor across logical lines and shows up to ten wrapped rows around it. Its current measurement uses Unicode scalar values. Grapheme navigation, terminal cell widths for wide characters, and the remaining Textual editor shortcuts are pending.
- Twelve Rust tests, Clippy, the offline build, and `git diff --check` passed.

### Interactive cancellation

- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified Escape while a simulated provider was stalled after its first chunk. The terminal showed the cancellation and accepted a follow-up. The resulting log contained the two completed turns, and the follow-up used the prior completed context.
- Escape and Ctrl+C cancel the active Unix terminal turn. Cancellation can stop the local Ollama transport during model lookup or chat, and the turn checks for cancellation before committing the session. Headless signal handling and live Ollama cancellation remain pending.
- Twelve Rust tests, Clippy, the offline build, and `git diff --check` passed.

### Headless SIGINT handling

- A simulated transport verified that SIGINT during chat or model metadata lookup killed and reaped the curl child. Both runs returned 130, emitted a structured `interrupted` result, and created no session. The streamed chat result retained partial output.
- An initial signal-iterator implementation stalled because this sandbox rejects socket `send()`. The implementation now registers an atomic signal flag and checks it from a cancellable worker, and the same checks passed.
- Twelve Rust tests, Clippy, the offline build, `python3 scripts/check-rust-terminal.py target/debug/eirene`, and `git diff --check` passed. Windows signal handling, signals during prompt input, and live provider validation remain pending.

### Terminal session picker

- `/sessions` and `/sessions search TEXT` open an interactive workspace-filtered picker. Arrows and Home/End select a session. Enter loads its transcript and context, and Escape returns to the current conversation.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` opened and dismissed the picker, found a fixture by message text, loaded its transcript, and verified that a follow-up was sent with the selected session's context and saved to its log.
- Twelve Rust tests, Clippy, the offline build, and `git diff --check` passed. Exact picker rendering, the Python command's import/export subcommands, and asynchronous search remain pending.

### Terminal model selection and usage

- `/model` opens an Ollama model picker after cancellable discovery. `/model NAME` changes the running terminal's model. The next completed turn records that model with the session. Updating the saved global model configuration remains pending.
- `/usage` shows saved input and output tokens, a per-model breakdown, and configured price estimates when available. The terminal and CLI use the same summary formatter. Python's usage dashboard layout and provider account quotas remain pending.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified model discovery, keyboard selection, a subsequent request using the selected model, and saved usage display. Twelve Rust tests, Clippy, the offline build, and `git diff --check` passed.

### Saved terminal model selection

- Both terminal `/model` selection paths now update the effective local Ollama provider and default model in `config.json`. Rust writes serialize through a lock and stage a mode-0600 replacement. An invalid config or a changed snapshot fails before the staged file replaces the original.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified that selecting a model updated a fixture's flat model override and sectioned provider model, preserved an unrelated theme and a synthetic credential, and kept the file private. Subsequent inference used the selected model.
- Twelve Rust tests, Clippy, the offline build, and `git diff --check` passed. Other writable config commands, keyring storage, and cross-runtime writer coordination remain pending.

### Terminal palette and welcome panel

- The Rust TUI reads the existing Python theme preference and uses the frozen foreground, background, accent, frame, and detail colors for its current widgets. The default theme uses terminal colors, and `NO_COLOR` disables explicit palette colors.
- The 100×32 terminal now places the title and two-column workspace panel in the same rows as the captured Python welcome frame. The PTY test verified Dracula background and accent escape sequences, the welcome panel divider, and the existing interactive workflows.
- Twelve Rust tests, Clippy, the offline build, `python3 scripts/check-rust-terminal.py target/debug/eirene`, and `git diff --check` passed. Exact terminal cells, theme switching, user-block styling, and remaining visual fixtures are still pending.

### Incremental terminal painting

- The terminal renderer now compares successive frames and clears and repaints only changed rows. Removed rows are cleared. Resize or background changes trigger a full repaint.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` measured 2,053 bytes for the first 100×32 PTY frame and 61 bytes for a single-character edit. The edit sent neither a whole-screen clear nor the unchanged status line. The PTY flow also passed streaming, resume, cancellation, model selection, and usage checks.
- `cargo test --offline` passed thirteen tests, including row removal and resize repaint coverage. Clippy, the offline build, and `git diff --check` passed. This measures terminal traffic. It does not establish the Python-relative p95 latency gate.

### Packaged terminal latency benchmark

- `python3 scripts/bench-terminal.py --python PYTHON_BUNDLE --rust target/release/eirene --runs 11` launches each terminal in a 100×32 PTY with the same offline, trusted-workspace settings. It waits for the composer and manual-mode line, sends a four-character draft, waits for that text to appear, then verifies a clean Ctrl+D exit. Binaries alternate order and the initial run is discarded.
- The Rust release binary was also archived with `scripts/package-rust.py`. Its checksum verified, and the extracted executable was byte-identical to the benchmarked binary. Thirteen tests, Clippy, release PTY regression, and whitespace checks passed.
- On Linux x86_64, 11 samples per executable measured first-frame median/p95 of **3,244.70 / 3,265.43 ms** for packaged Python and **2.64 / 3.59 ms** for Rust. Draft edit latency was **24.89 / 37.43 ms** in Python and **0.20 / 0.44 ms** in Rust.
- This measures current packaged startup and draft display, including each implementation's startup behavior. Rust still lacks parts of Python's startup and UI, so final parity-build performance, streamed chunk latency, and peak memory remain open.

### Terminal workspace trust

- The Unix TUI now reads the Python trust list and prompts on first open for a canonical workspace path. Accepting writes that exact path through the shared atomic config update. Declining exits with terminal restoration and leaves the config and sessions untouched.
- `python3 scripts/check-rust-terminal.py target/release/eirene` verified both accept and decline in separate isolated homes, checked the saved trust entry, and ran the established conversation checks after acceptance.
- `python3 scripts/bench-terminal.py --python PYTHON_BUNDLE --rust target/release/eirene --runs 1` confirmed that a trusted workspace bypasses the prompt. This single-run smoke check does not replace the 11-sample benchmark.
- Thirteen Rust tests, Clippy, the offline release build, and `git diff --check` passed. Exact trust-dialog styling and workspace tool enforcement remain pending.

### Terminal theme switching

- `/theme` opens a picker with the frozen Python theme names. Moving the selection previews it, Escape restores the saved theme, and Enter persists the selection. `/theme NAME` accepts the reference's normalized names and unambiguous prefixes.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified that previewing Nord left Dracula saved, Escape restored Dracula, a direct command saved Tokyo Night, and selecting Solarized Dark in the picker saved and displayed it. The same run verified the earlier session and model workflows.
- Thirteen Rust tests, Clippy, the offline build, and `git diff --check` passed. Exact theme-picker visuals and propagation to the Web UI remain pending.

### Interactive session interchange

- `/sessions export ID PATH` writes JSON for a `.json` path and Markdown otherwise. `/sessions import PATH` imports an export into a new session associated with the current workspace. Both reuse the CLI's interchange code and accept quoted file paths.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified JSON export to a new nested directory, import into a new workspace session, and rejection of an export through a symlink pointing outside the workspace. The same run verified the established terminal workflows.
- Thirteen Rust tests, Clippy, the offline build, and `git diff --check` passed. Full Python shell-style argument parsing and asynchronous interchange remain pending.

### Terminal side questions

- `/btw QUESTION` opens a side-question view and streams an Ollama answer using the current saved conversation as context. Escape closes the view and cancels a running request. The question and answer stay out of the saved conversation and its usage totals.
- The PTY fixture verified that the provider received the preceding completed turn as context, the side answer appeared, Escape restored the normal terminal, and the active session log was byte-identical afterward.
- Thirteen Rust tests, Clippy, the offline build, `python3 scripts/check-rust-terminal.py target/debug/eirene`, and `git diff --check` passed. The Python popup's exact layout, concurrent side questions, and Web UI mirroring remain pending.

### Manual terminal compaction

- `/compact` asks Ollama for a bounded summary, retains the last completed text exchange, and atomically appends a Python-compatible compact record. The new active context is used for later prompts while the original transcript remains in the log.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified that an empty summary left the log byte-identical, a successful request appended a compaction record, and the next request used the summary and recent exchange while omitting superseded text.
- Thirteen Rust tests, Clippy, the offline build, and `git diff --check` passed. Automatic compaction, execution evidence and artifact retention, and context-budget-driven tail selection remain pending.

### Local llama.cpp provider

- A simulated llama.cpp server verified `--list-models llama.cpp --json`, the configured `/v1/models` and `/v1/chat/completions` endpoints, the OpenAI-compatible SSE reply and token usage, and provider-preserving resume in `--stream-json`. `OLLAMA_HOST` did not affect llama.cpp requests.
- The terminal model picker and headless discovery route through the selected provider. The existing Ollama terminal regression passed. The llama.cpp adapter currently covers unauthenticated text requests. Server capability probing, authenticated endpoints, live socket validation, and provider tool calls remain pending.
- Fourteen Rust tests, including the llama.cpp SSE fixture, Clippy, the offline build, and `git diff --check` passed.

### Local provider authentication

- Ollama and llama.cpp now read the Python-compatible provider API-key environment override or the saved file credential. Curl reads the Bearer header and optional JSON body through stdin. The key is omitted from curl arguments and the selected credential variables are removed from its environment. Curl diagnostics are suppressed for credential-bearing transfers, and reflected tokens in structured provider errors are redacted.
- Simulated llama.cpp discovery and chat verified environment-over-file precedence, quote and newline preservation in prompts, rejection of control characters in credentials, and absence of the test key in argv, child environment, normal CLI output, and session logs. An HTTP 401 fixture verified redaction. The terminal PTY fixture verified a saved Ollama key on discovery and chat. A local curl parser check with a synthetic key confirmed that stdin config produced the intended header and POST body.
- Fourteen Rust tests, Clippy, the offline build, and `git diff --check` passed. Keyring-backed secrets still require an environment override, and live authenticated server validation remains pending.

### OpenAI-compatible provider expansion

- Simulated CLI calls verified discovery and streamed turns for `chatgpt` and `custom-openai`, including provider aliases, saved-provider resume, and usage reporting. The OpenAI request used `max_completion_tokens` and requested usage. The custom endpoint used `max_tokens` and its configured base URL. OpenAI without an API key failed before transport.
- The adapter currently covers text chat and model discovery. Custom endpoints may use an optional credential. Provider-native tool calls, model capability and fast-tier handling, and live endpoint verification remain pending.
- Fourteen Rust tests, Clippy, the offline build, the Ollama PTY regression, and `git diff --check` passed.

### Anthropic-compatible providers

- Simulated discovery and streamed prompts passed for `anthropic` and `custom-anthropic`. The fixture verified provider-specific authentication and API version, the `/v1/messages` payload, a separate system field on resume, and session-provider retention.
- The event regression verified text deltas, omission of thinking from output, completion on `message_stop`, and input accounting that includes cache reads and writes. A two-turn CLI fixture verified stored cached counts and the configured cached-input price. OpenAI-compatible streams also pick up cached counts when supplied in usage.
- Fifteen Rust tests, Clippy, the offline build, the Ollama terminal PTY regression, and `git diff --check` passed. Anthropic tool use, model paging and capability parity, and live endpoint validation remain pending.

### Additional compatible providers

- Added Ollama Cloud, DeepSeek, Kimi, and Perplexity to the Rust provider registry. Simulated authenticated discovery and chat covered each endpoint, text streaming, and usage. Ollama Cloud ignores the local `OLLAMA_HOST` override. The Perplexity fixture verified the frozen model catalog fallback on HTTP 404.
- The DeepSeek fixture verified a saved per-model reasoning effort and rejection of a stream with no finish reason. That failed turn created no session. Live capability validation, tool calling, and provider-specific account features remain pending.
- Fifteen Rust tests, Clippy, the offline build, the Ollama PTY regression, and `git diff --check` passed.

### Gemini provider

- Simulated `--list-models gemini --json` verified paged discovery, filtering of embedding-only models, deduplication, repeated-token termination, and URL encoding of the next-page token.
- Simulated Gemini prompts verified API-key transport, `streamGenerateContent?alt=sse`, text-only output excluding thinking parts, the finish reason, and cached token usage. A resumed call reused Gemini and sent the expected user/model roles and separate system instruction.
- Fifteen Rust tests, Clippy, the offline build, the Ollama terminal PTY regression, and `git diff --check` passed. Gemini catalog fallback, signed parts, multimodal inputs, tool calling, and live provider validation remain pending.

### xAI Responses provider

- Simulated `--list-models xai --json` verified the language-model endpoint, alias inclusion, frozen preferred ordering, and exclusion of an image-only model. Auth used the Python-compatible `XAI_API_KEY` fallback, with the credential kept out of transport arguments.
- The prompt fixture verified the Responses input shape, separate resume instructions, `store: false`, streamed text, ignored reasoning, cached usage, and successful completion when the output token limit was reached. A separate failed event returned an error, redacted a reflected key, and created no session.
- Fifteen Rust tests, Clippy, the offline build, the Ollama terminal PTY regression, and `git diff --check` passed. Native compaction, encrypted reasoning replay, hosted tools, and live xAI validation remain pending.

### Terminal provider switching

- `/connect` opens a provider picker. `/connect PROVIDER` opens that provider's model catalog. Choosing a model saves the selection and routes the next turn to that provider. Escape leaves the saved connection intact.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` passed. The fixture exercised picker discovery, cancelling a switch, saving a custom OpenAI-compatible provider, streaming the next turn through it, and switching back to the previously selected Ollama model.
- `cargo build --offline`, `cargo test --offline` (15 tests), `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed. Interactive credential entry and account sign-in remain pending.

### Terminal API-key entry

- `/connect PROVIDER` prompts for a masked key when a supported provider requires one and lacks a usable credential. Model discovery uses the entered key. Choosing a model commits the key and connection together through the private config writer. Cancelling the model picker discards the draft.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified masked paste, typed input, authenticated model discovery with the key absent from transport arguments, discard on cancellation, and persistence after confirmation with config mode 0600.
- `cargo test --offline` (15 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed. Key replacement and removal, keyring integration, custom endpoint setup, and account sign-in remain open.

### Custom endpoint setup

- `/connect custom-openai` and `/connect custom-anthropic` can collect a missing base URL and optional masked key. The `!` suffix starts setup again. The endpoint, key, and selected model are committed together after discovery and selection.
- The terminal input accepts HTTP and HTTPS base URLs and rejects embedded credentials, queries, and fragments. The frozen Python validator accepts a broader range of URL forms.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` passed with an initially unconfigured custom OpenAI-compatible provider. The fixture verified invalid URL feedback, trailing-slash normalization, authenticated discovery, cancellation before saving, persistence after selection, reconfiguration cancellation, and a streamed chat through the saved endpoint.
- `cargo test --offline` (15 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed. Live endpoint verification, the saved-key action picker, keyring integration, and account sign-in remain open.

### Saved connection actions

- `/connect PROVIDER` offers reuse, replacement, and removal for file-backed saved keys. Replacement uses the existing draft flow. Forget removes the saved provider entry and clears the saved provider and model when they were active. An active forgotten connection falls back to local Ollama in the running terminal.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` passed with reuse of a saved Ollama key, replacement of a saved OpenAI key after discovery, removal of an inactive key while preserving the active connection, and removal of an active custom connection.
- `cargo test --offline` (15 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed. Environment-only credentials, keyring credentials, and account sign-in remain outside the saved-key picker.

### Local thinking mode

- `/think` toggles the local provider's saved mode. `/think think` and `/think nothink` set it explicitly, and the Python reference's aliases are accepted. The next request uses the new setting. A resumed session uses its saved provider unless the terminal has a provider override.
- Ollama sends a boolean `think` field that defaults to true. llama.cpp sends `reasoning_effort: "none"` when thinking is disabled. Rust permits the command against its default local Ollama connection before explicit setup, while Python requires a selected provider.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` passed with an Ollama toggle, an uppercase alias, persisted config, remote-provider rejection, and a simulated llama.cpp request using the saved disabled mode. `cargo test --offline` (15 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed.

### Terminal conversation clearing

- `/clear` removes the current session log under its Rust session lock and clears the terminal transcript while retaining the selected connection and model. During a turn, the terminal offers to keep working or stop and clear. The stop path waits up to ten seconds for cancellation before leaving the session intact. Model requests retain their existing timeout settings.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` passed. It verified both confirmation choices, log removal, preservation of other logs, a fresh request with no earlier conversation history, and idle clearing.
- `cargo test --offline` (15 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed. Rust gives the next conversation a fresh ID. Python reuses the cleared session ID. Browser mirroring and cleanup of Python-only plan state remain open.

### Cleared session identity

- The terminal now retains the cleared session ID, matching the Python reference. The log stays absent until the next completed turn. Rust takes the session lock when recreating the log and checks for an existing destination before publishing it.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified that a cleared fixture session reuses its original filename and metadata ID, sends only the new prompt, and can be cleared again without leaving a log. `cargo test --offline` (15 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed.

### Terminal session plans

- `/plan` displays the current session's Python-format plan with its objective, step statuses, verification text, and notes. `/plan clear` prompts before deletion. Terminal `/clear` also removes the current plan.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` independently generated a Python-format plan filename and verified rendering, declined and confirmed removal, conversation preservation during plan-only clearing, and plan removal when clearing the conversation.
- `cargo test --offline` (15 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed. Lookup currently uses the local `openssl` executable for the Python-compatible hash when the plans directory exists. Agent-driven plan updates, browser rendering, and package verification for that dependency are pending.

### Workspace memory

- The Unix terminal can list, add, edit, delete, and confirm clearing workspace notes in the frozen Python JSON format. Edits preserve note IDs and use the private atomic storage writer. Clearing conversations preserves workspace notes.
- Unix prompts include the latest notes within the Python character budget, as background without permissions. The notes are added to the outbound system message and excluded from the saved turn transcript.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` exercised a Python-format fixture, all edit actions, decline and confirmation, monotonic IDs, private file permissions, and memory delivery after a conversation clear. `cargo test --offline` (15 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed.
- Matching Python's full Unicode case-folding, Windows support, and the agent's remember tool remain open. Unix storage uses the local openssl and date executables.

### Plan and memory subprocess removal

- Workspace records now derive Python-compatible filenames in process. Rust uses the Unix local-time API for note dates. The earlier openssl and date executable requirements are gone.
- `cargo test --offline` passed 16 tests, including SHA-256 vectors covering single-block, padding-boundary, and multi-block inputs. `python3 scripts/check-rust-terminal.py target/debug/eirene` verified independently generated Python filenames and matching local dates. `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed on Linux. Cross-platform package checks and latency measurements remain open.

### OmniRoute text provider

- Added `omniroute` to the Rust provider registry and `/connect`. Setup offers the frozen default gateway URL and an optional key. Live catalog discovery accepts the gateway's model list formats and adds `auto/coding` and `auto` ahead of sorted, deduplicated IDs. Loopback gateway requests bypass environment proxies.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified default endpoint setup, anonymous discovery, virtual model selection, and simulated streamed chat without a default request deadline.
- `cargo test --offline` (16 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed. Rust exposes the provider directly, while Python gates it on plugin discovery. Live gateway and plugin lifecycle verification remain open.

### Terminal picker filtering

- Terminal pickers now filter labels and IDs case-insensitively as the user types or pastes. Backspace widens the results, an empty result cannot be selected, and arrow navigation wraps. Model choices show the current or preferred model.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified the current-model marker, no-match feedback, ignored Enter on empty results, Backspace recovery, and selecting a model through an uppercase pasted filter. Existing theme preview and cancellation checks still passed.
- `cargo test --offline` (16 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed. Mouse controls, tabbed pickers, and exact visual comparison remain open.

### Terminal picker navigation and highlighting

- Picker mouse-wheel events now use the same wrapping selection as the arrow keys. Mouse reporting is enabled while a picker is open and disabled when it closes. The selected row uses reverse video, and the picker follows Python's centered window of up to ten choices.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified the ten-row provider window, reverse-video highlight, SGR mouse-wheel movement in both directions, and mouse reporting release after selection. `cargo test --offline` (16 tests), `cargo build --offline`, `cargo clippy --offline --all-targets -- -D warnings`, and `git diff --check` passed. Tabbed pickers and exact terminal-cell comparisons remain open.

### Terminal display cell widths

- The Unix composer, transcript wrapping, row clipping, banner divider, and picker highlight use display cells for wide and combining characters. The renderer selects a thread-local UTF-8 locale for POSIX width calculations and retains an ASCII fast path.
- `cargo test --offline` passed 17 tests, including wrapping wide characters with a combining mark. The PTY check verified cursor placement and backspace for a two-cell character. The initial frame still emitted 2,031 bytes and the ASCII edit 61 bytes. Offline build, Clippy with warnings denied, and `git diff --check` passed.
- Joined emoji sequences and differences between platform width tables and Python's Rich tables still need exact cell verification.

### Terminal command and keyboard reference

- `/help` now opens a scrollable command reference grouped by topic. `/keybindings` opens the shortcut reference and `/pwd` reports the active workspace.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified help content, scrolling to the final keys, dismissal, the shortcuts popup, and the returned workspace path. `cargo test --offline` (17 tests), offline build, Clippy with warnings denied, and `git diff --check` passed.
- Help lists implemented commands and shortcuts. The Python slash-command completion menu and exact help styling are still pending.

### Slash-command completion

- Typing a slash-command prefix shows up to eight sorted matches from the Rust help inventory. Arrow keys move the highlighted row, Tab fills the selected command, and Enter runs it when it can run without arguments. Escape dismisses the menu without changing the draft.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified alphabetical matches, arrow navigation, Escape and draft editing, Tab completion without execution, and Enter executing the selected partial command. The ASCII edit remained at 61 PTY bytes. `cargo test --offline` (17 tests), offline build, Clippy with warnings denied, and `git diff --check` passed.
- Exact border and placement parity, argument-specific suggestions, and completion of commands outside the current Rust inventory remain open.

### Queued terminal follow-ups

- Plain prompts submitted during generation queue in order. The status line shows the queue count, and each follow-up starts after the previous answer is saved so it can use the updated history. Cancelling or failing the active turn discards queued prompts. The streaming response keeps its own transcript row even when a confirmation adds a notice.
- Corrected cleared-session reuse so the first successful turn restores ordinary resume behavior for subsequent turns.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` held a stream open while two follow-ups were submitted, then verified both requests and saved records in order on the original session ID. It also verified a queued prompt is discarded by Stop and clear. `cargo test --offline` (17 tests), offline build, Clippy with warnings denied, and `git diff --check` passed.
- Rust currently drains at completed text turns. Python's tool execution boundaries and inline display of queued messages remain pending.

### Composer input recall

- Up and Down recall submitted prompts and commands at the composer line boundaries. Down past the newest entry restores the draft that was present when recall began. Resuming or switching a session seeds recall from its saved user messages. Masked connection input stays outside composer history.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified recall of a switched session's prompt, restoration of the draft, and continued slash-menu navigation. `cargo test --offline` (17 tests), offline build, Clippy with warnings denied, and `git diff --check` passed.
- Rust uses explicit newline boundaries for vertical cursor movement. Python also navigates soft-wrapped input rows before recalling history.

### Soft-wrapped composer navigation

- Up and Down now use the same display-cell positions as the composer renderer. The cursor moves to the adjacent visual row at or before its current column, with history recall reserved for the first and last visual rows.
- `cargo test --offline` passed 18 tests, including movement inside a soft-wrapped draft before history recall and subsequent draft restoration. Offline build, Clippy with warnings denied, terminal PTY regressions, and `git diff --check` passed. The terminal fixture still emitted 61 bytes for an ASCII single-character edit.

### Terminal transcript paging

- Page Up and Page Down scroll by a viewport with two rows of overlap. Ctrl+E jumps back to the live transcript. A paged view keeps its snapshot when the active answer gains text, and starting a prompt or switching sessions resets the view.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified paging back, paging forward, and Ctrl+E returning to the latest transcript and status. `cargo test --offline` (18 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Mouse transcript scrolling and Python's pinned prompt navigation remain open.

### Transcript mouse navigation

- The mouse wheel scrolls overflowing transcripts in three-row increments. A left click on the jump-to-bottom status row restores the live view. Mouse reporting is active for overflowing transcripts and pickers and is disabled for other views.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified both wheel directions, the jump click, reporting changes when opening and closing Help, and continued keyboard and picker navigation. `cargo test --offline` (18 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Pinned prompt navigation and exact control placement remain open.

### Pinned prompt navigation

- When the scrolled transcript starts below its owning prompt, Rust pins a one-line preview at the top of the transcript. Clicking it puts the actual prompt at the top and removes the duplicate preview.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified pinning while reading a long answer, clicking through to the original prompt and start of its answer, and returning to live output. `cargo test --offline` (18 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Exact terminal-cell and color comparisons remain open.

### Live transcript wrapping cost

- Live redraws now wrap only the newest answer rows needed for the viewport and overflow detection. Printable ASCII can copy the visible chunks directly. Paging retains full wrapping for prompt anchors.
- A standalone optimized Rust microbenchmark of the two wrapping functions used 101 samples on a synthetic 10,000-line ASCII answer at 98 columns. Median full wrapping was 2.939 ms and wrapping the newest 25 rows was 0.878 µs. This measures the wrapping functions in isolation. End-to-end streaming latency remains open.
- `cargo test --offline` (19 tests) verified that the bounded wrapper matches full wrapping for ASCII, multiline, Unicode, and control input. Offline build, Clippy with warnings denied, terminal PTY regressions, and `git diff --check` passed.

### Streamed terminal benchmark harness

- `python3 scripts/bench-terminal.py --python PYTHON_BUNDLE --rust target/release/eirene --runs 21 --stream` adds a shared local Ollama HTTP fixture. It releases each distinct chunk after the previous one is visible and reports median and p95 time from the fixture write to the matching PTY output. Its ordinary startup and draft measurements remain available without the flag.
- The packaged Python and current Rust release completed a one-sample startup/draft smoke run. Python measured 3,236.78 ms for startup and 24.59 ms for editing. Rust measured 2.98 ms and 0.36 ms. One sample does not establish a distribution.
- The streaming invocation stopped before launch because socket creation returned `EPERM`. A runner permitting loopback TCP is required to validate the fixture end to end and measure streaming. Python syntax compilation, the Rust offline release build, release PTY regressions, 19 Rust tests, and `git diff --check` passed.

### Packaged terminal peak RSS

- The terminal benchmark now collects peak RSS with `wait4` and reports median and p95 in MiB. The measurement is the OS high-water mark for the waited process, which can reflect pre-exec memory and waited descendants. It is not a simultaneous process-tree sum.
- `cargo build --release --offline`, Linux AMD64 packaging using `scripts/package-rust.py`, archive extraction and byte comparison, and the extracted binary's PTY regression passed. The comparison used the frozen PyInstaller build and `python3 scripts/bench-terminal.py --python PYTHON_BUNDLE --rust EXTRACTED_RUST --runs 11`.
- On Linux x86_64, Python peak RSS was **120.13 / 120.48 MiB** median/p95 and Rust was **17.00 / 17.20 MiB**, an **85.8%** median reduction for this startup-and-draft workload. Startup median/p95 was **3,240.20 / 3,252.96 ms** for Python and **2.90 / 3.98 ms** for Rust. Draft-edit median/p95 was **24.68 / 38.71 ms** for Python and **0.15 / 0.32 ms** for Rust.
- Python syntax compilation, 19 Rust tests, Clippy with warnings denied, and `git diff --check` passed. Streaming memory, final parity-build performance, and other platforms remain open.

### Direct saved-session lookup

- Session IDs now resolve directly to regular files in the sessions directory. Nested paths and symlinks are rejected. Direct lookup uses the filesystem's case behavior. This changes single-session lookup, while the separate listing benchmark still measures enumeration.
- A Linux release CLI microbenchmark with 10,001 files compared 31 warm runs against the prior extracted Rust package. Median `sessions show ID --json` fell from 0.831 to 0.696 ms for a saved record and from 2.440 to 0.732 ms for a missing ID.
- `cargo test --offline` (20 tests), release build, Clippy with warnings denied, release terminal PTY checks, and `git diff --check` passed.

### Session-list summary parsing

- Listing and latest-session lookup now deserialize only summary fields. Unusual legacy records fall back to the full JSON decoder, and transcript and search callers continue to receive complete records. The summary still reads every line to account for later metadata and renames.
- On Linux, 11 paired warm release runs of `sessions --json` over 10,000 synthetic logs with long assistant payloads produced byte-identical output. Median dropped from 60.94 ms in the previous Rust build to 43.35 ms with summary parsing. This is a Rust-to-Rust measurement.
- `cargo test --offline` passed 21 tests, including legacy summary parity. Release build, Clippy with warnings denied, release terminal PTY checks, and `git diff --check` passed.

### Frozen-reference listing rerun

- Verified that all 428 extracted `eirene/` source and asset files matched `python-reference` at `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`.
- `cargo build --release --offline` and `python3 scripts/bench-session-list.py --python python3 --reference REF_DIR --rust target/release/eirene --runs 21` passed. With 10,000 saved logs and Python's SQLite index warmed, ordered outputs matched on every run. Python median/p95 was **159.5 / 167.1 ms**, and Rust was **29.6 / 33.8 ms**, a **5.39×** median speedup against the frozen source entry point.
- The packaged Python `ls` lists running sessions. Its saved-session picker calls a workspace-scoped query limited to 50 results, so neither packaged entry point exposes this 10,000-row workload. The packaged full listing comparison and combined performance gate remain open.
- `cargo test --offline` (21 tests), Clippy with warnings denied, and `git diff --check` passed.

### Startup saved-session picker

- `eirene --resume` opens a filterable picker of up to 50 saved sessions in the selected workspace. Escape exits the startup picker. When output is redirected, the command lists the same workspace records and exits. Prompt mode still requires an ID with `--resume`.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified filtering and loading a saved transcript, cancellation, and the redirected list. `cargo test --offline` (21 tests), offline build, Clippy with warnings denied, and `git diff --check` passed.
- The redirected Rust list currently omits the timestamp displayed by Python. Exact picker styling and a packaged picker performance comparison remain open.

### Redirected startup session listing

- On Unix, redirected `eirene --resume -C WORKSPACE` now shows local modification timestamps using the same minute format as Python. Rust reuses timestamps collected during enumeration, and serialized session JSON remains unchanged.
- Eleven alternating warm runs on Linux with 10,000 workspace logs and distinct modification times produced byte-identical 50-row output from the frozen Python package and Rust release. Median wall time was **420.71 ms** for Python and **11.04 ms** for Rust. This measures the user-facing redirected picker path, which returns up to 50 sessions.
- `cargo test --offline` (21 tests), release build, Clippy with warnings denied, release PTY checks including an independent timestamp comparison, and `git diff --check` passed. Windows timestamps and interactive picker styling remain open.

### Interactive continuation

- `eirene --continue [-C WORKSPACE]` loads the newest saved session in the selected workspace without opening the picker. With no saved session it prints the Python-compatible notice and exits successfully.
- The frozen Python reference resolves shortened IDs for running background sessions only. Background attachment and its prefix lookup remain pending.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified interactive continuation chooses the newest matching log even when a newer log belongs to another workspace. It also verified the empty-workspace exit. `cargo test --offline` (21 tests), offline build, Clippy with warnings denied, and `git diff --check` passed.

### Resumed terminal connection display

- Startup and the in-terminal session picker now resolve the provider and model before the next prompt. A Rust-created session's saved connection is used when no explicit override applies. Older Python logs still use the current configuration when the port creates a continuation. Session JSON output remains unchanged.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified that picker resume and interactive `--continue` show the saved Ollama model before prompt submission even when another model is configured globally. `cargo test --offline` (21 tests), offline build, Clippy with warnings denied, and `git diff --check` passed.

### Python session continuation events

- The frozen Python resume flow keeps its current provider configuration. Rust also uses the current connection for a Python log. Rust creates a new continuation ID and preserves valid event records, including tool state and provider events, while leaving the source log intact.
- `cargo test --offline` passed 22 tests, including comparison of copied Python events. `python3 scripts/check-rust-terminal.py target/debug/eirene` verified a headless Python-log resume, outgoing replay of the previous question and answer, source-byte preservation, and retained event data in the continuation. Offline build, Clippy with warnings denied, and `git diff --check` passed. Executing or rendering those legacy tool events remains open.

### Saved tool result display

- Resumed terminal transcripts show compact completion and failure rows for saved tool results and finished provider-tool events, in their original order. The preview uses the first nonempty output line. CLI transcript JSON and model replay remain text-message compatible.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified display of successful and failed events in a Python-created session, their order between the prompt and answer, and preservation of the full events in a headless continuation. `cargo test --offline` (22 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Expandable cards and live tool execution remain open.

### Expand saved tool output

- Clicking a saved tool result opens its full output in a scrollable terminal popup. Closing it restores the transcript view. The terminal enables mouse reporting for visible tool rows even when the transcript fits on screen.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified that the collapsed preview omits later output lines, a click reveals them, and Escape returns to the resumed transcript. `cargo test --offline` (22 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Python's inline card styling and live tool output remain open.

### Compacted session record repair

- JSON export and prompt replay now repair malformed compacted message fields, including missing roles, non-string content, invalid tool arguments and durations, and non-object attachments.
- A fixture passed a direct comparison of Rust `sessions export fixture --json` message objects with frozen Python `eirene.core.session.replay`. `cargo test --offline` (23 tests), offline build, Clippy with warnings denied, terminal PTY regressions, and `git diff --check` passed. The comparison covers the malformed compaction fixture. Broader interchange remains open.

### Ordinary session record repair

- Ordinary user, assistant, tool-result, and state records now use the stored-message repair rules. Exports omit empty attachment and call lists, normalize damaged fields, and retain xAI compaction metadata when its saved shape matches Python's.
- A direct comparison using `python3 -P` and the verified frozen reference module location matched all five exported fixture messages, including tool duration, tool call arguments, state text, and stored compaction metadata. `cargo test --offline` (23 tests), offline build, Clippy with warnings denied, terminal PTY regressions, and `git diff --check` passed. Live provider-native compaction and full interchange remain open.

### Import message normalization

- Session import now uses the same message normalization as export and replay. Imported user state, tool calls, and artifact IDs survive a round trip. Provider and model fields outside the Python export format are discarded so a newly imported conversation uses the local connection.
- `cargo test --offline` passed 24 tests, including malformed tool arguments, user-state preservation, artifact ID retention, and local provider selection. Offline build, Clippy with warnings denied, terminal import/export PTY checks, and `git diff --check` passed. Rust retains tool artifact IDs across import, while the frozen Python importer drops them.

### Imported session titles

- Session import applies the frozen Python title rules, including removing thinking blocks, normalizing labels and punctuation, capitalizing the title, and truncating on character boundaries.
- Three CLI import/export fixtures matched the verified frozen Python `clean_title` output under `python3 -P`. `cargo test --offline` (25 tests), offline build, Clippy with warnings denied, terminal regressions, and `git diff --check` passed. Automatic title generation remains separate.

### Prompt-derived session titles

- Session listing derives titles from the first prompt when metadata has no title. The fallback skips folded paste labels and introductory phrases and applies Python's six-word and 60-character rules.
- Five CLI listing fixtures matched frozen Python `name_from` under `python3 -P`. `cargo test --offline` (26 tests), offline build, Clippy with warnings denied, terminal regressions, and `git diff --check` passed. Model-generated renaming remains open.

### Markdown export title parity

- An untitled compacted session derives its export title from the first replayed user message. Empty exports use the Python heading. Markdown omits truthy internal context records and continues to strip terminal controls from streamed CLI output.
- Frozen Python `export_session` and Rust `sessions export` produced byte-identical Markdown for an empty session and an untitled compacted session containing a tool result and an internal message. `cargo test --offline` (26 tests), offline build, Clippy with warnings denied, terminal regressions, and `git diff --check` passed.

### Saved turn numbering

- New turn-status records continue the prior saved turn count. Logs without status records fall back to counting user prompts, excluding compaction summaries and recognizable saved shell records. Listing still counts user records, as Python's session index does.
- The Python-log continuation fixture verified that a saved count of eight followed by a cancelled prompt yields count nine on the next completed turn. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, terminal regressions, and `git diff --check` passed.

### Restored turn completion note

- Resumed terminals display the latest saved turn's elapsed time and output tokens. A later user prompt without a status clears the older completion note, as in Python. Starting a new prompt or clearing the session also clears the note.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified a saved token count in startup resume and suppression of a stale status after an unmatched Python prompt. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Live completion notes, Python's clock label, and exact status styling remain open.

### Live turn completion note

- A successful terminal turn shows its elapsed time and output token count as soon as the turn is saved. Live and restored notes share a formatter and use the same saved duration.
- The terminal PTY fixture verified the completion note immediately after the first answer and again on resume. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Python's seeded completion verb, clock label, and exact styling remain open.

### Completion clock label

- Live and resumed completion notes now show a local 12-hour finish time, prefixed by the month and day for older turns. The live note uses the same timestamp that is written to the session log.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified same-day time formatting and an older completion date independently from the saved timestamp. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. The seeded completion verb and exact styling remain open.

### Cancelled terminal turn status

- Escape cancellation of a running prompt now displays Python's `stopped` notice and status. Provider errors still report their own diagnostics. Cancelled Rust turns remain ephemeral, and queued follow-ups are discarded.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified the notice, stopped status, successful next turn, and existing queue cancellation behavior. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Python's persistence of interrupted transcript records remains open.

### Session usage summary

- Terminal and CLI usage summaries now display total tokens and the cached share of input. Missing output counts are reported, and an empty session no longer shows an estimated cost of zero.
- The terminal fixture verified live totals and the CLI fixture checked 177 total tokens with 25 cached input tokens (25%). `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, terminal regressions, and `git diff --check` passed. Python's dashboard styling, account quotas, and context estimates remain open.

### Usage context estimate

- Terminal `/usage` and text `sessions usage` now estimate the context from replayed messages, respecting compaction and known attachment and provider metadata. Plain text uses Python's character heuristic. Structured values use compact JSON in Rust, so their estimates can differ from Python's string representation. The JSON usage schema remains unchanged.
- The terminal PTY fixture verified a 14-token estimate for its replayed text conversation. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Provider-specific context limits and dashboard styling remain open.

### Terminal usage popup

- `/usage` opens a scrollable popup for saved sessions, following the Python interaction. The Rust popup also shows the configured local Ollama context limit when available, alongside its context estimate.
- `python3 scripts/check-rust-terminal.py target/debug/eirene` verified session totals, the estimated context, the configured 4,096-token limit, and dismissal back to the chat. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. The limit shown is the configured value, and live provider limits, account data, and exact styling remain open.

### OpenAI-compatible catalog shapes

- OpenAI-compatible model discovery now accepts model strings and objects with `id` or `name` in a `data` or `models` list. It sorts and deduplicates the results. OmniRoute shares the parser and keeps its two virtual routes at the top.
- The terminal regression verified that custom OpenAI setup discovers a single model from a duplicated alternate-format catalog and can stream through the selected model. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Live gateway coverage remains open.

### Anthropic model catalog pagination

- Anthropic and custom Anthropic discovery follow `last_id` while `has_more` is true, encode the cursor, stop on repeated cursors, and return unique IDs in the frozen reference's descending order.
- The CLI fixture in `scripts/check-rust-terminal.py` verified two authenticated pages, the Anthropic version header, cursor encoding, deduplication, and repeated-cursor termination. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, terminal regressions, and `git diff --check` passed. Python's static fallback on discovery failure and cached model capability data remain open.

### Anthropic bundled catalog fallback

- The built-in Anthropic adapter now uses the frozen bundled catalog when live discovery is unavailable. Successful pages take precedence. Authentication failures still return redacted errors, cancellation still interrupts discovery, and custom Anthropic endpoints require their own catalog.
- The CLI fixture verified the bundled list on HTTP 503, redacted HTTP 401 failure, and the existing authenticated pagination path. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, terminal regressions, and `git diff --check` passed. Live account validation and cached model capability data remain open.

### Gemini bundled catalog fallback

- Gemini and Anthropic share the paginated discovery failure handling. Gemini uses the frozen bundled list when the catalog is unavailable or contains no text-generation models. Authentication errors remain redacted and do not trigger fallback.
- The CLI regression verified Gemini HTTP 503 fallback, embedding-only catalog fallback, and a redacted HTTP 403. Anthropic catalog regression, 27 Rust tests, offline build, Clippy with warnings denied, and `git diff --check` passed. Live endpoint verification remains open.

### Catalog cancellation before selection

- The terminal checks discovery cancellation before applying a completed worker result. An Escape cancellation discards the model catalog and draft credentials even if the provider result reached the update queue first.
- The terminal fixture waited until a simulated Gemini discovery process was active, cancelled it, and verified the terminal returned to chat without a bundled catalog or config changes. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, terminal regressions, and `git diff --check` passed.

### DeepSeek reasoning selection

- Selecting a DeepSeek model through `/connect` or `/model` now opens a per-model reasoning picker. The saved effort is highlighted. Selection commits the effort with the connection and model, and Escape leaves the config intact.
- The terminal regression verified cancellation, saving and reopening the high-effort choice, and the corresponding thinking and reasoning fields on the next simulated request. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Per-model server capability filtering and live provider validation remain open.

### DeepSeek reasoning capabilities

- The DeepSeek picker queries model metadata in a cancellable worker. It limits reasoning levels to the model's advertised `supported_levels` while retaining Default and Off. When capability metadata is unavailable, it offers the standard levels.
- The simulated terminal catalog advertised only High. The regression verified filtering, selecting High, reopening it as the saved choice, and the next request's payload. `cargo test --offline` (27 tests), offline build, Clippy with warnings denied, terminal regression, and `git diff --check` passed. The picker performs a separate capability lookup. Capability caching and validation of stale settings during headless prompts remain open.

### Reuse DeepSeek discovery metadata

- The model picker retains DeepSeek capability metadata from discovery. Selecting a listed model opens the filtered reasoning picker without a second catalog request. Typing a model name directly still performs one lookup.
- The PTY fixture counted exactly three catalog calls across two picker-based selections and one typed model selection. It also verified capability filtering, cancellation, persistence, and the next request payload. Offline build, 27 Rust tests, Clippy with warnings denied, and `git diff --check` passed. Headless validation of stale settings remains open.

### DeepSeek prompt capability validation

- Prompts using a saved explicit DeepSeek reasoning level check the current catalog before sending chat. An advertised incompatible level produces the Python-style model-selection error. An unavailable catalog retains the standard-level fallback. Default and Off skip the capability lookup.
- Explicit prompt deadlines now account for time spent in capability discovery. Ordinary chat streams continue without a default deadline.
- The CLI fixture changed advertised support from High to Low and verified the saved High setting was rejected without a saved turn. The terminal fixture still verified an accepted High request. Offline build, 27 Rust tests, Clippy with warnings denied, and `git diff --check` passed. Live account verification remains open.

### Package architecture validation

- `scripts/package-rust.py` now checks the executable header before staging Linux, macOS, or Windows assets. It rejects mismatched architectures and formats. ELF header checks do not distinguish glibc from musl.
- The Linux AMD64 release archive passed checksum verification and ran `--version` after extraction. Staging the same binary as ARM64 failed. Synthetic ARM64 ELF, ARM64 Mach-O, and AMD64 PE fixtures exercised the other header checks. The toolchain has only the Linux GNU AMD64 target installed, so foreign binaries and musl remain unverified.
- Offline release build, 27 Rust tests, Clippy with warnings denied, Python syntax compilation, and `git diff --check` passed.

### Linux dynamic loader labels

- Linux packaging checks the ELF program interpreter when present. GNU assets require a glibc loader and musl assets require a musl loader. Static ELF files are accepted by architecture because their headers do not identify the linked libc.
- The real Linux AMD64 release packaged, verified, and ran under its GNU label. Packaging the same binary as musl was rejected. Synthetic musl, glibc, static, and malformed loader fixtures passed. `cargo test --offline` (27 tests), Clippy with warnings denied, Python syntax compilation, and `git diff --check` passed. A real musl build remains unverified.

### Release manifest archive verification

- Manifest generation verifies the expected executable member, mode for tar entries, binary architecture and format, and Linux dynamic loader before writing SHA256SUMS. Windows zip validation also checks the member CRC. A rejected release set leaves the existing manifest in place.
- A fixture with the real Linux AMD64 release and five synthetic foreign-target executables produced a seven-entry manifest that passed `sha256sum -c`. Replacing the ARM64 archive with the AMD64 archive caused rejection and preserved the prior manifest bytes. Python syntax compilation, 27 Rust tests, Clippy with warnings denied, and `git diff --check` passed. Real cross-platform release builds remain open.

### Linux rollback data compatibility

- `cargo build --release --offline` passed. In an isolated data directory, the Rust release wrote a prompt and answer using a simulated Ollama response. Replacing that executable with the frozen PyInstaller package at the same path preserved the data and schema-6 config.
- With the replacement binary, redirected `--resume -C WORKSPACE` listed the Rust-created ID and one turn. In a PTY, `--resume ID` displayed the saved prompt and answer, exited successfully on Ctrl+D, and left the log byte-identical.
- This verifies ordinary text transcript compatibility after binary replacement on Linux AMD64. The installer transition was verified separately above. Sending a new prompt from the rolled-back package, advanced records, and other targets remain open.

### Structured session rollback

- `cargo build --release --offline` passed. In an isolated workspace, Rust `sessions import` wrote a conversation with a saved tool call and result plus internal assistant context. The frozen PyInstaller binary then replaced the Rust executable at the same path.
- The packaged Python `--resume ID` displayed the question, saved tool card, and answer in a PTY. It exited successfully on Ctrl+D and left the log byte-identical. This covers viewing an imported structured session after Linux AMD64 rollback. Provider-backed writes and other targets remain open.

### Terminal configuration editor

- Unix `/config` opens the user config in the configured editor or available terminal editor. Eirene suspends its alternate screen while the editor runs, then restores the terminal and reloads settings. The theme refreshes immediately.
- The PTY fixture verified a configured executable path containing a space, an interactive editor, persisted changes, and the restored chat screen. Offline build, 27 Rust tests, Clippy with warnings denied, and `git diff --check` passed. GUI detachment, shell-style quoting of editor arguments, recording a default editor, and Windows remain open.

### Configuration editor arguments

- Unix `/config` accepts quoted editor paths and arguments, including empty arguments and escaped spaces. It launches the resulting argument list directly. Malformed editor specifications are skipped during editor resolution.
- The PTY fixture verified a quoted executable path and a quoted multiword argument. `cargo test --offline` (28 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. GUI detachment and Windows support remain open.

### Detached configuration editors

- Unix `/config` launches recognized graphical editors with their standard streams disconnected from the terminal. The chat remains usable, and the notice asks the user to restart after saving. The macOS resolver also includes Python's `open -t` fallback.
- A simulated GUI editor verified disconnected streams and the PTY accepted a Help command while the editor process was still running. The synchronous terminal editor check also passed. `cargo test --offline` (28 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Real GUI launches on macOS and Windows remain unverified.

### Remember the resolved configuration editor

- When no editor is configured, Unix `/config` records the selected invocation under Python's interface setting. The private atomic config writer preserves an editor preference added concurrently. A malformed config can still be opened for repair.
- The terminal fixture verified that an unset preference chose a simulated `nvim`, saved it with mode 0600, and returned to chat. Configured terminal and detached editor tests also passed. Offline build, 28 Rust tests, Clippy with warnings denied, and `git diff --check` passed. Native Windows editor support remains open.

### Terminal mouse preference

- Rust reads the Python-compatible `interface.mouse` setting and reloads it after a terminal config edit. The `terminal` mode leaves mouse reporting off, while `eirene` enables it throughout chat. Rust's `auto` mode enables reporting where it has mouse controls.
- The startup-picker PTY fixture verified reporting is enabled in Auto and stays off in Terminal mode. Offline build, 28 Rust tests, Clippy with warnings denied, terminal regressions, and `git diff --check` passed. Python enables reporting throughout Auto and explicitly disables alternate-scroll translation in Terminal mode. Those behaviors remain parity gaps.

### Mouse reporting parity

- Auto and Eirene modes now keep reporting enabled across the terminal UI. Terminal mode disables reporting and alternate-scroll translation so the wheel does not become composer arrow keys on compatible terminals.
- The PTY fixture verified that reports remain enabled when Help opens, that Terminal mode emits the alternate-scroll disable sequence, and that picker and transcript mouse actions still work. The initial frame added 40 bytes of mouse setup. A single ASCII edit remained at 61 bytes. Offline build, 28 Rust tests, Clippy with warnings denied, and `git diff --check` passed.

### Runtime mouse toggle

- F4 switches between Eirene mouse reporting and terminal selection for the running instance. The shortcut appears in `/keybindings` and preserves the saved mouse preference.
- The PTY regression verified both reports, the alternate-scroll reset when switching to terminal selection, and unchanged config bytes. Offline build, 28 Rust tests, Clippy with warnings denied, and `git diff --check` passed. Eirene-managed drag selection and copying remain open.

### Linux desktop notifications

- `/notification [on|off|test]` uses the Python-compatible notification preference. On Linux, the terminal launches `notify-send` for test messages and successful answers when enabled, with a short answer preview.
- The PTY fixture verified enabling and disabling the preference, sending the enabling notice, and passing the first completed answer to a simulated notifier. Offline build, 28 Rust tests, Clippy with warnings denied, and `git diff --check` passed. Desktop delivery, the macOS and Windows backends, and native notification behavior remain unverified.

### macOS notification launchers

- The Unix terminal now selects `terminal-notifier` on macOS and falls back to `osascript` if it is absent. It groups notifications per process and passes the terminal bundle identifier when available. The AppleScript fallback receives notification text as arguments.
- `cargo test --offline` (29 tests), Clippy with warnings denied, offline build, the Linux notification PTY regression, and `git diff --check` passed. The macOS test verifies command construction on Linux. Native macOS delivery, notification artwork, and Windows remain unverified.

### Linux notification fallbacks

- Linux notifications try the reference's launcher order when an executable is missing, including KDE, Zenity, and D-Bus launchers. Notifier arguments are passed directly.
- The isolated-PATH PTY check verified `notify-send` delivery to a fixture, then removed that executable and verified `/notification test` reached the simulated KDE launcher. `cargo test --offline` (29 tests), offline build, Clippy with warnings denied, and `git diff --check` passed. Native delivery through each backend remains unverified.

### Notification test result

- `/notification test` waits for the notifier's exit status in a cancellable worker. It reports failure when the notifier exits unsuccessfully and leaves the saved notification preference intact.
- The PTY fixture verified both a successful KDE fallback and exit status 7 from that same launcher. Offline build, 29 Rust tests, Clippy with warnings denied, and `git diff --check` passed. A zero launcher exit status confirms the command succeeded. Desktop display remains unverified.

### Git diff snapshot

- `/diff` and `/diff on` open a scrollable snapshot of tracked changes and list untracked paths. The read-only Git worker supports repositories before their first commit, disables external diff drivers and text conversions, and bounds captured output. Escape dismisses the view or cancels the pending worker.
- `cargo test --offline -q` passed all 29 tests. `cargo build --offline -q`, `cargo clippy --offline --all-targets -- -D warnings`, `git diff --check`, and `python3 scripts/check-rust-terminal.py target/debug/eirene` passed. The PTY regression covered the non-repository notice, an unborn branch with staged and unstaged edits, the untracked listing, Escape dismissal, and identical Git status before and after the snapshot.
- The `/diff` phase gate remains open. The Python reference docks the view on wide terminals, refreshes it, and styles the changes per file. The current Rust view is a modal snapshot. The reference's toggle and `/diff off` interaction still depend on the docked view.

### Git diff dock and command toggle

- At 100 columns and above, the diff uses a right-hand dock covering 45% of the terminal. The composer stays active, the dock handles its own mouse scrolling, and the header close control, `/diff off`, and a second bare `/diff` dismiss it. Narrow widths retain the modal snapshot.
- `cargo test --offline -q` passed all 29 tests. The offline build, Clippy with warnings denied, `git diff --check`, and `python3 scripts/check-rust-terminal.py target/debug/eirene` passed. The PTY regression covered docking, a usable chat command beside the panel, both command dismissal paths, and opening the full-width view after changing the fixture to 80 columns. An isolated resize event did not trigger repaint in the fixture, so idle resize remains unverified.
- The phase gate remains open for live refresh, per-file rendering and interactions, and the narrow reference's separate chat and diff toggle.

### Git diff live refresh

- The open diff checks for workspace changes about every two seconds, matching the reference interval. The Git worker runs independently of model turns. It keeps the current scroll position, skips repaint when the snapshot matches, and cancels an in-flight read when the panel closes.
- `cargo test --offline -q` passed all 29 tests. The offline build, Clippy with warnings denied, `git diff --check`, and `python3 scripts/check-rust-terminal.py target/debug/eirene` passed. The PTY check edited a tracked file from outside Eirene and observed the updated patch without sending terminal input. It also verified the updated patch when reopening the dock and in the narrow view.
- The phase gate remains open for file summaries, per-file rendering and interactions, and Python's narrow-screen chat and diff toggle.

### Git diff file sections and narrow-screen switch

- In the Linux x86_64 PTY fixture, the Git diff shows the changed-file total, per-file counts, untracked paths, numbered patch lines, and file-level Ask controls. Clicking Ask prefills the composer and returns to chat at narrow widths. A parser regression checks binary detection, rename paths, hunk line numbers, and changed lines that resemble patch headers.
- The PTY fixture opened the dock at 100 columns, resized to 99 columns with no input, switched to the full-width diff with F5, and resized back to the dock with no input. It also checked the mouse switch, End and wheel scrolling, Escape back to chat, the close control, and refresh after an external edit. Git status was identical before and after the interaction.
- In an isolated `git archive python-reference` extraction, `/home/s3p/Projects/Eirene/.venv/bin/python -m pytest -q tests/test_diff.py tests/test_diff_panel.py` passed 57 tests. `cargo fmt --check`, `cargo test --offline -q` (30 tests), `cargo clippy --offline --all-targets -- -D warnings`, the offline builds, and `git diff --check` passed.
- The exact terminal appearance gate remains open. Rust uses a single foreground color per patch row, clips long lines, and adds F5, Escape, and Enter as keyboard alternatives for using the narrow panel. Python uses syntax highlighting and row backgrounds.

### Terminal keyboard shortcuts

- The Linux x86_64 terminal fixture used F1 for Help, Ctrl+K for Keybindings, F2 for model selection, F3 for session selection, and Ctrl+T for theme selection. The fixture also exercised the slash command entry points and checked that the keybindings popup lists F5.

### Release PTY, resume override, and Linux package smoke

- `python3 scripts/check-rust-terminal.py target/release/eirene` passed on Linux x86_64. The simulated Ollama transport verified that an explicit model override beat the saved model, two completed turns arrived in chronological order, and the new prompt arrived last. The explicit three-second timeout reached the transport as a positive remaining deadline, while a normal interactive request carried no total timeout.
- The release PTY fixture measured 2,071 bytes for its initial 100×32 frame and 61 bytes for a single-character edit. This records terminal output volume.
- `python3 scripts/package-rust.py target/release/eirene --target Linux-amd64 --version 0.1.0 --output STAGING_DIR` created the GNU archive. Its SHA-256 check passed and the extracted binary reported `eirene-rust 0.1.0`.

### Paired PTY terminal cell comparison

- On Linux x86_64, extracted the frozen tree with `git archive python-reference`. Ran `python3 scripts/compare-terminal-cells.py --python /home/s3p/Projects/Eirene/.venv/bin/python --reference REF_DIR --rust target/release/eirene --output TMP_DIR --report-only` for the default 100×32 fixture and repeated with `--theme solarized-dark --cols 80 --rows 30`. Both runtimes used the same empty, trusted workspace and isolated config, a truecolor terminal, disabled seasonal effects, and the same draft. The source launcher seeds Python’s banner and tip selection. The local C decoder uses libvterm and writes TSV with the glyph, width, colors and attributes represented by libvterm, and cursor position and visibility. Rendered spaces and erased blank cells compare as the same glyph. The comparator exits with status 1 for differences unless `--report-only` is set.
- Matched the composer rules to the full chat width, default-theme rule and status foreground, Python's three-cell mode-line inset, and placement of the startup notice for an unconfigured provider. In the seeded comparison, the 100×32 startup and draft each went from **746 to 496 differing cells** out of 3,200. The 80×30 Solarized Dark startup had **421 differing cells** and its draft **346** out of 2,400. Cursor positions matched in all four captures. Python hides the hardware cursor and styles a cell at the caret, while Rust displays the hardware cursor. Version labels and session IDs are included in the observed startup differences, and Python allocates a fresh session ID in each run.
- These captures use the frozen source entry point. Packaged Python visual comparisons remain open along with exact visual parity and the remaining screen states.
- `cargo test --offline -q` passed 30 tests. Clippy with warnings denied, `cargo build --release --offline`, Python syntax compilation, and `git diff --check` passed. `python3 scripts/check-rust-terminal.py target/release/eirene` passed against the final build and measured 2,161 bytes for the initial frame and 61 bytes for a single draft edit. An intermediate PTY run missed the default editor configuration assertion. The full regression passed on the next build.

### Composer block cursor

- Rust hides the hardware cursor and paints the composer caret as a reversed cell in the default theme or swaps foreground and background in colored themes. Moving the caret restores the old cell, including when moving between draft rows.
- The paired Linux x86_64 startup and draft captures matched cursor position and visibility at 100×32 in the default theme and 80×30 in Solarized Dark. The 100×32 fixture also moved left onto a draft character and matched Python's caret position, visibility, glyph, colors, and reverse attribute at that cell. Full-frame differences remain.
- The 30 Rust tests, Clippy, release build, and release PTY regression passed. The PTY fixture measured 114 output bytes for a single-character edit, up from 61 before software caret rendering. The final performance gate remains open.

### Composer prompt marker

- Rust renders the composer’s first-row marker in bold with the theme accent and resets the style before drawing draft text. The Linux x86_64 PTY fixture now matches text across SGR sequences while continuing to check explicit terminal controls against the raw stream.
- Ran `scripts/compare-terminal-cells.py` against a fresh frozen source archive for Default at 100×32 and Solarized Dark at 80×30. Compared the marker cell TSV directly with `diff -u` for startup, draft, and draft-left. All six marker cells matched in glyph, width, attributes, and colors. Full-frame differences remain.
- The 30 Rust tests, Clippy, release build, and release PTY regression passed. The measured single-character edit emitted 161 bytes, up from 114 before marker styling.

### Incremental composer repaint

- Undocked draft edits now erase and redraw the text from the composer’s input column, preserving the prompt marker. Docked rows retain the existing full-row redraw. The Linux x86_64 release PTY fixture verified the edit stream contained the input-column move and erase-to-end control, with no marker repaint or full-screen clear.
- The single-character edit fell from 161 to 96 PTY bytes. `cargo test --offline -q` passed 30 tests, and Clippy, the offline release build, and the full release PTY regression passed.
- Reran `scripts/compare-terminal-cells.py` against a fresh frozen source archive for Default at 100×32 and Solarized Dark at 80×30. A direct TSV diff of the marker and cursor matched in startup, draft, and draft-left for both themes. Full-frame differences and final latency benchmarks remain open.

### Repeatable startup cells and welcome panel width

- The frozen-source PTY launcher now fixes the banner and tip choices independently and reserves a known Python session ID for the fixture. The comparator reuses an empty workspace under its output directory so the path stays the same across runs. Direct packaged Python launches use the normal runtime choices.
- Against a fresh frozen archive on Linux x86_64, two consecutive `scripts/compare-terminal-cells.py --report-only` runs at 100×32 produced byte-identical TSV files for both runtimes in startup, draft, and draft-left. Verified all six files with `cmp`.
- Rust now sizes the two-column welcome panel with the reference’s width formula and wraps the tip to the available right column. In 80×32, 100×32, and 120×32 startup captures, both junction glyphs matched Python’s coordinates at zero-based columns 33, 41, and 44 respectively. The 100×32 fixture still showed 422 differing cells per frame. Narrow fallback layout, banner styling, and session display remain open.
- `cargo test --offline -q` passed 30 tests. Clippy, the offline release build, and the Linux release PTY fixture passed. The fixture still measured 96 bytes for a single-character edit.

### Narrow welcome panel

- Rust now uses the reference’s one-column welcome panel below 24 content columns and its two-column panel above that breakpoint. Long workspace paths preserve their trailing components, with home-relative shortening and a cell-width budget.
- Ran `scripts/compare-terminal-cells.py --cols 22 --report-only` and repeated at 40 columns against a fresh frozen source archive on Linux x86_64. At 22×32 the two rules and abbreviated workspace line matched Python’s glyphs and positions. At 40×32 the two-column borders and the path’s abbreviated text and placement matched. Full-frame startup differences remained at 149 and 204 cells respectively, including banner, session, tip, and colors.
- All 30 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed. The fixture measured 96 bytes for a single-character edit.

### Startup session identity

- Rust reserves an ID when opening a fresh terminal session, displays its first eight characters, and uses the same ID when the first completed turn creates its log. It uses the same locked creation path for an ID retained by clearing. An initial PTY run exposed a missing sessions directory on a fresh install. The reserved-session creation path now creates that directory before taking the lock.
- The Linux x86_64 release PTY fixture verified no log existed at startup and checked that the first completed log's filename and metadata agreed with the banner ID. The complete fixture passed, including cleared-ID reuse. All 30 Rust tests, Clippy, and the offline release build passed.
- The paired 100×32 source fixture normalizes the startup ID in the stream before decoding the cells. Two runs produced byte-identical TSV files for startup, draft, and draft-left in both runtimes. Full-frame differences remain.

### Welcome panel colors

- Rust now uses terminal default foreground for the Default welcome panel and applies the named theme’s rule, icon, detail, and tip colors separately. The tip heading is bold and uses the detail color. The version line uses the banner accent in named themes.
- Ran `scripts/compare-terminal-cells.py --report-only` for Default and Solarized Dark at 100×32 on Linux x86_64 against a fresh frozen source archive. Direct TSV comparison matched both welcome border rows in both themes. Default startup, draft, and draft-left each had 99 differing glyph cells, down from 422 differing cells before the styling change, with no reported color or attribute differences. Solarized Dark had 261, 249, and 250 differing cells respectively. Banner and tip selection and Solarized Dark foreground differences remain open.
- All 30 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed. The fixture measured 2,614 initial frame bytes and 96 bytes for a single-character edit.

### Welcome banner and tips

- Rust chooses between the two frozen reference drawings that fit at startup, preserves the preferred drawing across width changes, and uses the smaller reference drawings when needed. The startup tips rotate among commands currently supported by the Rust terminal. The paired source fixture pins both runtimes to the same tip and artwork selection.
- On Linux x86_64, `scripts/compare-terminal-cells.py --report-only` compared startup, draft, and draft-left at 22×32 and 100×32. Direct TSV comparison matched all three art rows at both widths. The Default 100×32 fixture fell from 99 to 19 glyph differences per frame, with matching foreground, background, attributes, and cursor. The 22×32 fixture had 32 glyph differences per frame. Animation, banner-specific resize regression, and the full tip inventory remain open.
- All 30 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed. The fixture measured 96 bytes for a single-character edit.

### Live welcome banner resize

- Added `--resize-startup` to the paired PTY fixture. It changes the live terminal from 100 to 22 columns and back to 100 without sending keyboard input, and checks that the reference and Rust settle on the compact artwork before restoring the selected wide drawing. The fixture tolerates Python’s intermediate redraw of the old artwork.
- Against a fresh frozen source archive on Linux x86_64, `scripts/compare-terminal-cells.py --resize-startup --report-only` passed the live resize assertions in Default and Solarized Dark. Only the initial frame went through the fixed-size cell decoder. It showed 19 glyph differences in Default and 181 differing cells in Solarized Dark. Animation and exact resized-frame comparisons remain open.

### Resized terminal cell captures

- The libvterm decoder now replays PTY output in segments and changes the emulator width at the same boundaries as the live PTY. The paired fixture saves and compares cells for startup, narrow, and restored frames, including cursor position and visibility.
- Ran `scripts/compare-terminal-cells.py` against a fresh frozen source archive on Linux x86_64 in Default and Solarized Dark, both with and without `--resize-startup`. For the live 100→22→100 sequence, the Default fixture had 19, 32, and 19 differing cells, all glyphs. Solarized Dark had 181, 554, and 2,447 differing cells respectively, predominantly foreground. Cursor position and visibility matched throughout. The narrow frames contained 704 cells each and the restored frames contained 3,200. Exact parity remains open.

### Narrow transcript notices

- Transcript notices now wrap at word boundaries using the full chat width and keep their continuation rows at the left margin. Long words can still split across rows.
- On Linux x86_64, ran `scripts/compare-terminal-cells.py --resize-startup --report-only` against a fresh frozen source archive. A direct TSV diff matched all three unconfigured-provider notice rows at 22 columns. The Default narrow frame fell from 32 to 3 differing cells, all glyphs. The 100-column startup and restored frames still had 19 differing glyph cells each.
- All 30 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed.

### Foreground reset on full terminal repaint

- Reset foreground before clearing and repainting the full screen. A named-theme caret could previously leave its temporary foreground selected and spread that color across blank cells during the next resize.
- On Linux x86_64, ran `scripts/compare-terminal-cells.py --resize-startup --report-only` against a fresh frozen source archive. Solarized Dark now has 181, 85, and 181 differing cells across the 100→22→100 sequence. The prior 2,447-cell restored-frame difference is gone. Default retained 19, 3, and 19 differing glyph cells. Remaining differences include normal named-theme foreground choices and version or shortcut text.
- All 30 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed.

### Dim notice and status text

- Rust now blends notice and status foreground toward the theme background using the frozen Textual renderer’s default 66% foreground weight. Default theme text continues to use the terminal’s default foreground.
- On Linux x86_64, `scripts/compare-terminal-cells.py --theme solarized-dark --resize-startup --report-only` compared both runtimes against a fresh frozen source archive. All 50 non-space notice and status cells matched in each of the initial, narrow, and restored frames. Total differing cells fell from 181, 85, and 181 to 118, 24, and 118. Remaining differences include composer blank cells and welcome text.
- All 30 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed.

### Composer blank-cell foreground

- The undocked composer now erases the input region with the composer foreground selected and draws the margin beside the marker in the terminal default foreground. Incremental edits still preserve the marker.
- On Linux x86_64, `scripts/compare-terminal-cells.py --theme solarized-dark --report-only` and its `--resize-startup` variant matched every cell in the first composer row across startup, draft, draft-left, narrow, and restored frames. Overall resize differences fell from 118, 24, and 118 cells to 21, 5, and 21. Docked and multiline composer cells remain open.
- All 30 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed. The single-character edit stayed at 96 bytes.

### Multiline composer repaint

- The paired fixture now captures a two-line bracketed paste and the result of moving Up from the second row to the first. Rust uses the same explicit foreground and left margin treatment for continuation rows as for the first input row, and resets stale foreground when a composer row shifts.
- On Linux x86_64, `scripts/compare-terminal-cells.py --theme solarized-dark --report-only` compared both runtimes against the frozen source archive at 100×32. A direct TSV diff matched all cells on both composer rows and the cursor record before and after Up. Full-frame differences in the Up state fell from 111 to 21 cells, all outside the composer. Wrapped lines, selection, and the docked composer remain open.
- All 30 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed. The single-character edit remained at 96 bytes.

### Word wrapping in drafts

- The composer keeps a word together when it moves to the next visual row and still folds words wider than the input region. Rendering and vertical movement share the same position map. Added a unit regression for the wrap point and Up navigation.
- Ran `scripts/compare-terminal-cells.py --theme solarized-dark --report-only` at 100×32 and again with `--cols 40` on Linux x86_64. The new wrapped-paste fixture matched every visible composer cell, including the block cursor, at both widths. The hidden terminal cursor coordinates differ because Python reports a different row in this state. Broader wrap cases and selection remain open.
- All 31 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed.

### Slash completion layout

- Rust now renders the rounded, full-chat-width completion box with the reference's vertical spacing, arrow marker, and reverse highlight that stays inside the border. Updated the four `/c` summaries to their reference wording.
- The paired Linux x86_64 `scripts/compare-terminal-cells.py --slash-completion --report-only` fixture opens the menu, selects the next row with Down, and accepts it with Tab. All cells in the menu's six rows matched frozen Python at 100×32 in Default, both before and after Down. Full-frame differences dropped from 618 and 620 to 19 in each state, all outside the menu. Tab still had nine text-attribute differences in addition to the 19 startup glyph differences. Named-theme styling and longer command lists remain open.
- All 31 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed. The PTY fixture now uses the completed draft position as evidence for Tab and waits for the editor’s alternate-screen exit and return before checking the persisted default editor.

### Live chat cell captures

- Added `--chat` to the paired terminal comparator. It reuses the benchmark’s loopback Ollama fixture and captures startup, three separately released response chunks, and completion. The default sandbox denied loopback sockets. The authorized local run passed against the frozen Python source archive.
- Removed the extra blank row before the first transcript entry. The 100×32 Default paired capture now places the initial prompt and first response line at their Python rows. Total differing cells for the three stream frames and completion went from 233/248/257/269 to 196/210/221/236. Prompt styling, response inset, clock-sensitive completion detail, and provider status remain open.
- All 31 Rust tests, Clippy, and the offline release build passed. The release PTY regression passed after updating its fixture to derive the tool-output click row from the rendered terminal stream after the transcript spacing changed.

### Assistant response inset

- Assistant response rows use the frozen reference’s three-cell horizontal inset. Wrapping accounts for both margins, and trailing response whitespace is omitted from rendering while the saved response remains intact. Rust’s unlabelled plan output currently shares the response display path.
- On Linux x86_64, the authorized paired `scripts/compare-terminal-cells.py --chat --report-only` loopback capture matched all visible response rows in the third streaming frame and the completed frame at 100×32 in Default. Completed-frame differences fell from 236 to 200 cells, all outside the response rows. Markdown styling, user prompt styling, and status presentation remain open.
- All 31 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed.

### Sent prompt row styling

- Sent transcript rows now use the frozen reference’s theme surface and message foreground, with a bold leading marker and indentation for explicit continuation lines. The surface is bounded to the chat when the Git diff is docked.
- The authorized Linux x86_64 `scripts/compare-terminal-cells.py --chat --report-only` loopback fixture matched the complete sent prompt row cell for cell in the first stream frame and after completion at 100×32 in both Default and Solarized Dark. Default completion differences fell from 200 to 100 cells. Solarized Dark still had 407 full-frame differences after completion, including 370 foreground differences outside the prompt row.
- All 31 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed.

### Foreground reset on incremental repaint

- Reset the foreground before clearing changed or removed rows so a previous cursor, prompt, or theme color cannot leak into their blank cells. The composer-only erase still uses the input foreground.
- On Linux x86_64, the authorized paired `scripts/compare-terminal-cells.py --theme solarized-dark --chat --report-only` loopback capture at 100×32 reduced streaming differences from 237/326/416 to 92/93/93 and completion differences from 407 to 125. Completion foreground differences fell from 370 to 88. Completion and provider status still differ.
- All 31 Rust tests passed with and without `NO_COLOR`. Clippy, the offline release build, and the Linux release PTY fixture passed. The single-character edit remained at 96 bytes.

### Completed turn status line

- Completed turn details now appear above the composer on a dedicated dim row. The formatter uses the frozen reference’s completion marker, timestamp-seeded verb, elapsed time, token arrow, and local completion clock. Cancelled turns also use the dedicated row.
- The authorized Linux x86_64 `scripts/compare-terminal-cells.py --chat --report-only` loopback capture confirmed the completion note starts on the same row and column in both runtimes at 100×32 in Default. Full-frame differences fell from 100 to 83 cells in the completed frame. The observed completion timestamps landed in different seconds and the measured durations differed, so the verb and duration differed in that run. Provider label and live working status remain open.
- All 31 Rust tests, Clippy, and the offline release build passed. The release PTY fixture passed its checks for the separate completion and cancellation rows and the saved clock after reopening a session.

### Compact provider names in the mode line

- The terminal mode line uses the provider display name without a parenthesized qualifier and the reference spacing around the separator. Configuration and session metadata continue to use canonical provider keys.
- On Linux x86_64, `scripts/compare-terminal-cells.py --chat --report-only` compared both runtimes against the frozen source archive. A direct TSV diff matched the complete idle mode line after a streamed Ollama turn at 100×32 in Default. The completed frame had 52 differing glyph cells elsewhere. Live working status remains open.
- All 31 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed. The PTY fixture covered compact names after provider switching and session continuation.

### Live working status row

- Active prompt turns now show elapsed time and thinking or answering above the composer. The mode/provider line remains visible. Queued follow-up counts appear on the working row. Elapsed time refreshes on second boundaries even when the provider is quiet.
- In the Linux x86_64 `scripts/compare-terminal-cells.py --chat --report-only` frozen-source fixture, the glyphs and positions of both the working and mode rows matched at 100×32 in all three reduced-motion streaming captures. Full-frame differences dropped from 83/84/84 to 33/34/34. The Python fixture pins the working verb to Composing. Rust currently uses that verb and a static star in normal mode too. Animated spinner and working-row foreground and bold styling remain open.
- All 31 Rust tests, Clippy, and the offline release build passed. The Linux release PTY fixture passed after updating its waits to use completion and file changes where the persistent mode line no longer repaints.

### Live working row styling

- Rust now styles the working spinner and verb in bold with the theme primary foreground, and uses the dim foreground for elapsed time and activity.
- Ran `scripts/compare-terminal-cells.py --chat --report-only` against the frozen source archive on Linux x86_64 at 100×32 in Default and Solarized Dark. The complete working row matched in all three reduced-motion captures in Default. Foreground, background, width, and attributes also matched for the entire row in all three Solarized Dark captures. One elapsed-time digit differed when a frame crossed a second boundary. Full-frame stream differences were 19/20/20 cells in Default and 19/20/21 in Solarized Dark.
- All 31 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed. Spinner animation and idle fading remain open.

### Working spinner and idle fading

- Rust cycles the three reference spinner sequences at 100 ms intervals. It uses a static star when reduced motion is enabled by the environment or config. The working headline fades after 5, 15, 30, and 60 idle seconds and returns to full color and bold on the next chunk.
- On Linux x86_64, `scripts/compare-terminal-cells.py --chat --animate --theme solarized-dark --report-only` verified both runtimes emitted changing spinner glyphs. The leading spinner cell matched in foreground and attributes before the wait, at the five-second idle interval, and after the first response chunk. The respective styles were bold `#268bd2`, non-bold `#1e77b2`, and bold `#268bd2`. A separate reduced-motion Default run verified the static star. The fixed working verb and full-frame animation parity remain open.
- All 31 Rust tests, Clippy, and the offline release build passed. The general release PTY fixture passed with reduced motion explicitly enabled. Earlier animated runs timed out at its narrow Git diff mouse toggle. The dedicated animated chat fixture passed.

### Working verbs and reduced-motion CLI option

- Rust chooses a working verb from the frozen reference’s full list at the start of each turn and holds it for that turn. The paired fixture pins the selection in both runtimes. The terminal now accepts `--reduce-motion`, which keeps the spinner static even after reloading the configuration.
- On Linux x86_64, `scripts/compare-terminal-cells.py --chat --report-only` verified identical working verb cells in the frozen-source and Rust reduced-motion fixture at 100×32. The release PTY fixture passed with `--reduce-motion` and the environment override removed, and observed the static star during an active response.
- All 31 Rust tests, Clippy, and the offline release build passed. Animated terminal title parity remains open.

### Provider error capture and failed turn status

- The shared local Ollama fixture returns HTTP 400 for a second deterministic prompt. The terminal comparator captures the error after a completed streaming turn and waits for both the provider detail and failed status.
- Rust removes a trailing empty response placeholder on failure and shows the elapsed time and local clock on the failed status row. In the 100×32 Default Linux x86_64 paired capture, both notices started on row 20 and the failed status row matched cell for cell. Full-frame differences dropped from 157 to 96. Endpoint wording and Python-compatible persistence of failed turns remain open.
- All 31 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed.

### Generic Ollama HTTP rejection wording

- Generic Ollama stream HTTP errors now identify the endpoint and use the frozen reference’s rejection or server-failure wording. The endpoint formatter excludes URL credentials, and the existing API-key redaction still applies. Authentication, missing-model, quota, and provider-specific remediation remain open.
- On Linux x86_64, `scripts/compare-terminal-cells.py --chat --report-only` compared both runtimes at 100×32 in Default. After normalizing the independently assigned loopback ports, the HTTP 400 notice matched cell for cell. The full error frame had 19 differing glyph cells, the same count as the startup frame.
- All 32 Rust tests, including the URL-credentials regression, Clippy, and the offline release build passed. The general release PTY fixture timed out at the narrow Git diff toggle immediately after resizing back from a short viewport. Both mouse and keyboard attempts reached the same timeout during investigation. The original interaction check remains in the fixture.

### Diff resize and queued input investigation

- In the failing Linux x86_64 release PTY run, temporary tracing showed the fixture resized after two wheel events had revealed the patch, while three extra wheel events were still queued. Rust observed the restored 80×32 dimensions and then a resize event. The following click was absent from the event trace. The same sequence passed in the debug build. Crossterm’s current Mio backend can return a resize event before processing another readiness token from the same poll, which is consistent with the trace.
- The fixture now sends two wheel events, then waits for the patch before resizing. It still checks the mouse toggle and per-file Ask action. Two release runs of `scripts/check-rust-terminal.py target/release/eirene` passed. All 32 Rust tests, Clippy, and the offline release build passed.
- The simultaneous resize/input case remains open. Crossterm’s alternate Unix backend requires `filedescriptor`, which was absent from the local cache. `cargo fetch` timed out accessing the crates.io index. The manifest retains the existing backend.

### Theme picker overlay

- The terminal theme picker now opens in a rounded panel above the composer, keeping the chat visible. It shows the reference’s option arrow, current-theme hint, and descriptions, and preserves live theme preview and cancel.
- On Linux x86_64, `scripts/compare-terminal-cells.py --theme-picker --report-only` compared Ctrl+T, Down, and Escape at 100×32 against the frozen source archive. The open panel matched Python in every glyph and position across rows 13–26. Full-frame differences dropped from 1,266 to 149 when opening and from 1,551 to 992 in Matrix preview. The cancelled frame returned to 19 startup glyph differences. Picker attribute details, Matrix foreground, and transcript scroll geometry remain open.
- All 32 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed.

### Workspace trust dialog

- Rust now uses the reference’s transparent grayscale portrait, explanation, and rounded choice panel for startup trust. The bitmap in `src/trust-portrait.gray` is the 256×256 pixel payload of `eirene/ui/logo.gray.zlib` from the frozen reference. The screen uses the terminal default palette independently of the configured chat theme.
- Ran `scripts/compare-terminal-cells.py --trust-dialog --report-only` at 100×32 and again with `--cols 60` on Linux x86_64. The initial dialog and Decline-selected frame each matched frozen Python byte for byte in the decoded TSV, including cursor and styles. Returning to Trust and accepting persisted the same canonical workspace path in both runtimes. The accepted chat frame retains the startup differences.
- All 32 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed, including declining trust without persisting it. Short terminal fallback and paired resize while the trust dialog is open remain unverified.

### Docked Git diff layout

- Rust now uses the file and line counts as the panel heading, adds rules around file headers, spaces numbered patch marks, and shows the reference’s untracked-file help. The dock uses the same separator glyph as the frozen reference.
- Added a paired `scripts/compare-terminal-cells.py --git-diff --cols 120 --report-only` fixture with one modified tracked file and one untracked file. On Linux x86_64, every dock glyph matched at 120×32 in Default. Full-frame glyph differences fell from 484 to 16, all in chat. Full cell differences fell from 578 to 493. Diff foreground, backgrounds, attributes, and syntax highlighting remain open.
- All 32 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed. The shorter viewport check now verifies one wheel action exposes the previous file, then returns to the patch with Home before restoring the height and testing the mouse toggle.

### Git diff border and rule colors

- The dock border and file separators now use the terminal default foreground in Default and blend 30% of the foreground into the theme background in colored themes, matching the reference.
- On Linux x86_64, `scripts/compare-terminal-cells.py --git-diff --cols 120 --report-only` compared both runtimes in Default and Solarized Dark. All 236 border and separator cells matched exactly in each theme. Open-frame differences dropped from 493 to 257 in Default and from 658 to 422 in Solarized Dark. The fixture now lets the draft settle before pressing Enter because Python can otherwise treat Enter as accepting an earlier slash completion.
- All 32 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed. Patch backgrounds, token styles, and summary attributes remain open.

### Diff patch backgrounds and gutter colors

- Plain-text patch rows now use the frozen reference’s added and removed backgrounds, gutter colors, white source text, and theme foreground for the changed-row padding. Context gutters use the normal dim color. Both docked and full-width rendering share these styles.
- On Linux x86_64, paired `scripts/compare-terminal-cells.py --git-diff --cols 120 --report-only` captures matched all cells in the three tracked patch rows in Default and Solarized Dark. Open-frame differences dropped from 257 to 148 in Default and from 422 to 306 in Solarized Dark. There were no background differences in either capture. File headers, summaries, and language-aware highlighting remain open.
- All 32 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed.

### Diff summaries and file heading styles

- Diff summary and listing counts now use the frozen reference’s addition and removal colors. File headings and Ask controls are bold, untracked and binary qualifiers use the dim foreground, and file notes are dim italic.
- In the paired Linux x86_64 `scripts/compare-terminal-cells.py --git-diff --cols 120 --report-only` capture, a direct TSV diff of all dock columns matched byte for byte in Default and Solarized Dark. Remaining full-frame differences were 16 cells in Default and 78 in Solarized Dark, all in the chat area. The fixture uses plain-text patch rows. Language-aware highlighting and broader file and viewport fixtures remain open.
- All 32 Rust tests, Clippy, the offline release build, and the Linux release PTY fixture passed.

### Narrow Git diff mouse toggle

- The paired fixture now enables the diff on a tracked plain-text file at 80×32, clicks the narrow toggle to open the full-width panel, clicks it again to return to chat, and disables the diff. Rust matches the reference's toggle inset, bold label, and theme-derived surface and text colors. The full-width panel omits the extra footer and leaves the hidden cursor at the composer position in this fixture.
- On Linux x86_64, `python3 scripts/compare-terminal-cells.py --python /home/s3p/Projects/Eirene/.venv/bin/python --reference "$EIRENE_REFERENCE_DIR" --rust target/release/eirene --output "$OUT" --git-diff --cols 80 --report-only` compared the frozen source archive and Rust in Default and again with `--theme solarized-dark`. The open panel matched all 2,560 cells, styles, and cursor state in both themes. Both mouse directions passed. Diff-ready, return-to-chat, and diff-close had 19, 25, and 20 differing cells respectively in each theme. The 120×32 Default run retained 16 open-frame differences in the chat area.
- `cargo test --offline -q` passed all 32 tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --release --offline`, Python syntax compilation of both PTY scripts, and `git diff --check` passed.
- The Linux release PTY interaction suite passed with `python3 scripts/check-rust-terminal.py target/release/eirene`.

### Deterministic diff transitions

- The frozen-source diff fixture holds the Python composer cursor at a steady phase. The two mouse clicks use distinct cells of the same toggle so Textual's double-click text selection does not enter the round-trip capture. Cursor animation and chained-click selection still need separate compatibility checks.
- On Linux x86_64, repeated the paired Git fixture command above in Default and Solarized Dark at 80×32, in Default at 80×24 (`--rows 24`), and in Default at 120×32 (`--cols 120`). The open narrow panel matched every cell, style and cursor field in all three narrow captures. Ready, return-to-chat, and close each matched the corresponding startup difference count and coordinates. The remaining 19 cells are in the welcome card's package version and shortcut line, including two Solarized Dark foreground differences. The docked open frame retained its 16 chat-area differences.
- `python3 -m py_compile scripts/compare-terminal-cells.py` and `git diff --check` passed. Production code was unchanged in this fixture pass.

### Source-code diff fixture and tab alignment

- Added `--diff-source python` to the paired Git fixture. The tracked Python file exercises a function definition, type annotations, comments, and changed numeric literals. It uses tabs in both leading indentation and inline spacing. Rust now expands patch tabs at four-column stops relative to the source text before adding the diff gutter, as Rich does in the frozen reference.
- On Linux x86_64, the paired `--git-diff --diff-source python --report-only` captures at 80×32 matched glyphs, widths, backgrounds, attributes, and cursor state in Default and Solarized Dark. Both retained 64 syntax foreground differences. At 120×32 in Default, the same 64 foreground differences were in the dock and 16 glyph differences were in the chat area. The existing 80×32 Default plain-text open frame still matched every cell and cursor field.
- `cargo test --offline -q` passed all 32 tests. Clippy with warnings denied, the offline release build, Python syntax compilation, and `git diff --check` passed.
- The Linux release PTY interaction suite passed with `python3 scripts/check-rust-terminal.py target/release/eirene`.

### Python source diff colors

- Rust now computes and stores Python and Python stub token colors when parsing a Git patch. It applies the reference's Vivid colors to ordinary keywords, declarations, builtins, comments, strings and numeric literals in both diff layouts. Colored spans are clipped to the rendered row, preserving the existing patch background and gutter.
- On Linux x86_64, the paired `--git-diff --diff-source python --report-only` command matched all 2,560 open-frame cells and cursor fields at 80×32 in both Default and Solarized Dark. At 120×32 in Default all dock cells matched and 16 chat glyphs differed. The paired 80×32 Default plain-text fixture retained exact open-frame parity.
- Full Pygments parity remains open. The native scanner covers Python and stub files and has limited handling of string prefixes, escapes, interpolation, and context-sensitive tokens. Other language lexers and chat code block highlighting remain open.
- `cargo test --offline -q` passed all 32 tests. Clippy with warnings denied, the offline release build, and `git diff --check` passed.
- The Linux release PTY interaction suite passed with `python3 scripts/check-rust-terminal.py target/release/eirene`.

### Priority TUI menus and startup effects

- Ported the floating `/keybindings` and `/usage` panels with rounded borders, theme surfaces, centered sizing, wrapped text, scroll handling, drag handles, and the close button. The usage panel opens on a fresh session and shows session ID, token counts, timing, models, and estimated costs when available. Provider account quota sections and Python's reopened-session token accounting still require parity work.
- Moved `/connect` provider selection above the composer. The initial list follows the Python order and labels, has configured and active hints, and opens an Ollama Cloud/Local submenu. Saved-key choices share the inline layout. Provider-specific authentication and configuration screens beyond those choices still use Rust's existing flows.
- On Linux x86_64, `python3 scripts/compare-terminal-cells.py --python /home/s3p/Projects/Eirene/.venv/bin/python --reference "$EIRENE_REFERENCE_DIR" --rust target/release/eirene --output "$OUT" --menu MENU --cols 80 --report-only` compared `keys`, `usage`, and `connect` in Default and Solarized Dark. All menu cells matched in the initial views and in the tested Ollama submenu, with session IDs normalized for the usage capture. Full frames still differ outside the menus, especially in the transcript viewport when the provider list is open. The 64×32 Default keybindings capture matched all terminal cells and cursor fields, including wrapped descriptions.
- Added the silent, hidden `/snow` toggle and ported all six click-triggered ASCII banner effects. The fixed-tick golden test matched glyphs and heat for all six effects on both banners at tick 24. The paired `--effects --cols 80 --report-only` capture observed the banner effect, banner restoration, snowfall, and clearing on a second toggle. Restored and snow-off frames retained only the 19 startup differences. Moving frames were sampled independently in each runtime, so their cells are partial timing evidence.
- `cargo test --offline -q` passed all 33 tests. Clippy with warnings denied, the offline release build, Python syntax checks, and `git diff --check` passed.
- The full Linux release PTY interaction suite passed with `python3 scripts/check-rust-terminal.py target/release/eirene` after the menu and effects changes.

### Snowfall appearance override

- Per user direction, Rust snowfall now uses sparse single dots instead of combined braille cells. Each droplet starts at the top of the transcript at a freshly randomized column and descends at 0.75–1.30 rows per second. New droplets start individually at randomized intervals, and each expires at the bottom. Dots occupy blank cells and leave the composer and text clear.
- On Linux x86_64, the paired `--effects --cols 80 --report-only` capture showed the first Rust droplet on row zero, then a later frame below row zero. The Rust snow-off cells matched its startup cells exactly. Moving snowfall intentionally follows the user’s revised design.
- All 34 Rust tests, Clippy, the offline release build, Python syntax compilation, and the Linux release PTY interaction suite passed.

### Python snowfall motion and placement

- Restored the frozen Python snowfall behavior per the user's correction. Snow starts in the blank transcript area below the welcome divider and any notice. It uses the reference's randomized speeds, staggered entry, horizontal drift, braille sub-cell motion, and 60 Hz update cadence.
- The paired Linux 80×32 Default effects capture showed the first flakes on row 14 in both runtimes, then flakes farther down. Rust's snow-off frame matched its own startup frame exactly. Individual flake positions vary between runs.
- The fixed-step test verified four distinct vertical dot positions per cell. All 34 tests, Clippy, the offline release build, Python syntax compilation, and the Linux PTY suite passed.

### Default theme text intensity

- The frozen Python Default theme emits SGR 2 for the welcome art and card, informational text, composer dividers, and mode/status details. Rust now applies the same terminal attribute in those areas and in muted menu text, keeping the terminal's own default foreground and background colors.
- On Linux x86_64, raw paired startup streams at 80×32 matched dim intensity for all 562 coincident non-space glyphs. The check projected SGR 2 onto a readable attribute before libvterm decoding because the installed libvterm cell API does not expose faint intensity. The startup cell comparison retained the 19 known glyph differences and no foreground or background differences.
- All 34 Rust tests, Clippy, and the offline release build passed.

### Priority menu and effect recheck with the line-drawing banner

- On Linux x86_64, `git rev-parse python-reference` returned `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. Paired captures used a disposable `git archive` tree at that commit, `/home/s3p/Projects/Eirene/.venv/bin/python`, and the offline Rust release binary. The captures and reports are under `/tmp/tmp.B7xDl7mqXY` for this run.
- `python3 scripts/compare-terminal-cells.py --python PYTHON --reference REF --rust target/release/eirene --output OUT --cols 80 --rows 32 --theme THEME --menu MENU --report-only` compared `connect`, `keys`, and `usage` in Default and Solarized Dark. Every cell inside the initial provider picker, Ollama submenu, keybindings overlay, and fresh-session usage overlay matched. The full frames differed by 143/145 cells for the provider picker, 20/20 for its Ollama submenu, 3/3 for keybindings, and 19/19 for fresh usage, in Default/Solarized Dark order. The 64×32 Default keybindings capture matched all cells and cursor fields.
- The 80×32 Default `--effects` fixture showed the retained banner responding to a click. In each runtime the settled banner and snow-off frames matched that runtime's startup frame byte for byte in the decoded TSV. Both first flake samples occupied row 14, using zero-based rows, with later flakes on rows 16 and 17 across the samples. Moving frames were sampled independently. A second effects capture projected SGR 2 onto libvterm's strike attribute and SGR 22 onto its reset while preserving RGB and indexed color operands. Startup faint intensity matched on all 531 coincident non-space glyphs.
- The 80×32 `--git-diff --diff-source json` fixture changed a boolean and a signed exponent number in a tracked file. The narrow open frame matched all 2,560 cells and cursor fields in Default and Solarized Dark. Startup and closed diff frames retained the existing chat differences.

### Reopened terminal usage accounting

- The terminal dashboard counts tokens, models, and costs from successful turns since the current opening. It still shows the recorded earlier turn count, estimates context over the saved conversation, and adds Python's reopening note. Clearing or switching sessions resets the live totals. The headless `sessions usage` command still aggregates the saved record.
- On Linux x86_64, the paired 80×32 `--menu usage-reopened` fixture seeded a log with four earlier turns, 80 input tokens, and 30 output tokens. Both runtimes showed Input 0, Output 0, Turns 4, and “Token totals since reopening.” The Default popup cells matched exactly. The 45 Default frame differences were in the welcome area and transcript notices. The Solarized Dark capture also showed differences outside the popup. The PTY fixture verifies the saved session picker path and a subsequent Ollama reply changing the live totals to 8 input, 3 output, and 5 cumulative turns.
- Provider quota panels, live failure and cancellation accounting, and paired populated dashboard styling remain open.

### Inline connection prompts

- API key and base URL prompts now use the composer and keep the transcript and status visible. Key input is masked, Escape records a cancellation without saving the draft, and Enter can reuse the configured URL. The Linux PTY test checks paste masking, candidate-key cancellation, model selection before saving, optional keys, and reopening and accepting a configured custom URL.
- On Linux x86_64, the paired 80×32 `--menu connect-saved` fixture uses an isolated, synthetic saved OpenAI key. Default and Solarized Dark each showed 20 differing cells in the saved-key frame (welcome and inactive composer cursor), and exactly the 19 startup differences in each of the replacement, masked input, and cancellation frames. All cursor coordinates and visibility fields matched. The capture checks that the typed key is absent from the raw PTY response. Outputs for this run are in `/tmp/tmp.5ui86J4e3W`.
- `cargo test --offline -q` passed 34 tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo fmt --check`, `cargo build --release --offline`, Python syntax compilation, `python3 scripts/check-rust-terminal.py target/release/eirene`, and `git diff --check` passed.
- Provider-specific validation, retries, sign-in, and model dialogue parity remain open.

### Linux installer round trip with post-rollback writes

- On Linux x86_64 with glibc 2.44, built the frozen `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d` source with its `build.py` `freeze()` entry point, Python 3.14.10 and PyInstaller 6.22.3 from the local build environment. The build used isolated staging and skipped the bundled UI smoke helper. The resulting executable reported `eirene 0.2.0b4`.
- Ran `python3 scripts/package-rust.py target/release/eirene --target Linux-amd64 --version 0.1.0 --output /tmp/tmp.RqfmFJskPa/rust`. `sha256sum -c eirene-Linux-amd64-0.1.0.tar.gz.sha256`, archive extraction, `cmp` against the release build, and the extracted `--version` passed.
- Ran `python3 /tmp/tmp.RqfmFJskPa/rollback.py /tmp/tmp.RqfmFJskPa /tmp/tmp.B7xDl7mqXY/reference/install.sh` with loopback permission. The fixture used the frozen installer, local archive and manifest downloads, explicit release tags, a temporary install and data directory, and `EIRENE_NO_PATH=1`. Python clean install passed, a deliberately wrong Rust checksum returned 1 and preserved the installed binary, Rust upgrade returned 0, and reinstalling Python restored the original binary bytes. The transition preserved schema-6 configuration and existing logs byte for byte.
- A deterministic localhost Ollama fixture verified all three outgoing conversations. Python created a session with `-p "python original"`. Rust `-p "rust next" --resume ID` replayed that turn, preserved the original Python bytes, and saved its continuation under a new ID. After rollback, packaged Python `--resume NEW_ID` in a 100×32 PTY displayed the Rust turn and sent both previous turns before “python after rollback”. Python appended the response and a `turn_status` with count 3 to the same Rust-created log and exited cleanly on Ctrl+D. The original source log still matched its pre-upgrade bytes.
- This covers the Linux AMD64 installer path with ordinary prompts. Structured session writes, all other target installers and packages, and real release distribution remain open. The host currently has only the `x86_64-unknown-linux-gnu` Rust target installed. Sandbox socket creation returned EPERM before the fixture obtained loopback permission.

### Packaged streaming benchmark

- On Linux x86_64, ran `python3 scripts/bench-terminal.py --python /tmp/tmp.RqfmFJskPa/python/eirene --rust /tmp/tmp.RqfmFJskPa/rust/eirene --runs 11 --stream --samples-json /tmp/tmp.RqfmFJskPa/stream-samples.json` with loopback permission. The binaries came from the frozen source archive and the verified Rust Linux AMD64 archive. SHA-256 was `01aa3d309e21e1ee8319f632905968d9693d7d84ede388c5cabb1e8e7c1ec64c` for Python and `6557d8ba8056c86b0c6d0bff14ae3e35fd01a814f21db7ad3ca5cdc5d5a335b5` for Rust.
- The fixture uses a 100×32 PTY and one deterministic localhost Ollama stream with three independently released chunks and a completion marker. The previous benchmark tried to delete an unrelated four-character draft using a backspace sequence that left the draft in the frozen composer. It now measures the first four characters of the actual prompt and then submits the remainder. The sample file contains 11 alternating timed runs per binary after discarding the initial run, with six nonnegative values per run.

| Measurement | Python median / p95 | Rust median / p95 |
| --- | ---: | ---: |
| First frame | 3,641.62 / 3,903.88 ms | 4.76 / 6.83 ms |
| Draft edit | 30.83 / 35.80 ms | 0.43 / 0.79 ms |
| First streamed chunk | 60.96 / 71.59 ms | 23.75 / 25.16 ms |
| Middle streamed chunk | 52.39 / 69.17 ms | 32.23 / 32.62 ms |
| Last streamed chunk | 64.37 / 67.58 ms | 32.23 / 32.66 ms |
| Peak RSS | 125.78 / 126.42 MiB | 17.70 / 17.73 MiB |

- This run meets the stated startup, memory, draft, and streamed latency thresholds for this workload on the current packages. The comparison on the final parity build and an equivalent packaged warm listing at 10,000 logs remain open.

### Inline connection input validation and retries

- The terminal connection prompts now clear invalid input and allow three attempts per field. Keys remove whitespace before validation; required keys reject an empty value, and nonempty keys reject invalid lengths with the frozen Python messages. Base URLs accept a configured default, remove trailing slashes, and retain the existing checks against credentials, queries, and fragments. Exhausting attempts closes the prompt without saving or starting provider discovery.
- Linux x86_64 release PTY fixture `python3 scripts/check-rust-terminal.py target/release/eirene` passed. It covers a short key followed by a masked, whitespace-containing paste, all three invalid key attempts, malformed URL retry, and successful discovery and configuration afterward. It checks that the saved config stays byte-identical across rejection and cancellation.
- Ran `python3 scripts/compare-terminal-cells.py --python /home/s3p/Projects/Eirene/.venv/bin/python --reference /tmp/tmp.B7xDl7mqXY/reference --rust target/release/eirene --output OUT --cols 80 --rows 32 --theme THEME --menu connect-saved --report-only` for Default and Solarized Dark against frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. The fixture selects Replace, submits a short key, types a masked key, and cancels. The retry, masked-input, and cancellation frames retained only the 19 startup cell differences in both themes. Cursor fields matched. Captures are under `/tmp/tmp.Ma4nauX8IH`. The comparison does not expose SGR 2 intensity.
- `cargo test --offline -q` passed 34 tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --release --offline`, formatting, Python syntax compilation, and `git diff --check` passed. Provider-side validation, remaining provider setup flows, and exact URL-warning captures are still open.

### llama.cpp terminal connection setup

- Terminal `/connect llamacpp` now opens the URL and optional key prompts for a fresh connection. A saved key still opens the saved-key actions. Force replacement opens setup, with `http://localhost:9931/v1` or the previously saved URL as the default. The headless llama.cpp URL fallback uses the same default.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` passed. The curl fixture confirmed that force replacement, an explicit URL with a trailing slash, and an empty optional key issued a discovery request to the normalized URL without an authorization header. Cancelling model selection preserved the configuration bytes. The existing headless llama.cpp request check also passed.
- Ran `python3 scripts/compare-terminal-cells.py --python /home/s3p/Projects/Eirene/.venv/bin/python --reference /tmp/tmp.B7xDl7mqXY/reference --rust target/release/eirene --output OUT --cols 80 --rows 32 --theme THEME --menu connect-url --report-only` for Default and Solarized Dark at frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. The initial URL and invalid-URL retry frames retained only the 19 startup cell differences and matching cursor fields in each theme. The long optional-key hint wrapped at different words and moved the reported cursor, with 51 differing cells. After cancellation Python retained the extra composer row in this capture, while Rust restored its one-row composer, with 181 differing cells. Captures are under `/tmp/tmp.5v7Fq6UeiZ`.
- The paired fixture types the URL explicitly because the frozen Python composer ignored bare Enter at the URL placeholder. Rust retained its existing behavior of accepting the displayed default. Provider-side validation, multirow placeholder and cancellation layout, and complete saved-model dialogue parity remain open.
- `cargo test --offline -q` passed 34 tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --release --offline`, formatting, Python syntax compilation, and `git diff --check` passed.

### Long connection placeholder wrapping

- Connection placeholders now wrap within the space through the last terminal column. Editable drafts retain their composer width.
- On Linux x86_64, repeated the frozen Python `--menu connect-url --cols 80 --rows 32 --theme THEME --report-only` command above in Default and Solarized Dark. The optional llama.cpp key frame went from 51 differing cells to the 19 startup differences in each theme. The visible block caret matched. The hidden terminal cursor still differed by one row, and Python's retained extra composer row after cancellation still produced 181 differing cells. Captures are under `/tmp/tmp.qRHfPVcr54`.
- `cargo fmt --check`, `cargo test --offline -q` (34 tests), `cargo clippy --offline --all-targets -- -D warnings`, `cargo build --release --offline`, `python3 scripts/check-rust-terminal.py target/release/eirene`, and `git diff --check` passed.

### Composer layout after connection cancellation

- Escape from an empty wrapped connection prompt preserves the rendered composer height. The next key, paste, or resize releases that height so the regular composer can reflow. The capture now types a draft after cancelling and records both states.
- On Linux x86_64, repeated the frozen Python `--menu connect-url --cols COLS --rows 32 --theme THEME --report-only` command at 80 and 100 columns in Default and Solarized Dark. At 80×32, the cancellation frame went from 181 differing cells to the 19 startup differences in each theme, with matching cursor fields. Typing the next draft also left only the startup cell differences. The hidden terminal cursor still differed by one row in the optional-key and next-draft frames at 80 columns. At 100×32 all cursor fields matched and all differences fell in startup rows. Captures are under `/tmp/tmp.PCE2aAyQtj`.
- All 34 Rust tests, Clippy, offline release build, formatting, Python syntax compilation, Linux release PTY interaction suite, and `git diff --check` passed.

### Provider response during connection replacement

- A new or replacement credential now shows the provider-specific checking notice while its model catalog is fetched. A rejected request reports which provider declined it and leaves model selection closed. Ordinary catalog browsing keeps its existing notice and cancellation remains distinguishable from rejection.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` verified a forced OpenAI replacement using a synthetic key that the curl fixture echoed in a 401 error. The terminal showed the rejection without displaying the key or opening a model picker. The config remained byte-identical. The suite also exercised cancelling a pending Gemini check and successful replacement.
- `cargo test --offline -q` passed 34 tests. `cargo clippy --offline --all-targets -- -D warnings`, `cargo fmt --check`, the offline release build, Python syntax compilation, and `git diff --check` passed. This covers the catalog-based credential check. Provider-specific validation such as llama.cpp context probing and separate sign-in flows remain open.

### llama.cpp server context during connection validation

- Terminal replacement accepts a bare llama-server URL and resolves its model catalog through `/v1/models`. It reuses context from the selected catalog entry when the entry supplies both the context size and modality metadata. Otherwise it checks the server-root `/props` route for the first listed model with `autoload=false`. Missing optional metadata leaves model selection available, and cancellation stops the request.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` passed. The curl fixture entered a bare server URL, returned one model without context metadata, then returned 24,576 tokens from `/props?model=llama-test&autoload=false`. The requests used the expected paths without authorization for an empty optional key. The terminal displayed the context and cancelling the picker preserved the saved config.
- The Rust context notice is added during validation. Frozen Python includes the context in its success message after selection. Modern catalog metadata, model aliases and wire IDs, the metadata error and cancellation paths, and paired model-selection visuals still need fixture coverage.
- The frozen reference resolved to `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. `cargo test --offline -q` passed 34 tests. Clippy with warnings denied, offline release build, formatting, Python syntax compilation, and `git diff --check` passed.

### llama.cpp connection confirmation

- The llama.cpp validation result now travels with model selection. A confirmed model displays the checked model count and, when available, the comma-grouped context size in the connection success message after saving. Cancelling leaves the saved connection intact and emits no success message. Ordinary model changes keep their existing notices.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` covered both llama.cpp catalog forms. The older-server fixture confirmed the no-autoload `/props` request and cancelled without a config write. The modern fixture returned context and modalities in `/v1/models`, verified that Rust skipped `/props`, and confirmed that selecting `llama-fixture` saved the model and printed `connected to llama.cpp (1 model, 32,768-token context) using llama-fixture`. The existing headless llama.cpp fixture also passed.
- Against frozen reference `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`, the success message now carries the context at the same point in the flow. Paired model-selection and confirmation cells, aliases and wire IDs, and cancelled or failed metadata requests remain open.
- `cargo test --offline -q` passed 34 tests. Clippy with warnings denied, offline release build, formatting, Python syntax compilation, and `git diff --check` passed.

### llama.cpp GGUF paths and model selection

- The llama.cpp catalog displays and saves a unique GGUF filename while keeping distinct server IDs visible when filenames collide. Both slash styles are recognized. An exact catalog ID takes precedence over a shortened name. Context probing resolves the display name to the server ID. Prompt submission resolves a saved GGUF filename through the current catalog within the existing request deadline, including after process restart. If the catalog is unavailable it can still submit the configured model as supplied.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` served `/srv/models/llama-fixture.gguf` with 32,768-token catalog metadata. The terminal picker and saved config used `llama-fixture.gguf`. A later headless process sent the full path in the completion request and received the response. The earlier no-autoload context probe and cancellation fixture still passed.
- `cargo test --offline -q` passed 34 tests. Clippy with warnings denied, offline release build, formatting, Python syntax compilation, and `git diff --check` passed. Duplicate basename fixtures, catalog failures and deadlines for this lookup, and paired model-selection visuals against frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d` remain open.

### Ambiguous llama.cpp model filenames

- When the catalog contains more than one full model ID for a GGUF filename, discovery keeps both full IDs and a prompt using only that filename now returns an explicit ambiguity error before sending a completion request. Exact IDs retain priority. The frozen Python reference overwrites the basename mapping for duplicate entries. Rust retains access to both models and requires an explicit ID for this case.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` exercised a catalog containing POSIX and Windows paths for `duplicate.gguf` and a unique third filename. `--list-models llamacpp` returned both full duplicate IDs and shortened the unique one. The headless prompt using the duplicate basename failed with the expected message. The prior unique-name restart fixture passed.
- `cargo test --offline -q` passed 34 tests. `cargo clippy --offline --all-targets -- -D warnings`, offline release build, formatting, Python syntax compilation, and `git diff --check` passed. Catalog failure and deadline cases, and paired model-selection visuals against `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`, remain open.

### llama.cpp catalog lookup failure and deadline

- A GGUF basename lookup now receives the remaining prompt budget, capped at ten seconds. An exhausted budget stops before requesting a catalog or submitting a completion. A failed catalog request can still fall back to the configured model while time remains.
- The Linux x86_64 curl fixture adds two cases to `python3 scripts/check-rust-terminal.py target/release/eirene`. A 503 catalog response submits the configured `llama-fixture.gguf` basename and receives a reply. A slow catalog request verifies curl's remaining `--max-time`, consumes the one-second prompt budget, and checks that Rust reports the deadline without issuing a completion request.
- Both cases passed in the full release PTY suite. `cargo test --offline -q` passed 34 tests, and Clippy, the offline release build, formatting, Python syntax compilation, and `git diff --check` passed. The fixture uses simulated curl responses and does not measure live-server latency.

### Inline model picker

- Model catalogs now open above the composer while the transcript stays visible. The current model is shown with a separate hint. Existing keyboard filtering, mouse selection, and cancellation use the inline picker. Catalog notices identify the provider, and ordinary model confirmation includes the reference's check mark.
- On Linux x86_64, ran `python3 scripts/compare-terminal-cells.py --python /home/s3p/Projects/Eirene/.venv/bin/python --reference /tmp/tmp.B7xDl7mqXY/reference --rust target/release/eirene --output OUT --cols 80 --rows 32 --theme THEME --menu models --report-only` for Default and Solarized Dark against frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. The two-model localhost Ollama fixture opens `/model`, selects the other model with Down and Enter, and checks the saved config. The sandbox denied a loopback socket. Both captures completed with loopback permission.
- The initial Default implementation had 919 cell differences in the open frame and 68 after confirmation. The new open frame differs by 20 cells in each theme, all outside the picker. These are 19 welcome differences and the inactive composer cursor cell. The selected frame retains only the 19 welcome differences and both frames have matching terminal cursor fields. Captures are under `/tmp/tmp.qUWLF7IYaB`.
- `python3 scripts/check-rust-terminal.py target/release/eirene` passed, including filtering, scroll navigation, model selection, and cancellation without writes. All 34 Rust tests, Clippy, offline release build, formatting, Python syntax compilation, and `git diff --check` passed. Paired captures for large catalogs, filtering, resizing, and provider-specific confirmation remain open.

### Model picker filtering and cancellation

- Inline picker no-match and filter rows now use the muted theme foreground, with native dim in Default.
- On Linux x86_64, repeated the paired 80×32 `--menu models --report-only` command with loopback permission in Default and Solarized Dark against frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. The two-model Ollama fixture now also filters to a single match, filters to zero matches, and cancels while checking that the saved config stays unchanged.
- In both themes all cells inside the picker and all cursor fields matched in the tested states. The open and filtered frames retained 20 full-frame differences outside the picker. Confirmation and cancellation retained 19 welcome differences. Before the fix Solarized Dark had 61 full-frame differences for no match and 38 for one match. Captures are under `/tmp/tmp.WOhLKI4xN7`. The cell comparison does not expose native dim intensity.
- Linux release PTY interaction, all 34 Rust tests, Clippy, offline release build, formatting, Python syntax compilation, and `git diff --check` passed. Large catalogs and live resize remain open.

### Large model catalog and live resize

- On Linux x86_64, ran `python3 scripts/compare-terminal-cells.py --python /home/s3p/Projects/Eirene/.venv/bin/python --reference /tmp/tmp.B7xDl7mqXY/reference --rust target/release/eirene --output OUT --cols 80 --rows 32 --theme THEME --menu models-large --report-only` for Default and Solarized Dark against frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. The sandbox denied a loopback socket. Both captures subsequently completed with loopback permission.
- The 16-model Ollama fixture opened the ten-row window, wrapped from the first to the last item with Up, resized to 64×32 while the picker was open, and confirmed the selected item. Both applications saved `model-15`. Picker rows 14–26 and all cursor fields matched in both themes at both widths.
- Full-frame differences in Default/Solarized Dark were 143/145 cells before resize, 46/49 after resize, and 15/15 after confirmation. The differences while open were outside the picker, chiefly in the welcome area when the transcript viewport shrank. The inactive composer cursor cell also differed. Captures are under `/tmp/tmp.5KeTht5epM`.
- Python syntax compilation, `cargo fmt --check`, and `git diff --check` passed. This turn changed only the paired fixture and documentation. Tall picker transcript clipping and scrollbar rendering remain open.

### Welcome clipping behind tall pickers

- When an inline picker clips the welcome viewport, Rust now reserves the reference's scrollbar column in the welcome card and keeps the top viewport padding clear. Banner click coordinates follow the remaining visible art.
- On Linux x86_64, repeated the paired `--menu models-large --cols 80 --rows 32 --theme THEME --report-only` command with frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d` in Default and Solarized Dark. Open and keyboard-wrap differences fell from 143/145 to 32/32 cells in the full frames. After resizing to 64 columns, differences fell from 46/49 to 28/28. Picker cells and cursor fields continued to match. Captures are under `/tmp/tmp.bKv4fQebxS`.
- The same 80×32 Default paired command with `--menu connect` reduced the full provider-picker frame from 143 to 32 differing cells. The Ollama submenu held at 20. Captures are under `/tmp/tmp.RFmh8J4wjT`. Scrollbar drawing and existing welcome details remain open.
- All 34 Rust tests, Clippy, offline release build, formatting, Linux release PTY interaction suite, and `git diff --check` passed.

### Scrollbar behind tall inline pickers

- A clipped welcome viewport behind an inline picker now draws a proportional scrollbar at the bottom of its travel. The thumb uses eighth-cell blocks, the background uses the frozen theme's scrollbar colors, and closing or resizing the picker clears the old scrollbar.
- On Linux x86_64, repeated the paired `--menu models-large --cols 80 --rows 32 --theme THEME --report-only` command with frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d` in Default and Solarized Dark. The 12 scrollbar cells now match. Full-frame differences fell from 32 to 20 before resize and from 28 to 16 after resize to 64 columns, with matching picker cells and cursor fields. Confirmation returned to the 15 welcome differences. Captures are under `/tmp/tmp.GMCmv9Dajy`.
- All 34 Rust tests, Clippy, offline release build, formatting, Linux release PTY interaction suite, and `git diff --check` passed. General transcript scrollbar interaction and remaining welcome and composer cell differences are still open.
- A fresh Default 80×32 `--menu connect` comparison left 20 full-frame differences in each menu state. The paired `--effects` fixture still observed a banner click and snowfall movement. Each runtime's decoded banner-restored and snow-off frames matched its own startup frame byte for byte. Captures are under `/tmp/tmp.rXGtfYD3QU`.

### Populated usage after reopening

- The usage popup now colors its input/output progress bar with the frozen reference's three colors and highlights per-model names with the same emphasis as the metric values.
- On Linux x86_64, ran `python3 scripts/compare-terminal-cells.py --python /home/s3p/Projects/Eirene/.venv/bin/python --reference /tmp/tmp.B7xDl7mqXY/reference --rust target/release/eirene --output OUT --cols 80 --rows 32 --theme THEME --menu usage-live --report-only` for Default and Solarized Dark against frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. The fixture reopens a four-turn log, streams a deterministic Ollama reply, and opens `/usage`. Session IDs and single-digit uptime are normalized. Both runtimes showed 8 input tokens, 3 output tokens, 5 total turns, and 23 estimated context tokens.
- Every cell in the 48×14 popup region and all cursor fields matched in both themes. Full-frame differences were 147 in Default and 151 in Solarized Dark, outside the popup in the transcript and welcome area. Captures are under `/tmp/tmp.HPG1ajDfTS`. The decoder does not expose native dim intensity.
- All 34 Rust tests, Clippy, offline release build, formatting, Python syntax compilation, Linux release PTY interaction suite, and `git diff --check` passed. Provider quota rows, cached-token and priced-turn captures, and smaller popup wrapping remain open.

### Priced and cached usage

- On Linux x86_64, ran `python3 scripts/compare-terminal-cells.py --python /home/s3p/Projects/Eirene/.venv/bin/python --reference /tmp/tmp.B7xDl7mqXY/reference --rust target/release/eirene --output OUT --cols 80 --rows 32 --theme THEME --menu SCENARIO --report-only` for `usage-priced` and `usage-cached` in Default and Solarized Dark against frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`.
- Both fixtures reopen four saved turns, stream an 8-input/3-output turn from a loopback provider, and open the usage popup. The Ollama case applies input/output rates of $2.50/$5 per million and verifies $0.000035. The custom OpenAI-compatible SSE case returns three cached input tokens and applies $0.50 per million for them, verifying $0.000029. Session ID and single-digit uptime are normalized.
- Both popup regions matched in full, including the cached-input row, cost and cursor fields. Full-frame differences outside the popup were 146/144 for the priced fixture and 147/146 for the cached fixture in Default/Solarized Dark order. Captures are under `/tmp/tmp.kMFXg2Pqru`. The decoder does not expose native dim intensity.
- Python syntax compilation, formatting, and `git diff --check` passed. Production Rust was unchanged. Provider quota rows and switching fixtures remain open.

### DeepSeek account balance in terminal usage

- The terminal usage popup now fetches DeepSeek's balance without blocking the terminal. It adds available balance, granted credits, purchased credits, and the insufficient-balance notice where present. The request uses a five-second timeout and only sends credentials to the fixed HTTPS DeepSeek balance endpoint when the configured origin is eligible. Errors show an unavailable row without displaying the response or key.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` verified the authenticated request to `https://api.deepseek.com/user/balance`, the timeout argument, and the rendered grouped $1,234.50 balance and purchased credits after a deterministic DeepSeek turn.
- `cargo test --offline -q` passed 34 tests. Clippy, offline release build, formatting, Python syntax compilation, and `git diff --check` passed. Frozen Python uses decimal arithmetic for account money, while Rust currently formats finite floating-point values. Fractional cent edge cases, unavailable and alternate-origin fixtures, paired dashboard visuals, other providers, and rate-limit rows remain open.

### Kimi account balance and provider switching

- Kimi now shares the terminal account lookup and balance formatting with DeepSeek. The lookup sends the configured key only to the fixed HTTPS Moonshot balance endpoint when the configured origin is eligible. Successful responses display available balance, voucher credits, and cash balance.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` opened a DeepSeek dashboard, connected to a deterministic Kimi model, and reopened `/usage`. The curl fixture verified an authenticated request to `https://api.moonshot.ai/v1/users/me/balance` with a five-second timeout. The popup showed 19.25 USD, voucher credits, and cash balance without the DeepSeek section.
- The frozen reference resolved to `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. All 34 Rust tests, Clippy, offline release build, formatting, Python syntax compilation, and `git diff --check` passed. This checks account switching in one session. Exact decimal rounding, alternate origins, paired account captures, remaining quotas, and rate-limit rows remain open.

### Ollama Cloud account usage

- Ollama Cloud now displays included and purchased credits, session and weekly allowance, and eligible reset timestamps in `/usage`. Its authenticated balance lookup uses the fixed HTTPS `ollama.com` origin and a five-second timeout. Invalid reset strings are omitted.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` switched from Kimi to a simulated Ollama Cloud model and verified the bearer-authenticated `/api/balance` request, 8.00 of 20.00 USD included credits, a 75.5% session allowance, a valid reset timestamp, and 1.25 USD in purchased credits. The Kimi section did not appear in the Ollama Cloud popup.
- The frozen reference resolved to `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. All 34 Rust tests, Clippy, offline release build, formatting, Python syntax compilation, and `git diff --check` passed. This is a simulated provider fixture. Paired account captures, OpenRouter and Copilot quotas, and rate-limit rows remain open.

### OpenRouter account usage

- A custom OpenAI-compatible connection at the eligible HTTPS OpenRouter origin now displays account tier, key spend and budget, effective budget, reset time, and remaining daily free-model requests when supplied. The key lookup targets the fixed `https://openrouter.ai/api/v1/key` endpoint with a five-second timeout.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` switched from Ollama Cloud to a simulated OpenRouter model. The shim checked the authenticated lookup and rendered spend and budget rows. The popup was tall enough to require scrolling, and the fixture verified the bottom row showed 1,234 of 2,000 requests left after Down.
- Against frozen reference `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`, this covers the custom OpenAI setup. Copilot quotas, provider rate-limit rows, broader configured-origin selection, negative-origin fixtures, and paired account captures remain open. All 34 Rust tests, Clippy, offline release build, formatting, Python syntax compilation, and `git diff --check` passed.

### Account endpoint selection by configured origin

- The terminal now selects the balance parser and fixed HTTPS endpoint from the configured origin, as the frozen account lookup does. This allows custom connections at supported origins to show the corresponding account section. The lookup sends the configured key as a bearer token even when the completion protocol uses another authentication header. Unsupported origins do not start an account request.
- On Linux x86_64, `cargo test --offline -q` passed 35 tests. The origin fixture covers a supported mixed-case host with explicit port 443, a default provider URL, and rejection of HTTP, nonstandard ports, userinfo, trailing-dot hosts, and lookalike domains. `python3 scripts/check-rust-terminal.py target/release/eirene` reverified the four terminal account fixtures and provider switching.
- Clippy, offline release build, formatting, and `git diff --check` passed. Frozen reference `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d` remains the comparison baseline. Copilot quotas, rate-limit rows, decimal rounding and paired account captures remain open.

### Subscription-backed ChatGPT and GitHub Copilot text turns

- ChatGPT is exposed as `chatgpt-plan`, separate from the OpenAI API-key provider. Rust reuses the active account in the Python-compatible `EIRENE_HOME/chatgpt/auth.json`, checks its plan scopes, and refreshes expired grants under the existing account lock. The refresh form is sent on stdin and token responses are kept out of errors. The model catalog and streamed Responses requests use the fixed OpenAI resource. Text is deduplicated across delta, done, item, and completed events.
- GitHub Copilot is exposed as `copilot`. The Rust CLI uses an embedded adapter for the same pinned Python SDK as the frozen implementation. Discovery and streaming use the account already signed in through the Copilot CLI. The adapter rejects GitHub CLI fallback authentication and checks a saved Eirene login when present. Its temporary workspace has no Eirene tools, built-in tools, or MCP tools enabled. GitHub token overrides are stripped before starting the runtime.
- On Linux x86_64, `python3 scripts/check-rust-terminal.py target/release/eirene` verified both providers through terminal `/connect`, model selection and persistence, a streamed text turn with usage, and headless discovery and generation. The ChatGPT curl fixture checked an expired grant, atomic token rotation, the catalog visibility filter, the bearer header, the Responses request fields, and a reply split across delta and done events. The Copilot SDK fixture checked account lookup, runtime isolation settings, model selection, streaming and cached usage. An import and signature check against installed `github-copilot-sdk==1.0.35` passed. No live subscription request was sent.
- `cargo test --offline -q` passed 35 tests. `cargo clippy --offline --all-targets -- -D warnings`, offline release build, formatting, Python syntax compilation, and `git diff --check` passed. Initial ChatGPT browser sign-in currently uses the Python Eirene implementation. Copilot needs the SDK in a Python environment, selected with `EIRENE_COPILOT_PYTHON`. Native account management, subscription-specific reasoning and tools, and Copilot quotas remain open against frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`.

### Terminal side questions

- Rust now streams `/btw` into a floating, draggable window. The prompt stays available, the window closes with Escape or `[x]`, and long answers scroll. The side request uses the frozen side-question prompt, a read-only conversation snapshot, no tools, and a 2,048-token output ceiling. It can run during an active turn without acquiring the session write lock.
- On Linux x86_64, ran `python3 scripts/compare-terminal-cells.py --python /home/s3p/Projects/Eirene/.venv/bin/python --reference /tmp/tmp.B7xDl7mqXY/reference --rust target/release/eirene --output OUT --cols 80 --rows 32 --theme THEME --menu btw --report-only` for Default and Solarized Dark against frozen commit `31b82525ba77ba6f75b8ae1cd5faaa26c031f10d`. The popup cells and cursor matched in all seven captured frames, covering pending, three streamed updates, completion, drafting, and Escape. Each frame retained 19 existing welcome-cell differences. Captures are under `/tmp/tmp.6CoNEp5pdn`.
- The Linux PTY suite covered concurrent partial-answer context, the output ceiling, preservation of saved session bytes, and rendering an inline bold answer. Exact parity remains open for rich Markdown, selectable text, scrollbar visuals, and the full tool-activity snapshot.


### Interactive agent tool runtime

Rust registers Eirene’s Python tool catalog with the selected provider,
processes tool rounds and results, and renders live, expandable activity in the
terminal. The Python backend retains workspace containment, mode and approval
rules, edit previews, artifacts, and the implementations of the shared tools.
Headless prompts use the read-only plan policy and disable MCP. Attachment
ingestion, background process continuity across turns, and removal of the Python
runtime dependency remain open. Delegation needs a provider from the Python
registry. Provider wire formats are implemented in Rust, with Copilot using the
existing SDK bridge.

### Native routines and access commands

- On Unix, the terminal and headless slash commands for scheduling, routine review, access changes, and sandbox inspection dispatch to Rust.
- The native task runner shares Python task records, run history, and output paths. Registrations that invoke Python directly can be switched using **Update scheduler registration** in `/routines`.
- Run `python3 scripts/check-rust-routines.py target/debug/eirene` for the isolated Linux scheduler and provider fixture. Windows Task Scheduler, live OS scheduler delivery, and plugin or remote MCP parity remain open.


### Standalone Rust runtime

- Cargo embeds the companion images, font, and license from `assets/`. The Rust application builds from Cargo sources with the legacy `eirene/` package absent.
- Rust handles normal chat tools, approval decisions, managed commands, headless tool options, extension management, and attachments. ChatGPT browser authorization is native. Copilot uses the installed CLI over SDK protocol 3 or 4.
- Plugin marketplace management, updates, MCP browser OAuth with PKCE, Chromium automation, and language-server queries now have Rust entry points. Delegated specialist runs are read-only and execute concurrently in batches of up to four.
- Review commands use bounded Git evidence and force plan mode. Undo uses a session journal, verifies current file contents, and can import compatible legacy checkpoints. Shell side effects require manual verification.
- Plugin bundles and MCP commands can declare their own runtimes. Live OAuth, Chromium, installed language-server interoperability, and macOS Keychain access still require platform verification.
- The existing Python distribution workflow is separate from a Cargo build. Remove or replace that workflow when retiring the legacy Python package.
