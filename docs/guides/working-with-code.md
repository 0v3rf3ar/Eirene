# Working with code

[Documentation](../README.md) / Guides / Working with code

You describe what you want in ordinary language, and Eirene chooses the tools. This page
explains what those tools can do and how to get better results from them.

## Find code

```text
Find the code that displays "Login failed" and explain the path from the API response to that message.
```

Exact error text, a filename fragment, a symbol or a directory all narrow the search. Broad
searches normally skip generated and ignored directories, so name a hidden or ignored file
when it matters:

```text
Inspect the hidden configuration file .env.example. Do not read .env.
Search only src/auth for callers of authenticate.
```

Search results are limited in size. If a result says it was cut off, there may be more matches,
so narrow the directory or ask for the next range.

## Follow symbols

```text
Find the definition of InvoiceValidator and its callers. Explain which callers depend on its current return value.
```

Built-in navigation works from source text and needs no index. On its own it can be confused
by same-named symbols, generated code and dynamic calls.

### Language servers

When a language server for the project's language is already installed, Eirene uses it:

| Language | Server looked for |
| --- | --- |
| Python | `basedpyright-langserver`, `pyright-langserver`, `pylsp` |
| TypeScript, JavaScript | `typescript-language-server` |
| Go | `gopls` |
| Rust | `rust-analyzer` |
| C, C++ | `clangd` |

- **References** come from the server, so a method and a function that share a name are told
  apart, and a mention in a comment is not counted. Two definitions with one name are listed
  separately.
- **Diagnostics** are the server's type and semantic errors, not only syntax.
- **Symbol information** gives a name's type or signature, its documentation and where it is
  defined, without reading the whole file.

Eirene looks in the project's own `.venv` and `node_modules/.bin` first, then on `PATH`. It
never installs a server. A server starts the first time it is needed, stays for the session
and stops after ten idle minutes. Under [command isolation](running-commands.md) it sees the
workspace read-only and has no network. If no server is installed, or one fails, the same
requests fall back to text search and the syntax checks below; the result's last line names
the engine that answered.

Some limits:

- A server learns about edits Eirene makes with its file tools. Files changed by a shell
  command are picked up the next time the server opens them.
- Rust runs without build scripts, procedural macros or `cargo check`, because the workspace
  is read-only to the server.
- `typescript-language-server` needs a TypeScript version that ships `tsserver`
  (TypeScript 5 or 6).

For symbol-level edits such as renames, add the [Serena plugin](../extending/plugins/serena.md).

## Edit files

Eirene can create files and replace exact text. A change that spans several places or files is applied as one
all-or-nothing edit: if any replacement fails to match, or a write fails part-way, no file is left changed. Edits go
straight to your working tree and follow the [approval rules of your mode](modes-and-permissions.md#modes), and a multi-file edit is
approved once, with every diff shown together.

Name the behavior to preserve:

```text
Update the validation message in src/auth/login.ts. Preserve the existing error code and localization keys.
```

Nothing is rolled back automatically. Stopping a response, switching sessions or running
`/clear` all leave the edits in place, so review them in Git or with [`/diff`](terminal-interface.md#follow-what-eirene-is-doing).

## Check the result

With a [language server](#language-servers) installed, checking a file reports its type and
semantic errors. Without one, Eirene checks syntax with the tools you have installed:

| File type | Check |
| --- | --- |
| JSON | Parsed by Eirene. |
| Python | Compiled for syntax, without running it. |
| JavaScript | `node --check` |
| TypeScript, TSX | `tsc --noEmit`, using a root `tsconfig.json` when present. |
| C, C++ | `clang` or `gcc` with `-fsyntax-only`. |
| Go module | `go test -run ^$ ./...`, which compiles without running tests. |
| Rust (Cargo) | Offline `cargo check`, with a temporary target directory. |

If the tool is missing, Eirene reports the check as unsupported, which is not the same as passing.

These checks are fast but shallow. For real verification, ask for your project's own commands
and for a report of anything that could not run:

```text
Check this change with the project's type checker and auth tests. Report the commands you ran and any checks you could not run.
```

To have this happen on every task, put the commands in your
[project instructions](project-instructions.md). For a read-only second pass, use
[`/review`](code-review.md).
