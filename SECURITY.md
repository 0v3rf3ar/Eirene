# Security Policy

Security fixes are made against the latest release of eirene.

If you find a security problem, please do not open a public issue. Use **Report a
vulnerability** under the repository's **Security** tab so the details stay private
until a fix is available.

Include the eirene version, operating system, a short description of the impact,
and enough steps to reproduce the issue. Remove API keys, tokens, and other private
information before sending the report.

Issues involving unapproved file access, command execution, or credential exposure
are in scope. Problems in third-party model providers or external command-line tools
should be reported to those projects.

## Rust command runtime

eirene isolates model commands itself with the platform's kernel sandbox:
Linux uses Bubblewrap with user namespaces, macOS uses Seatbelt
(`sandbox-exec`) with a generated profile, and Windows has no isolated
PowerShell backend. On Windows, model commands require one-time host
approval or explicit full access. A Windows Job Object manages process
lifetime and leaves filesystem and network permissions unchanged.
A failed launch is a failed command. There is no automatic retry on the
host.

- Windows workspace file tools operate separately from PowerShell. They
  reject parent traversal, alternate data streams, reparse points, files
  with multiple hard links and protected metadata. Use a trusted local
  project directory. Keep unrelated secrets and credentials outside it.
  File replacements are in-place and can be partial after an I/O failure.
- On Unix, workspace-write permits writes in the workspace. Linux also
  provides temporary paths. The macOS profile grants no general write
  access to shared temporary directories. Read-only removes shell write access. Shell reads can reach
  other files the backend permits, including toolchains and user configuration.
  Choose a narrow workspace and keep unrelated secrets out of it.
- eirene masks its data directory and selected credential paths in the shell
  profile. On Unix its native file tools also check the requested and resolved
  paths against the workspace and protected roots. Search skips symlink
  children. Direct reads and edits can follow an in-scope alias. Patches use
  direct workspace paths.
- The sandboxed command gets a filtered environment, including tool search
  paths, home, locale and relevant OS directories. The command can still read
  files available under its profile. Shell networking is isolated by default.
- Hooks and MCP subprocesses use a separate helper profile on Unix. Explicit
  MCP grants can include paths, environment values and network access. Browser,
  web and provider requests have separate application policies. Enabling a
  connector or trusting a plugin can disclose data to its configured service.

## Host access

Approving an escalation permits **one foreground command** to run with the
user account's host permissions. Inspect the whole command, including scripts,
subcommands and redirections. Subsequent tools retain their original scope.
Escalation requires an interactive approval and cannot be granted by an
answer to a question, a plan-mode task, or a headless model call.

On Unix, `/permissions full-access` explicitly changes access for the current
process. Commands can run on the host and ordinary file tools can access
paths outside the workspace. Mode approvals still apply and Plan remains
read-only. A headless invocation can also explicitly select full access.
Returning to sandboxed permissions cannot reverse effects already performed.

A `!command` entered by the user runs on the host independently of model
permissions. The session can include its command, status and output, which
can reach the model in later requests. Avoid printing secrets.
