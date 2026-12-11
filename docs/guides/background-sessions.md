# Background sessions

[Documentation](../README.md) / Guides / Background sessions

`/bg` closes Eirene's window and gives you your shell back, while Eirene itself keeps running. It is the
same detach you get from `screen` or `tmux`: nothing is stopped or restarted, so a response that is
being written keeps being written, and the commands it started keep running. Use it for long jobs when
you want your terminal for something else.

## Send a session to the background

```text
/bg
```

Your terminal goes back to how it was before you started Eirene, and your shell prompt returns.
Eirene writes nothing into the terminal; use `eirene ls` to see the session and its id.

It is the same program, with the same session, model, mode and settings. Only the terminal is gone.
Use [remote control](web-ui.md) to pair a browser with the current session from the terminal.

Closing a terminal that Eirene is attached to has the same effect: the session carries on in the
background instead of ending.

## List them

```sh
eirene ls
```

It shows every session that is running, whether you have it open in a terminal or sent it to the
background, and what each one is doing right now. A session in the middle of an answer says so:

```text
  SESSION   STATE    WHERE       AGE  WORKSPACE        TASK
● 930a5ade  working  background   4m  ~/Projects/shop  Fix the checkout tests (edit_file src/cart.py)
○ 7c1e0b82  waiting  background  12m  ~/Projects/api   Update the client (needs your answer)
○ e41a09c3  idle     terminal     1h  ~/Projects/site  Rename the header

bring a background one back: eirene --resume SESSION
```

It works from any directory. `--background` lists only the sessions running without a terminal, and
`--json` is for scripts. A new window appears in the list once the session has something in it, and
leaves it when the window closes.

| State | Meaning |
| --- | --- |
| `working` | A response is being written or a command is running. The note says what. |
| `waiting` | It needs a permission or an answer from you and is paused until you get to it. |
| `idle` | It finished and is waiting for your next message. |
| `lost` | The program is gone without having said so, for example after a crash or a restart of the machine. The session is saved up to that point and opens normally with `--resume`. |

| Where | Meaning |
| --- | --- |
| `terminal` | A terminal has it open. |
| `background` | It is running without a terminal, after `/bg`. |

## Bring it back

```sh
eirene --resume SESSION
```

Copy the id from `eirene ls`. A unique start of it works too, from four characters. Your terminal is
handed to the running program, which repaints the screen exactly where it was: a reply that finished
while you were away is there, and one still being written carries on in front of you.

- It works from any directory and from any terminal, including another window or an SSH session.
- Only one terminal has a session at a time. If another terminal has it (`WHERE` says `terminal`),
  send it to the background there with `/bg` first.
- Quit with Ctrl+D as usual to end the session, or `/bg` again to send it away again.
- Resizing the window is passed on, so the screen redraws to fit.

## Permissions

Nothing changes while a session is in the background. It keeps its [mode](modes-and-permissions.md) and
its sandbox. If it needs an approval or an answer, it stops and shows `waiting` in `eirene ls`. The
question is on screen when you attach, and the work carries on once you answer it.

## Things to know

- **It ends if the machine stops.** The program is an ordinary process: a reboot or shutdown ends it, and
  on some systems logging out does too. For work that must survive that, use a [routine](../automation/routines.md).
  A session that was only idle for a day ends by itself; it is saved, so `--resume` opens it normally.
- **Terminal features follow the terminal.** The terminal type is updated when you attach. Things Eirene
  detects once at start, such as inline image support, keep what the first terminal had.
- **One program per session.** While a session is held by a running program, the session list and the
  web interface will not open it a second time.
- **Windows** has no terminal to detach from, so `/bg` is not available there.
- A record of each detached session is kept in `background/` in the [data directory](../reference/data-directory.md)
  while it runs.
