<p align="center">
  <img src="img/eirene.svg" alt="eirene" width="160">
</p>

<h1 align="center">Eirene</h1>

<p align="center"><em>lightweight automation and coding AI agent</em></p>

<p align="center">
  <a href="https://github.com/0v3rf3ar/eirene/releases/latest"><img src="https://img.shields.io/github/v/release/0v3rf3ar/Eirene?label=latest%20release&amp;sort=date" alt="Latest release"></a>
  <a href="https://github.com/0v3rf3ar/Eirene/releases/latest"><img src="https://img.shields.io/badge/platforms-Linux%20%7C%20macOS%20%7C%20Windows-blue" alt="Supported platforms: Linux, macOS, Windows"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache%202.0-green" alt="Apache License 2.0"></a>
  <a href="https://github.com/0v3rf3ar/eirene"><img src="https://img.shields.io/badge/repo-0v3rf3ar%2Feirene-lightgrey?logo=github" alt="repo"></a>
</p>

## Features

- Lightweight, with low token consumption through automatic context compaction
- Remote control of a session from a phone on a trusted network (`/rc`)
- Interactive HTML artifacts with a library viewer, revisions, and export
- Background sessions: `/bg` to detach, `eirene ls` and `eirene --resume ID` to reconnect
- Execution modes with approval control: Plan mode, read-only, and workspace-write permissions, macOS sandboxing
- Model providers: ChatGPT, GitHub Copilot, Ollama, Z.ai (GLM), MiniMax, Alibaba Cloud (Qwen), and custom OpenAI-compatible endpoints
- Plugins with marketplace support (`eirene plugin`, `/plugins`)

## Install

Linux and macOS (Bash):

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/0v3rf3ar/eirene/master/install.sh)
```

On Linux, the installer checks for OpenSSL 3, the GCC and C++ runtime libraries,
CA certificates, Bubblewrap and `xdg-open`. It installs missing dependencies
with the distribution’s package manager, using `sudo` or `doas` when needed.
It leaves kernel and sandbox settings unchanged.

Linux releases cover x86-64 and ARM64 with either glibc or musl. Alpine uses
the native musl archive with shared OpenSSL 3 and the bundled Copilot runtime.
No glibc compatibility layer is required. On a minimal Alpine installation,
run `apk add bash curl` as root before using the Bash installer.
For runtime packages alone, run `bash install.sh --install-dependencies`.

### Windows

Download the **Windows-amd64 MSI** for Intel or AMD PCs, or the **Windows-arm64 MSI**
for ARM PCs from [Releases](https://github.com/0v3rf3ar/Eirene/releases).
Close existing Eirene sessions and double-click the MSI. Setup installs for
your account under `%LOCALAPPDATA%\Programs\eirene`, updates PATH and creates an Eirene folder in Start
with **Eirene**, **Update Eirene** and **Uninstall Eirene** shortcuts. Open a new terminal afterward.

| Action | Command |
| --- | --- |
| Check for updates | `eirene update check` |
| Download and open Windows Setup | `eirene update` or `/update` inside Eirene |
| Remove the installation | `eirene uninstall` or Windows Settings → Apps → Installed apps |

Save your work and exit Eirene in every terminal when Setup asks. Click Retry
to continue. Uninstall leaves your settings and conversations in place.
If an older copy lives in a custom folder, check `where.exe eirene` and remove
the obsolete PATH entry after installing.

#### Build without a release

In GitHub Actions, open **Windows runtime**, choose **Run workflow**, select
your branch and leave the installer option checked. Each successful Windows
job uploads an artifact with a tested MSI, a portable ZIP and `SHA256SUMS`.
Download the artifacts from the run summary. This creates no tag or release.

For a local build on Windows, install Rust with the MSVC toolchain, Visual Studio
C++ Build Tools and the .NET SDK. Run this in PowerShell from the repository root.

```powershell
./installer/package.ps1
```

The script installs WiX and its UI extension and builds for the native Rust
architecture. Find the files in `target/packages/Windows-<arch>/<version>/`.
Run the MSI manually to try it. The updater only discovers published releases.

Windows runs sandboxed PowerShell commands and stdio MCP servers in an
AppContainer. Run `/sandbox` to check isolation or `eirene doctor --live-mcp`
to check enabled servers. Sandboxed processes see a private copy of the
workspace and configured path grants, limited to 1 GiB in total. Use relative
paths. Changes to writable files are applied when the process exits, so
long-running servers do not see live workspace edits. Forced termination can
discard pending edits. Protected metadata and credentials are excluded.
Use a native executable such as `node.exe` with a script argument for stdio
MCP. Enable network access only for servers that need it.

On Windows, `/ps` manages running commands. Detached sessions (`/bg`) and
scheduled routines (`/schedule` and `/routines`) are Unix-only.

## Bundled Copilot runtime

Linux, Windows and macOS builds include the native Copilot library. On first
Copilot use, Eirene extracts it under `copilot-runtime` in its data directory
and verifies the files before loading them. No CLI installation or runtime
download is needed. You can remove this cache while Eirene is closed.

Source builds require `curl` to fetch the target archive. For offline builds,
set `EIRENE_COPILOT_ARCHIVE` to the local `github-copilot-<version>-<platform>.tgz`.
The build checks its SHA-256 against `assets/copilot-runtime.txt`, which must
be updated with the SDK's `cli-version-in-process.txt` when upgrading.

## Usage

```sh
eirene -C ./my-project
```

`/connect` selects a provider. `/help` or F1 lists commands.

For Z.ai, use `/connect zai` for the standard API or `/connect zai-coding` for the GLM Coding Plan. Enter your [Z.ai API key](https://z.ai/manage-apikey/apikey-list) when prompted, then select a model.

Use `/connect minimax` for the MiniMax global API or `/connect alibaba` for Qwen. For Alibaba, press Enter to use the Singapore DashScope endpoint or paste the OpenAI-compatible base URL from your Model Studio workspace, including `/compatible-mode/v1`. Use a key from the same region.

Qwen4 requests use automatic cache breakpoints with the provider’s default lifetime. Cache writes may incur charges. Other models use provider-managed caching. Eirene reports cache reads when the API returns token counts.

A tag like `v0.1.0` runs the release workflow, which builds all platform archives and `SHA256SUMS`.

[Security policy](SECURITY.md) · [Apache 2.0 license](LICENSE)
