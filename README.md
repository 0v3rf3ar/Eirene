# Eirene 0.2.0

Eirene is a terminal coding agent that works in your project with the model you choose. It can read and edit files, run commands, review changes, and create interactive HTML artifacts. Execution modes control when Eirene asks for approval.

[Documentation](docs/README.md) · [Installation](docs/getting-started/installation.md) · [Release notes](docs/releases/0.2.0.md) · [Downloads](https://github.com/0v3rf3ar/Eirene/releases)

## Install

| Platform | Release builds | Default install directory |
| --- | --- | --- |
| Linux | AMD64 and ARM64, for glibc and musl | `~/.local/bin` |
| macOS | Intel and Apple Silicon | `~/.local/bin` |
| Windows | AMD64 and ARM64 | `%LOCALAPPDATA%\Programs\eirene` |

On Linux and macOS, run this in Bash.

```bash
bash <(curl -fsSL https://raw.githubusercontent.com/0v3rf3ar/Eirene/master/install.sh)
```

On Windows, run this in PowerShell.

```powershell
irm https://raw.githubusercontent.com/0v3rf3ar/Eirene/master/install.ps1 | iex
```

The installers select the matching archive and verify it against the release checksum manifest. See the [installation guide](docs/getting-started/installation.md) for prerequisites, version pinning, and updating your shell.

## Start a session

```sh
eirene --version
eirene --doctor
eirene -C ./my-project
```

Run `/connect` to choose a model provider and `/help` for available commands. Eirene prints a resume command when you leave a terminal session. Run `eirene --resume` to choose a saved session, or pass its ID to open it directly.

On Linux and macOS, `/rc` opens the remote-control pairing link for the current session. Open it on a phone on the same network and approve the device in Eirene. Use `/remote-control-setup` to configure the address, port, and URL path. The Windows build uses the Windows console interface. [Platform support](docs/platforms/platform-support.md) · [Remote control](docs/guides/terminal-interface.md#remote-control)

## Build from source

Install the stable Rust toolchain. Unix builds also need OpenSSL development headers and libraries. On Windows, install the Visual Studio C++ Build Tools and Windows SDK.

```sh
cargo test --locked
cargo build --locked --release
```

The executable is `target/release/eirene` on Unix and `target/release/eirene.exe` on Windows.

## Releases

A Git tag matching the Cargo version, such as `v0.2.0`, runs the release workflow. GitHub Actions tests and packages all eight platform builds, checks their executable formats, and publishes the archives, both installers, and `SHA256SUMS`.

See the [security policy](SECURITY.md) for reporting issues and the [Apache 2.0 license](LICENSE) for licensing.
