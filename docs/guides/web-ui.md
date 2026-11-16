# Web interface

[Documentation](../README.md) / Guides / Web interface

`/webui` opens Eirene in your browser. It is the same agent, tools, approvals and sandbox as the terminal, with
every session in a list on the left, like a chat app, and a layout that works on a phone or tablet.

```text
/webui
```

Eirene picks a free port (from 8470, or any free one), starts a server, prints the address and opens your browser.
To choose the port yourself:

```text
/webui 9000
/webui status
/webui stop
```

The server stops when you quit Eirene.

## Who can reach it

The interface is for you alone, and is built so a web page or another user on the machine cannot reach it:

- **This computer only.** It listens on `127.0.0.1`, never on your network. To use it from another device, forward the
  port yourself, for example `ssh -L 8470:localhost:8470 your-server`.
- **A private link.** The address Eirene prints starts with five random hex digits (`/3fa9c/`) and ends in `#t=…`, both made fresh each time. Any other path, including the bare port, answers 404, and every request needs the key,
  and it is kept in the part of the link that is never sent to the server or written in a log. Opening the page
  without it shows a locked screen.
- **Only its own name.** Requests that arrive under another host name are refused, which defeats pages that try to
  reach a local server through DNS tricks, and requests from other sites are refused too.
- **Nothing loaded from outside.** The page has no external scripts, fonts or images (its Geist, Geist Mono and JetBrains Mono fonts are served by Eirene itself, under the SIL Open Font License), and its content policy allows
  nothing else.

Treat the link like a password: anyone who has it can use Eirene as you, in your folders.

## The layout

| Area | What it shows |
| --- | --- |
| Left | A toggle between this folder and all folders, a search box under it, and every saved session, grouped Today, Yesterday and so on. A dot marks a session that is working or waiting for you. The round **+** button floating at the bottom starts a new session, and the folder you are working in is written below it. Hide the panel with the button at the top left, or Ctrl+B, on any screen. |
| Top | Eirene's face and name, the session and how many tool calls it has made, **Export**, **Settings**, and the connection: *connected*, *working*, *reconnecting* or *offline*. |
| Middle | The conversation. Your messages sit in a grey bar with a `❯`. Eirene's replies carry her name and face, a coloured edge and a tinted background, so the two are never confused. Between them: the model's thinking, each tool call with its result, diffs of every edit, and formatted text with highlighted code. |
| Bottom | The input, the mode, and a footer with the git branch and files changed (only in a project's own git repository), how full the context is and the cost. |

Each session keeps running when you switch away, or close the tab. Reload the page and a turn that is still working
picks up where it is. The session open in the terminal shows in the list with a house mark and is shared live: what you
type in either place, and everything the agent does, appears in both, and an approval can be answered in either (the
first answer wins). Commands that are terminal-only, such as `/permissions`, are refused from the browser. The sessions
panel starts closed.

On a narrow screen the list becomes a drawer behind the menu button.

## Working in it

- **Type and press Enter** to send. Shift+Enter starts a new line, and the up arrow brings back earlier messages.
- **`/`** lists the same commands as the terminal, and runs them with the terminal's own code, so `/connect`, `/agents`,
  `/compact`, `/plan`, `/sessions`, `/mcp`, `/plugins`, `/review`, `/usage` and the rest behave the same: they say things in the
  conversation, and when they ask you to pick or type something a card appears above the input. A few belong to the
  terminal itself, and are listed with a *terminal* tag and the reason: `/exit`, `/restart`, `/update`, `/permissions` (full
  access can never be switched on from a browser), `/config` (open Settings here instead), and the terminal effects. Typing
  a key for `/connect` goes into the card and never into the conversation or its log.
- **`@`** completes a file in the session's folder.
- **Attach files** with the paperclip beside the input, by dropping them anywhere on the page, or by pasting a picture. They
  appear as chips above the input, each with an × to take it back, and go to the model with your next message, which can be
  empty when files are attached. Up to 10 files per message, each up to the
  [`max_attachment_bytes`](../reference/configuration.md) limit (20 MB by default, and 63 MB at most in the browser). Eirene reads them with the same
  `read_attachment` tool as in the terminal, and the files are kept in the
  [data directory](../reference/data-directory.md). A file cannot go with a `/` or `!` command.
- **`!`** at the start of the input switches to [shell mode](running-commands.md#run-a-command-yourself): the input turns
  red, Enter runs the command as you would in a terminal, and Eirene sees the result.
- **Shift+Tab** cycles the mode (manual, accept-edits, auto, plan), and clicking the mode does too.
- **Ctrl+C** or **Esc** stops the turn that is running.
- **Ctrl+K** starts a new session, **Ctrl+B** shows or hides the list and **Ctrl+T** opens the themes.

### Approvals

When a tool needs your say-so, a card appears above the input with what it wants to do. For a change, the diff is
already in the conversation above it. Press **y** to allow, **a** to always allow that kind of action for the session,
or **n** to deny. A question from the model appears the same way, with its options and a field for your own answer.
The page title shows *waiting* while anything is waiting, so you can find the tab.

Approvals follow the mode, exactly as in the terminal. A session started here is always sandboxed: full access cannot be
switched on from the browser, and a one-response grant for one session never affects another.

### Models, themes and sessions

The model button in the footer lists your saved connections and their models, and switches the model for that session.
`/connect` works from the page too.

The page wears your Eirene theme. The theme is the one in your config file, so changing it here changes the terminal's too,
and the other way round. The default theme is black and white. The theme button offers every [Eirene theme](appearance.md#themes).

Use the **⋯** on a session to rename, export or delete it. Deleting removes the history from this computer.

### Export

The download button at the top exports the open chat, as Markdown to read or as JSON that `/sessions import` can load back.
The same two choices are in each session's **⋯** menu.

### Settings

The gear opens the settings you are most likely to want: your theme, the mode new sessions start in, the limits for a turn
and a command, fast mode, when to compact the context, the local-model profile and the provider's timeouts. They are the
settings in your [config file](../reference/configuration.md), with the same limits, and a change is saved to it at once. It
also holds two preferences for this page only: whether to show the model's thinking and whether tool output opens by default.
Settings that weaken the sandbox are not offered here.

## What differs from the terminal

- A few commands need the terminal and say so (above). Everything else works in both.
- Your terminal's conversation and the browser's are separate agents. They share your settings at the moment a session
  is opened, so a connection added later in the terminal appears in sessions opened afterwards.
