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

Strict mode isolates model commands with the platform's kernel sandbox:
Linux uses Bubblewrap with user namespaces, macOS uses Seatbelt
(`sandbox-exec`) with a generated profile, and Windows uses an AppContainer snapshot and
a Job Object for process lifetime. The snapshot has a 1 GiB staging limit.
A failed launch is a failed command. There is no automatic retry on the
host.

- Windows workspace file tools operate separately from PowerShell. They
  reject parent traversal, alternate data streams, reparse points, files
  with multiple hard links and protected metadata. Use a trusted local
  project directory. Keep unrelated secrets and credentials outside it.
  File replacements are in-place and can be partial after an I/O failure.
- On Unix, workspace-write permits writes in the workspace. Developer shells
  get dedicated temporary storage and caches. The macOS profile grants no
  general write access to shared temporary directories. Read-only removes shell write access. Shell reads can reach
  other files the backend permits, including toolchains and user configuration.
  Choose a narrow workspace and keep unrelated secrets out of it.
- In the isolated backends eirene masks its data directory and selected credential paths in the shell
  profile. On Unix its native file tools also check the requested and resolved
  paths against the workspace and protected roots. Search skips symlink
  children. Direct reads and edits can follow an in-scope alias. Patches use
  direct workspace paths.
- The sandboxed command gets a filtered environment, including tool search
  paths, home, locale and relevant OS directories. The command can still read
  files available under its profile. Developer shells share
  normal networking. Use Strict or set `isolate_network` to true to block
  shell networking. Provider, browser and web tools have separate policies.
- Recognizable destructive or publishing commands receive permission checks.
  Shell analysis cannot identify every effect of arbitrary programs. An
  application with networking can transmit any data it can read. Keep
  sensitive data outside visible locations. GitHub read operations use a
  constrained host CLI invocation. Its output can include private data.

## Native MCP trust

An enabled, trusted local MCP server has your account's filesystem, network
and environment access across all profiles. Eirene cannot constrain what it
does internally. Trust is stored in user configuration and tied to the
workspace, source, name, definition and local launch files. These checks
cannot secure transitive dependencies, runtime downloads or files replaced
during startup. Avoid servers that load unreviewed workspace code.
Treat trust prompts for a changed server as a fresh security decision.

Existing configurations require explicit review. Plugin trust alone does
not authorize a server. Hooks retain their helper profile. Diagnostics and
tool discovery require native trust and enablement. Revocation blocks new
requests and terminates supervised stdio and SSE processes. It cannot undo
requests already sent or stop independently detached services. Plan and
read-only sessions block model MCP invocation.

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

## Command configuration and migration

Use `/sandbox` to inspect the effective profile, network policy, writable
storage and backend health. Select `--sandbox strict` or
`--sandbox developer` for a run. The separate `--sandbox danger-full-access`
option executes commands with host privileges. Never use it to recover
automatically from a failed sandbox launch.

In the user config.json, `sandbox_profile` accepts `strict` and `developer`.
A configured Strict profile takes precedence over a Developer request.
The legacy `isolate_network` setting still blocks shell networking when
true. Linux defaults to Developer. macOS Developer remains opt-in.

### Windows execution and trust

Windows defaults to **Strict**. An old `developer` setting, a command-line
profile or a network preference alone never grants native access. Run
`eirene --windows-native` from a Windows terminal to review the warning and
enable Native Developer for this user configuration (all projects), keep
Strict and revoke authorization, or cancel without saving. The consent is
versioned (`windows_native_consent`) in the user configuration; protect
that file like other trust settings. Headless runs and routines cannot grant
consent. They use the saved policy and reject approvals requiring interaction.
Read-only and offline requests continue through AppContainer. Use Strict for
untrusted projects. If AppContainer fails, the command fails; there is no
automatic native retry. Stop running processes before revoking access.

**Native Developer runs as you.** It uses the real directory without staging,
ACL changes or a workspace size limit. Windows PowerShell is the default;
`windows_shell` can select `pwsh`, `cmd`, a Git Bash executable or a custom
shell accepting `-c`. An explicit string array `arguments` selects direct
executable invocation. Each process starts suspended and is assigned to a
kill-on-close Windows Job Object before it runs. Managed background commands
retain the job until stopped or finished. Jobs manage lifetime, not access.
There is **no OS filesystem, registry, credential or network isolation**.
Localhost, servers, downloads and remote writes are possible. Built-in file
checks do not constrain an approved script, dependency, compiler or hook.

The runner constructs an allowlisted environment with user profile and SDK
locations, session-private executable temporary space and reusable caches.
Provider secrets and Eirene's GitHub credentials are not automatically
forwarded. This does not prevent reading local credential files, credential
managers or other host data. Explicit session overrides are visible to programs.
Do not put secrets in commands, arguments or session configuration.

Detected sensitive operations, external targets, compound commands and
unverifiable syntax can require exact approval even with wildcard allows.
When a relevant deny rule cannot be evaluated safely, opaque invocations
are denied. Approving an invocation authorizes its actual process, not just
the effects inferred from its arguments. Review changes in dependencies
before reusing approvals. `/sandbox` reports the active execution boundary.

For example, these user settings permit ordinary development, always
deny a matching push and ask before a particular agent runs deployment
commands. Replace the example session ID with a real one to set a
session-specific compiler flag.

```json
{
  "sandbox_profile": "developer",
  "permissions": [
    {"tool": "run_command", "pattern": "cargo test*", "action": "allow"},
    {"pattern": "git push*", "action": "deny"},
    {"agent": "builder", "pattern": "deploy *", "action": "ask"}
  ],
  "session_environment": {"session-id": {"CFLAGS": "-g"}}
}
```

Rules can also match `workspace` and `session`. A star matches any sequence
and a question mark matches one character. Windows comparisons ignore
case and normalize slashes. The last matching rule applies to each resource,
except that any explicit denial wins, including over saved approvals.
Command matching is heuristic. Kernel confinement remains necessary.
Session environment overrides apply inside writable Developer shells.
Do not store credentials in these overrides.

For authenticated GitHub inspection, use an explicit repository, for
example `gh run list -R OWNER/REPO` or
`gh run view ID -R OWNER/REPO --log-failed`. The broker handles only
specific foreground reads. It does not forward arbitrary options or
compound shell commands to an authenticated host shell.
