# Every feature in detail

This page describes everything the window does.

## The programs it runs

A session runs Claude Code, agy (Google's Antigravity CLI), opencode or Cursor's CLI
(`cursor-agent`); **New session** asks which. Warte offers only those on your PATH (Claude Code also where `CLAUDE_BIN` names it), as
its daemon finds them when the window connects: the others don't show in **New session**, **Clean
up sessions**, the usage panel or settings. Settings → Doctor shows where each was found.
Each is the same program you run in a terminal, with your rights, your sign-in and your
settings (`~/.claude`, `~/.gemini`, opencode's own). Warte adds no sandbox of its own, and
Claude Code's sandbox for its commands (bubblewrap) and Remote Control work as they do in a
terminal. Some features need what only one program offers; [agy, opencode and Cursor's
CLI](#agy-opencode-and-cursors-cli) lists what differs.

Claude in Chrome is on in a Claude Code session here when you turned it on by default
(`claudeInChromeDefaultEnabled` in `.claude.json`), as in the terminal: Warte passes `--chrome`,
since Claude Code doesn't follow that default in the mode Warte runs it in.

Warte keeps its own parts private. Only you can read its daemon's socket and its state files,
and it listens on the network only if you ask it to ([remote.md](remote.md)). Images are decoded
in a separate process, locked down on Linux (see [Images](#images)).

Earlier versions ran Claude Code in a sandbox, and those sessions kept their memory, plans, todos
and file history in `~/.local/state/warte/claude/<project>/`. Warte doesn't touch that folder,
so you can copy what you still need from it. Their transcripts are in `~/.claude` already.

## Trust before anything runs

![A cloned folder's hook, environment and MCP server, listed before anything runs](screenshots/trust.webp)

A folder's hooks, MCP servers and project instructions take effect the moment a session starts
there. In a terminal, Claude Code asks first whether you trust the folder, while `claude -p`,
agy and opencode don't. So the window asks instead, for any folder that neither you in a terminal
nor this window has trusted. For Claude Code, trusting a folder here records it in
`~/.claude.json` too, as the card says, since Claude Code applies a folder's own permission rules
only in a folder it counts as trusted. For a folder you trusted here before, a bar asks once
whether to trust it for Claude Code too; "Not for this folder" is kept.

It lists what the folder's `.claude/settings.json`, `.claude/settings.local.json`, `.mcp.json`,
`opencode.json`, `opencode.jsonc`, `.opencode/`, `.gemini/` and `AGENTS.md` would run or set:

- hooks, with what they do: the command they run, the URL they send to, the MCP tool they call,
  or that they ask a model;
- MCP servers, with their command lines;
- helpers and plugins, and plugin marketplaces;
- environment variables, by name;
- permission rules that let tools run without asking, other folders the session may work in,
  and the permission mode it starts in;
- every other setting, by name, since Claude Code has more settings than Warte reads.

A long list says how many entries it leaves out. The files are read without following links.
If a file can't be read, the window says so rather than leaving it out.

Claude Code and opencode can start without the folder's settings, this once. agy and Cursor's
CLI have no option to skip them, so a folder they work in is trusted first, also when another
session starts them with `start_session`.

## The conversation

- **Markdown is rendered:** headings, lists, tables, quotes, and code blocks with a copy button.
  Links open in your browser, bare `http://` and `https://` addresses among them.
  Text appears as Claude writes it.
- **Code is coloured** by its language, using bat's grammars in the window's own colours, a line at
  a time as it streams in, on a thread of its own: a long session opens, and the colours change,
  without the window waiting.
- **You can select and copy everything** with Ctrl+C, tool output included.
- **Your last message stays pinned** at the top while it is out of view, and the conversation
  scrolls under it. Click it to go back to it.

## Tool calls

- **Each call is a card** showing its command, file or query. An edit shows a diff. Output is
  folded, and you can copy it in full.
- **Two or more calls in a row fold into one line**, such as "Ran 1 command, read 2 files, edited
  main.rs". Click it to open the cards. While the calls run, the line shows the current step, and a
  failed call shows in red.
- **A call waiting for your permission is never folded away.**

## Permissions and questions

![An edit waiting for permission, its diff shown in full](screenshots/edit-permission.webp)

![Claude's questions as choices, with a code preview beside the selected one](screenshots/questions.webp)

- **Answering a request:** in Claude Code's own dialog words: Yes, No, "No, and tell Claude what
  to do differently" in the field below them, or a rule Claude Code suggests, such as "Yes, and
  don't ask again for npm test commands in ~/code/app". Where Claude Code offers no rule, neither
  does the window.
- **Guarding against misclicks:** the buttons respond only 0.7 seconds after a request appears.
  Every answer names the request it was given for, so a click can't answer a different request.
  The tool card shows exactly the input you approve.
- **Claude's questions (AskUserQuestion)** appear as choices. An option's preview, such as code or
  a mockup, shows beside them, and you can add notes to your answer.

## Plans

![A plan under review, with comments on two of its steps](screenshots/plan-review.webp)

When Claude presents a plan, it opens section by section. You can comment on any heading,
paragraph or single list item. Then choose:

- **Keep planning:** Claude gets each comment, quoted with the part it's about, and revises the
  plan.
- **Approve:** your comments go into the approved plan as notes under their parts. Claude receives
  it as an "Approved Plan (edited by user)".

A plan, or a Markdown file a tool wrote, opens over the window. Its buttons dock it beside the chat
or let it fill the window below the top bar. Drag its corner to size it; a double click on the
corner gives back its own size.

## Changes

![The changes view showing what the last turn edited, with per-line diffs and review marks](screenshots/changes.webp)

Before and after each turn, Warte's daemon looks at the session's folder, or at the worktree the
session works in. So it can show what the turn changed, whoever changed it. A line under each
turn says its number, how long it took and the tokens it sent and got, then what it changed
("2 files · +5 −0"). That, or **Changes** in the top bar, opens the view over the conversation:

- **Last turn, Since you looked, Whole session:** which changes it shows. "Since you looked"
  starts when you last closed the view.
- **Folders, Recent:** group files by folder, or list them by when they were last touched, newest
  first, so you can follow what an agent is editing. The view refreshes after each turn and keeps
  the file, diff and comment you were looking at unless that file changed again.
- **Who changed each file:** "Claude's edit" when Claude's Edit, Write or NotebookEdit tool named
  it in that turn; "by a command" when it changed in a turn without them, as a formatter or a
  script would change it; "between turns" when it changed outside any turn.
- **Mark reviewed:** the mark stays until the file changes again, then the file says "changed
  since". Press **Reviewed** again to take the mark off.
- **Comments:** comment on any line of a diff. **Send to Claude** sends them together, each with
  its file, its line's number and the line.

Files `.gitignore` names, `.git`, repositories and worktrees inside the folder, binary files and
files over 1 MiB are left out, and the view says how many. Only sessions Warte runs are looked
at, not those in a terminal. A turn the session starts by itself, for another session's message,
counts as a turn from Claude's first words. The snapshots are kept in
`~/.local/state/warte/changes/`, and those of a session nobody looked at for 30 days are deleted.

## Start page

![The start page with a pinned project, recent projects and a session waiting for you](screenshots/start.webp)

Opening `warten` without a folder opens the start page:

- **Needs you:** any running session across your projects waiting for permission, an answer, or
  a plan review sits at the top, so you can jump straight to it.
- **Open:** the sessions you have open, across projects, in the order you opened them. A session
  is open from the first prompt or `!` command you send in it until you close it with its **×**,
  which also ends its process if Warte runs it and no window shows it. It stays open when its
  process ends, after an hour idle or a restart: it then rests, running nothing, and opening it
  continues it.
- **Projects:** each project folder shows its name, path, active state, recent sessions, and the
  last sentence Claude wrote. Click a project to see all of its sessions, or click a recent
  session on the card to open it directly.
- **Pin, hide, remove:** a card's buttons pin it to the top, hide it until you show hidden
  projects, or remove it from Warte. Removing keeps the folder and its transcripts; it comes
  back when you open the folder again.
- **Filter:** type in the filter box, or press **Ctrl+K**, to narrow projects by name, path, or
  recent output.
- **New project…** (**Ctrl+N** on the start page) makes a new folder in your projects folder (you
  set it in Settings) and opens a new session in it.
  **Open a folder…** (**Ctrl+O** on the start page) lets you pick any recent folder, or type a
  path.

## Sessions

### The list and top bar

When you open a project, its **Project page** lists its sessions running now first, followed by
its earlier saved sessions, with a filter box and **New session here**. Inside a session, the
**top bar** shows where you are (**Projects** / project / session), any sessions waiting for you
across projects (**N need you**), your active worktree and git branch, the mode and model menus,
side-question and usage controls, the theme popover (**Auto / Dark / Light** plus Gruvbox, Plain,
Catppuccin, Tokyo Night, Rosé Pine, Everforest, Nord, Modus AAA, and Modus Colorblind), and
Settings. Something that fails inside a session shows in its conversation; on the start page or
a project page it shows a few seconds in the top bar.

A running session's row shows its title, then its state (needs you, working or idle), the name to
message it by, and its folder if that's a different one. The number of its running subagents
appears beside it.

- **States aren't told by colour alone:** a hand means it needs you, a dot that it's working, a ring
  that it's idle.
- **A session that needs you moves to the top.** The others keep their place.
- **Opening an earlier session** shows its transcript and continues it.
- **A cut-off title** shows in full when you hover over it.
- **A row's menu** (its **⋯** button, or a right click) copies the session's name, opens its folder
  or worktree in your file manager, and ends a session Warte runs. A session running in a
  terminal is ended there. For saved agy and opencode sessions, the menu also offers **Delete
  session…**, which asks for confirmation and removes the conversation through that program's own
  deletion path (`agy conversations clean` or opencode's ACP `session/delete`).
- **Older sessions fold after the ten most recent** while no filter is active; click the row at
  the bottom to unfold or fold them again, or type in the filter to search across all of them.
- **Clean up** on a project page starts a session for whichever program you pick, asks it to review
  the project's older sessions without touching running ones, proposes what to archive, compact or
  remove, and waits for your approval before running that program's own cleanup commands.
- **The session's title in the top bar** lists the project's running sessions; pick one to
  switch to it.
- **Ctrl+K inside a session** opens a quick switcher across every session in every project.
  **Alt+Left** (or **Alt+Up**) steps back to the project page, and from there to the start page.
- **N need you** in the top bar (or **Alt+N** from anywhere) opens an inline approval popover for
  other sessions waiting on permission, showing the command or file diff without leaving the
  session you're in. Clicking the command or diff preview switches to that session (or watches it
  if another window holds it). Plans, multi-option questions and terminal sessions open in their
  session instead.
- **New session** on a project page, inside a session, or with **Ctrl+N** asks whether to start
  Claude Code, Claude Code with the API key (when one is stored), agy, or opencode, whichever
  are installed.

### Sessions running elsewhere

You get a desktop notification when any session on the machine starts waiting for you. On Windows
it is a toast; for Windows to show it as Warte's, Warte registers its name for you under
`HKCU\Software\Classes\AppUserModelId\io.github.felintusun.warte`, which you can delete. A window
whose own session asks you something or finishes a turn while you are in another program asks for
your attention: Windows flashes its taskbar button, X11 and Wayland mark it urgent. Opening a
session that runs elsewhere, such as in a terminal, follows it live without touching it. From
there you can choose:

- **Go to its window:** focuses the terminal it runs in (niri only).
- **Continue here as a copy:** starts a copy in this window (`--resume --fork-session`), since two
  programs shouldn't drive one session.

### Sessions outlive their window

A session you've sent a prompt or a `!` command in keeps running when you switch to another
session or close the window, and so does one that is working or waiting for you. When you open it
again, from the list or with `--resume`, you see where it is: its transcript, then anything it
asked meanwhile, asked again. A session you only opened to read ends when you leave it, since its
transcript can continue it anyway. A session that isn't open in any window ends after an hour
without activity, or when you shut down Warte's daemon; it stays under **Open** on the start page
until you close it.

### Open in your editor

**Open in** in a session's top bar, or in a session's menu, opens the folder it works in, its
worktree if it has one, in your editor or IDE. Warte looks for VS Code (`code`), Cursor, Zed,
Sublime Text (`subl`), IntelliJ IDEA and RustRover on PATH as the window opens, and Settings →
Sessions lists those it found; it uses the first until you choose one. Another program can be named
in `config.toml`, by its path or its name on PATH:

```toml
editor = { other = "C:/Program Files/Notepad++/notepad++.exe" }
```

It gets the folder as its one argument. A window in a browser offers none.

### Rename

**Rename** in a Claude Code session's top bar, or `/rename`, names the session. Claude Code keeps
the name in the session's transcript, so the lists here, Claude Code's `/resume` and other
sessions messaging it all know it by that name. `/rename SP-2727 pinning` names it at once.

### Pop out

**Pop out** in a session's top bar moves the session to a window of its own, and the window you
were in goes to the session's project page. A session Warte runs is handed over as it is: the
new window takes it over where it was, with what it is doing. One running elsewhere is followed
there. The windows share one process, as they do with `--standalone`, where the sessions end with
the last window. Closing a popped-out window lets its session run on, listed under **Open**; Warte ends when its
last window closes.

### A name that stays the same

Other Claude Code sessions message a session by its name. Claude Code makes that name from the
process ID, so it changes every time the session restarts. Warte gives each session it starts a
name made from the session's ID and its folder instead, for example
`proud-moth-claude-but-sane-27`: an adjective and a noun from the `petname` word lists, the
folder's name, and two digits. Since the ID picks the words and digits, the name stays the same
however often the session restarts. Warte picks a new session's ID itself (`--session-id`), so
the name holds from the first start.

### Messages that wait to be let in

By default, each new sender's first message to an agy or opencode session waits until you let it
in. The session shows it on a card: let it in, turn it down, or let in that sender's messages
for the rest of the session. A message you turn down never reaches the agent, and its turn goes
on. A sender whose process matches no session record is marked as unverified and can't be allowed
for the rest of the session. In the settings you can let all messages come in without asking
instead.

An agy or opencode session can also ask your permission (via its `start_session` tool) to start
a new session of any installed program in the same repository. The new session and its parent
can message each other straight away, and a session started by another session can't start
further sessions. These limits are the tool's: a session that may run commands can start a
session in other ways, as far as its program lets it. Any child session started this way appears in the parent's running-tasks chip
with its program, live state and current step; clicking it follows its conversation live in the
read-only peek panel without leaving the parent session.

Messages to a Claude Code session follow Claude Code's own `crossSessionInbound` setting. By
default Claude Code holds a message from a session that bypasses permissions when yours asks, or
the other way round. A session Warte runs can't let a held message in, so the conversation says
that one is held, and why, and then that it expired.

## What runs beside the turn

A chip shows what Claude runs besides the current step, such as "2 agents, 1 command". Click it
for the list. You can stop each item, or all of them at once. If you stop the turn, these keep
running until you stop them here.

Click an item to follow it in the side panel. For a subagent, the panel shows what it was asked,
what it says, and each tool it calls. For a background command, it shows the end of the output.

## Side questions (`/btw`)

![A side question answered in a panel beside the conversation](screenshots/side-question.webp)

Type `/btw …`, or use the top bar's button, to ask a side question. Claude answers with the
conversation's context, without adding to the conversation or running tools.

Answers wait in a side panel, so the composer stays free. You can ask follow-ups, copy an answer,
put questions and answers into your draft, or branch them into a new session (titled
`btw: <question>`). You can fold the panel away; the top bar's button brings it back and shows when
an answer arrived meanwhile.

## Shell commands (`!`)

Start a message with `!` to run a shell command, as in the terminal. Claude Code runs it itself,
just like its own commands. The command shows as a card with its output, beside the conversation,
and you can keep sending prompts meanwhile. The command and its output go to Claude with your next
prompt, as in the terminal.

- One command runs at a time. Stop (Esc) stops it, and it stops Claude's turn too if one is
  running.
- While your draft starts with `!`, or the full-width `！` that Japanese and Chinese input methods
  type, the composer shows it in monospace and says what Enter will do.
- The `>_` button adds or removes the `!`.
- A draft that starts with a Markdown image (`![…](…)`) stays a normal message.

## Images

- **Pasting:** Ctrl+V in the composer attaches the clipboard's PNG, JPEG, GIF or WebP to your next
  message, shown as a thumbnail until you send it. A GIF or WebP is sent as a PNG; an animation
  as its first frame.
- **Scaling:** images are scaled to what the current models take: 2,576 px on the long edge, at most
  4,784 visual tokens. Their metadata is removed.
- **In the conversation:** images you sent show in your messages. Images a tool returned to Claude,
  such as a file it read or a screenshot, show in that tool's card, so you see what Claude saw. An
  image that can't be shown says why.
- **Decoding:** on Linux the window never decodes an image itself. A separate process does
  (`warten --decode-image` for pasting, `warten --show-image` for showing). Before it reads a byte,
  that process locks itself down: it can reach no file, socket or other process, it can't run new
  code, and its memory and time are limited. A crafted image can take over only that process.
  On Windows that process isn't locked down yet, and the window reads a pasted image's pixels
  itself, since Windows hands them over in a format of its own, and passes them on as a PNG.

## Worktrees

When a session works in a git worktree (`claude --worktree`, or the EnterWorktree tool), the top bar
shows the worktree's name and branch, and the session lists mark it. Click it to open the worktree
in this window.

## The composer

The text box sits at the bottom of the conversation. Its top line takes the accent colour while you
write.

Under the text you find:

- **The permission mode,** coloured by how much it lets through, **the model,** and with Claude
  Code **the effort** the model works at, from the levels it takes. Each has a menu that explains
  its choices. `/model` and `/effort` open the model and effort menus, as the terminal opens its
  pickers; `/effort high` sets the level at once. The effort you pick stays with the session when
  its process starts again.
- **What Claude is doing** while it works, such as "Retrying 3/10 · the API is overloaded". If an
  answer is due and Claude has said nothing for 30 seconds, it shows how long, such as "No answer
  for 41s".
- **How full the context is.**
- **One button** that sends, or stops while Claude works.

Typing:

- **Slash commands** that match what you type are listed. Up and Down choose one, Enter runs it,
  and → or Tab put it in your draft. A hint after the command shows what it takes, such as
  `[instructions]`, until you type more or press Esc.
- **Up** on the first line brings back your previous prompt in this session, and again for the one
  before. **Down** on the last line steps forward, and past the newest gives back what you were
  writing. Editing a recalled prompt makes it your draft.
- **Esc** with nothing written interrupts Claude.

Size:

- The box grows with its text. Drag its top edge to set your own height; it's kept, and a double
  click fits the box to the text again.
- One button makes it taller over the conversation, and another gives it the whole column, for
  long pastes.

## Usage

The top bar's usage chip shows your plan limits. Click it to see the usage details
(Claude Code's `/usage` and `/context`) over the workspace; account details live in Settings. The
limits are asked for again when one resets, so they don't wait for your next prompt.

When a turn stops because you've hit a usage limit, Warte continues it once the limit resets,
as Claude Code does in a terminal: it sends Claude Code's own "the limit has reset, continue"
prompt, 30 seconds after the reset. Until then the status bar says when. Esc or Stop cancels the
wait, and a prompt you send yourself replaces it. The wait is the daemon's, so the turn goes on
whether the session is open then or not: in another session, on the start page, or with the window
closed. A session waiting this way isn't ended for being idle. If the computer sleeps through the
reset, the turn goes on within a minute of it waking.

## Signing in

Claude Code's `/login` doesn't work in the mode Warte runs it in, although Claude Code suggests
it. When a turn fails because you aren't signed in, or when you type `/login`, the window shows
`claude auth login` to run in a terminal. "Try again" restarts Claude Code and sends the failed
message again.

When Google's API refuses an agy session's sign-in, the window offers the same. agy renews its
sign-in by itself, so "Try again" often works straight away. If it keeps failing, run `agy` in a
terminal and sign in when it asks.

**An Anthropic API key.** Paste a key from the Anthropic Console in Settings, and Warte keeps it
in your desktop's keyring (the Secret Service, or Windows' Credential Manager), not in a file. The New session menu then offers
"Claude Code with the API key…", which opens a dialog that says what it costs and lets you pick
the model before it starts. That session signs in with the key, billed by the token, and your
other sessions keep your own sign-in. Its top bar shows no plan limits, as it isn't on your
plan. Only Warte's daemon reads the key back, as it starts
such a session, and hands it to that one Claude Code process (`ANTHROPIC_API_KEY`). When you
continue a Claude Code session while a key is kept, Warte asks which of the two to use.

## The keyboard

- **Every control** can be reached with Tab and pressed with Enter or Space. A ring shows where the
  focus is.
- **Tab and Shift+Tab** stay within the area you're in: the top bar, the page (on Start or
  Project), the conversation, Claude's question together with the composer, or the side panel.
- **F6 and Shift+F6** move from one area to the next. **Ctrl+K** focuses the filter on Start or
  Project, and opens the session switcher inside a session. **Alt+N** opens or closes the inline
  approval popover when another session waits for you. **Alt+Left** or **Alt+Up** navigates
  back to the project or start page.
- **In a list of choices** (a menu, the themes, the settings pages, the programs in New session,
  the recent folders) Up and Down move through it. The **Menu** key or **Shift+F10** on a
  session's row opens its menu.
- **In the conversation,** the arrow keys, Page Up, Page Down, Home and End scroll.
- **When a session asks for permission,** focus enters the prompt card safely (never directly on
  Allow, so a stray Enter won't approve anything), unless you're writing a draft. Press **Tab** (or
  **Right**) to move onto Allow, **Tab** or **Left**/**Right** across the action buttons, and
  **Enter** or **Space** once the 0.7-second guard arms. For Claude's questions, Up and Down move
  through the options, Space picks one, Enter advances or submits, and Left/Right move between
  questions.

## Settings

The gear in the top bar, or Ctrl+,, opens the settings over the workspace. Drag their corner to
make them larger, or let them fill the window with the button beside Close; the size stays while
the window runs. Each change takes
effect at once and is kept in `~/.config/warte/config.toml`, which you can also edit by hand:
Warte changes only the key you changed and keeps your comments. The file holds only what differs
from the defaults: a key set back to its default leaves it. What Warte keeps for itself
(folders opened, pinned, hidden or trusted, the composer's height) is in
`~/.local/state/warte/state.json`.

How the window looks and behaves is kept on the machine the window runs on, also when it reaches
another machine's wartend: text size, colours, dark or light, the send key, Han text,
notifications, speech, the editor and how projects are sorted. The rest is kept by the wartend
it reaches. The page in a browser keeps them in that browser. A change, also one you make by hand in `config.toml`, reaches every open window at
once.

A window on another machine names it in the top bar and the title. The colours you choose there
are that machine's, so you see at a glance where you are; **Use your usual** in the colour picker
takes them back. They are kept under the machine's name:

```toml
[servers.desktop]
look = "nord"
```

The settings are in six tabs:

- **Input:** Enter sends, or Ctrl+Enter does, if you'd rather Enter started a new line; text size
  (zoom, 70% to 200%, also with Ctrl+=, Ctrl+- and Ctrl+0); and the
  language of text in Han characters alone: Chinese, Japanese and Korean draw many Han characters
  differently, so a message with kana is set as Japanese and one with Hangul as Korean, and here
  you choose how a message in Han characters alone is set.
- **Programs:** each program's own default model and mode, read from and written to its own
  settings file (`~/.claude/settings.json`, `~/.gemini/antigravity-cli/settings.json`, or
  `~/.config/opencode/opencode.json`), with the available models and modes asked from each program
  at runtime. Warte changes only the key you changed and keeps the rest of the file as you wrote
  it, comments too. Terminal sessions use the same defaults.
- **Sessions:** whether desktop notifications fire when another session starts waiting for you,
  whether messages from other sessions come in at once or wait until you let each
  new sender in (see [Messages that wait to be let in](#messages-that-wait-to-be-let-in)), the
  editor folders open in (see [Open in your editor](#open-in-your-editor)), and the folder
  **New project…** makes new projects in.
- **Account:** your Claude Code sign-in details, and an Anthropic API key to store in your
  keyring or remove.
- **Daemon:** shut down Warte's daemon. It runs the sessions of every window, and a newly
  installed Warte takes over only after it shuts down. Shutting it down ends every session in
  every window; you can continue them from their project in the next window you open.
- **Doctor:** what Warte finds, looked for again each time you open the tab: the wartend that
  runs, where its daemon finds Claude Code, agy and opencode, where this window found each
  editor, and where `config.toml` and `state.json` are. **Open config.toml** opens it in your
  editor, from a window on the daemon's machine.

## agy, opencode and Cursor's CLI

`warten --backend agy DIR`, `--backend opencode` or `--backend cursor` runs that program instead
of Claude Code. In the window, **New session here**,
**New session**, or **Ctrl+N** inside a project or session asks whether to start Claude Code, agy,
opencode or Cursor's CLI (on the start page, **Ctrl+N** opens New project). The window shows their sessions
like Claude Code's: streamed text and thinking, tool cards, permission requests, and the model
menu from the program. A tool card shows a call as the program describes it: its own title for
the call, the files it works on, the change an edit makes, and what the call printed once the
program ends it. When the program asks before a call, the buttons are its own choices, in its
words: "Allow once", "Always allow" and "Reject" for opencode. The program goes on from your
choice as it would on its own, and the bar has no field for what to do instead, which the
program's protocol has no room for. Questions, to-do lists, subagents
and messages to other sessions show as Claude Code's do. A model you pick stays with its
program: a new session with another program starts with that program's default.

### agy

- **Messaging:** Claude Code sessions can message an agy session by its name. An agy session can
  message other sessions too; agy itself asks your permission before it sends.
- **Continuing:** agy sessions are listed on their project page, as agy lists them, and continue
  like Claude Code's. Warte reads their history from agy's own records and keeps no copy.
- **Modes:** the mode menu lists agy's own modes, by agy's names, with the one agy is in ticked.
  agy takes a mode as a turn starts. Switch during a turn, and the window says that agy uses the
  new mode from your next prompt. `--permission-mode` takes Claude Code's modes, so agy refuses it.
- **Questions:** agy's questions appear as Claude's do, as choices with room for an answer in
  your own words. Your answers go back as the form agy asked them in.
- **Subagents and swarms:** the subagents an agy session starts, and its swarm's workers, show
  among the session's background tasks, with the swarm's board as one more. Click one to follow
  it in the side panel, as you follow a Claude Code subagent. Warte reads them from agy's own
  records in `~/.gemini/antigravity-cli/brain/`. The list is brought up to date as agy's tool
  calls and turns end. A post to the board shows as a message to the board, and a member joining
  as an agent with its brief.
- **Usage:** the top bar's usage chip shows agy's own quotas, apart from Claude Code's limits.
  agy shares them among groups of models, and the chip shows those of the group your model is
  in. The usage details list every group's. Warte asks `agy -p /usage` when a session opens and
  as each turn ends.
- **Context:** how full the model's context is, as agy and opencode tell it, shows as it does for
  Claude Code.
- **Not available with agy:** shell commands (`!`), side questions (`/btw`), plan review
  comments, and the effort menu: agy names each model with its effort, so you pick it in the
  model menu.

### opencode

Warte runs `opencode acp` in the project. Its sessions list, continue and fork like Claude
Code's, with the models and modes opencode offers. A session's history is shown as opencode
replays it when the session opens; Warte keeps no copy. opencode doesn't report usage limits, and
it has no shell commands (`!`) or side questions (`/btw`).

On Windows a killed session ends every process its program started, Node behind opencode's and
Cursor's launchers included; one that ends by itself, also when Warte ends an idle session,
leaves what the program started on purpose, such as a dev server, running.

### Cursor's CLI

Warte runs `cursor-agent acp` in the project, as you signed in with `cursor-agent login`. Its
sessions list and continue like opencode's, with the models and modes it offers; a session's
history is shown as Cursor replays it, and Warte keeps no copy. Cursor keeps its default model in
its own `cli-config.json`, so Settings shows it without changing it. Its CLI deletes no chat:
**Clean up sessions** has it list and remove them, after you approve. It doesn't report usage
limits, can't fork a session, and has no shell commands (`!`) or side questions (`/btw`). Its own
questions and plans (`cursor/ask_question`, `cursor/create_plan`) aren't shown yet: Warte
answers that it doesn't serve them.

## Look

![The same conversation in light Gruvbox](screenshots/light.webp)

The window uses Gruvbox, dark or light as your desktop asks. A few colours are lifted to WCAG AA
contrast where Gruvbox's fall short; `ui/theme.slint` says which and why. The top bar's palette
button switches to a plain look instead: greys with a blue accent, also dark or light, at AA
contrast on every surface. Your choice is kept.

Text is set in Fira Sans and code in Fira Code. Where Fira isn't installed, your desktop's sans and
monospace fonts are used. Text has the size your desktop sets (GNOME's interface font and text
scaling, or KDE's), scaled for the screen.

- **Ctrl+=** and **Ctrl+-** zoom in 10% steps, and **Ctrl+0** resets. The zoom is kept.
- Controls and rows grow with the text. In a narrow window, the top bar trims extra labels and the
  side panel gives way first.

## Speech (opt-in)

Speech input and speech output are off by default. Turn either on in Settings → Speech.

- **Built-in sandboxed models (`warte-speech`):** On Linux, the local helper runs Kokoro-82M (Apache-2.0, text-to-speech in English, Japanese, Chinese, Spanish, French, Hindi, Italian, and Portuguese) and Whisper (MIT, speech-to-text across 99 languages, with 48 kHz stereo center-focus filtering, RNNoise denoising, and 30 s window chunking) inside a Landlock + seccomp sandbox with read-only access to the model folder and no network or socket access. Models are never downloaded implicitly when you speak or dictate: download or remove them explicitly from Settings → Speech (or via `warte-speech download` / `warte-speech remove`), where each file is fetched from `huggingface.co` and SHA-256 verified. To forbid model downloads altogether, set `allow_model_downloads = false` in `config.toml`.
- **Your own local setup:** Settings detects installed tools (`spd-say`, `espeak-ng`, `espeak`, macOS `say`, Windows Speech, `whisper-cli`, `whisper-cpp`, `whisper`) and always offers **Custom command** so you can plug in an existing local speech pipeline.
- **Dictation and topic priming:** Click the microphone button in the composer to record with a live waveform meter; transcribed text is appended to your draft and never sent on its own. You can pick a domain preset (such as Programming, Law, Medicine, or Finance) and set per-project lingo hints to improve recognition of specialized terms.
- **Agent replies in speech language:** Inside Speech output, turning on **Agent replies in this language** asks the model to answer in your chosen speech output language regardless of input language while keeping code, identifiers, file paths, and command output in their original form.

## The heron

Warte's mascot is a heron (`assets/heron.svg`). It stands beside a new session and greets it. It
flies off when the conversation begins, and flies in when you open a new session (`ui/heron.slint`,
with the wing beats in `assets/heron-wings-*.svg`). About once a minute it looks over its shoulder,
preens or flaps its wings, for a second or so (`assets/heron-looking-back.svg`,
`heron-preening-*.svg`, `heron-flapping-*.svg`). It's also the app's icon
(`assets/io.github.felintusun.warte.svg`, on Gruvbox's light background).
