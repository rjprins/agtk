# agtk

My native GNOME workspace for running many coding agents at once.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/overview-dark.png">
  <img alt="agtk with seven agent sessions in two projects, a Claude session in the middle and its changes on the right" src="docs/screenshots/overview.png">
</picture>

agtk runs Claude Code, Codex, Gemini, Antigravity CLI and plain shells side by side in one window, grouped by project and git worktree. It shows which agent needs you and what each one changed. Every session keeps running when the window closes.

agtk is personal software. I built it for myself, together with the coding agents it runs, and it fits how I work: Arch Linux, GNOME on Wayland, Claude Code and Codex, Azure DevOps pull requests, and Emacs. It is not a product or a community project. There is no issue tracker and no roadmap, and I don't take pull requests.

If you want to use it, fork it and make it yours. When agtk starts with nothing open, it opens an agent in its own source code and asks what you want to know or change. See [Make it yours](#make-it-yours).

## Features

### See which agent needs you

- Every session shows a live state: busy, waiting for you, ready, or idle. See [Agent states](#agent-states).
- Switch the sidebar to Queue to see the sessions that wait on you, the one that waited longest first. Next, or `Ctrl+Shift+Space`, goes to it. Sessions whose pull request waits on reviewers stand apart until the PR has news. Park a session to pick it up later: its agent stops, and its row stays. See [Queue and parking](#queue-and-parking).
- Claude Code reports its state through hooks that agtk adds when it starts Claude. Codex, Gemini and Antigravity are read from the screen. You don't change any agent configuration.
- The status bar shows your Claude and Codex quota, with a graph of the week. For the selected session it shows the tokens, how full the context is, and the model and effort. Click the model or the effort to pick another one for Claude from a menu.
- Focus mode shows only the sessions you work on now. The others keep running, hidden. See [Focus mode](#focus-mode).
- Shelve a project you don't work on for now: its sessions stop, and all of it is out of sight. Bring it back, and it is as you left it. See [Shelving a project](#shelving-a-project).

### See what to do next in a project

- Open a project's board to see its tasks: a column per state of its ticket system, whose move each task is, and how much other work it holds up. Start an agent from a card, or go back to the one that worked on it. See [Board](#board).

### Run many agents without losing any

- Launch Claude, Codex, Gemini, Antigravity, a shell or any command in a project and worktree. Pick the model, the effort and the permission options in the launch dialog.
- Start an agent in a new worktree with a generated branch in one step. Removing a worktree saves uncommitted work and tags the branch first, so nothing is lost.
- Sessions keep running when the window closes, crashes or is rebuilt. agtk attaches to them again when it starts. After a reboot it offers to resume each conversation where it stopped.
- Resume any closed Claude or Codex conversation. The list shows what you asked, where it stopped and which files it changed.
- Fork a conversation into a second agent. Restart an agent in the same conversation to use a new Claude or Codex version. Idle Claude agents do this on their own after an update.
- Drag sessions to reorder them, or onto another project.
- Open more windows on the same sessions, for example one per monitor. See [More windows](#more-windows).

<p>
  <img alt="The launch dialog with Claude's model, effort and permission options" src="docs/screenshots/launch.png" width="49%">
  <img alt="The resume dialog with recent Claude and Codex conversations" src="docs/screenshots/resume.png" width="49%">
</p>

### Review what an agent changed

- The Changes sidebar shows staged, unstaged, untracked, branch and commit diffs of the session's worktree, with line counts. A branch is compared with origin's copy of its base branch.
- Review a whole group of diffs in one scroll, with unchanged lines folded away.
- Select text in a file, a diff or an agent's terminal and comment on it. The comment goes to the agent with the file, the lines and the text.
- Click a file path in the terminal to open it in the viewer at that line. `Ctrl+click` opens it in Emacs.
- The viewer renders Markdown, shows images, and goes to definitions and references in Python and TypeScript.
- The Files page lists every file in the worktree, or the most recently edited files first.

![A diff of the agent's work next to the Changes sidebar](docs/screenshots/changes.png)

### Read Claude as a conversation

- Switch a Claude session between its terminal and a reader: answers as prose, your prompts as bubbles, and tool calls folded into one line. Type in the box at the bottom to answer. See [Reader view](#reader-view).

![The reader view of a Claude session](docs/screenshots/reader.png)

### Go on from your phone

- Open the queue on your phone over Tailscale: answer what agents ask, read what Claude wrote and send it a message. It is off until you turn it on. See [On your phone](#on-your-phone).

### Keep an assistant in view

- Pin one session, such as your assistant, to the right sidebar. It stays in view next to any session you work in. See [Pinned session](#pinned-session).
- An assistant can post a daily brief over MCP: what waits for you, your day and your tasks. Click an item to mark it done, hide it, or mark it done with a comment for the assistant. See [Daily brief](#daily-brief).
- A script or the assistant can show a short message above the pinned session.

![An assistant pinned to the right sidebar under its daily brief, next to a diff](docs/screenshots/assistant.png)

### Work with pull requests (Azure DevOps)

- See the PRs that need you. Launch an agent on a PR's branch, or start a review in its own checkout. agtk can start a review on its own when a colleague's PR needs you.
- A session on a PR shows a PR bar: approval, unresolved comments, and its work item. Reply to a thread from agtk, or send a comment to the agent.
- The Updates page lists new comments, votes and merges on the PRs you take part in.
- An agent hears about failed builds, comments, votes and conflicts on its own PR without you passing them on.
- Go through the comments of an agent's review one by one: approve, edit or reject each. agtk posts the approved ones.
- When a reviewed PR is merged, agtk closes its review sessions and removes the checkout.

![The pull request dialog](docs/screenshots/pull-requests.png)

### Script it, or let agents drive it

- `agtkctl` and an MCP server control sessions, terminal text, diffs, worktrees, pull requests, the brief and screenshots of the window. Agents can start other agents, hear when they are done, and get messages from them. See [Managers](#managers). Both use a local socket. Nothing listens on the network.
- A state hook runs your command when an agent becomes ready or waiting. See [State hook](#state-hook).
- The installer adds the MCP server to Claude Code, Codex and Antigravity CLI.

### Native

- Built in Rust with GTK 4 and libadwaita. No Electron.
- Each session is a real VTE terminal with true color and search.
- `Ctrl+Scroll` sets the text size of the UI, the terminals and the viewer, each on its own.

## Make it yours

Paste this into Claude Code, Codex, or another coding agent:

```text
Make me my own copy of https://github.com/rjprins/agtk in a directory I can keep:
fork it with the GitHub CLI if I use it, or else clone it.
Before running anything, inspect the repository and its dependencies.
Look for suspicious or malicious behavior.
If it appears safe, install and run it.
```

agtk opens the first installed agent in this order: Claude Code, Codex, Antigravity CLI. The agent welcomes you and asks what you want to know or change. For example:

- "How do sessions keep running when I close the window?"
- "Rename agtk to ..."
- "Add a dialog that lists my open GitHub pull requests"
- "Remove the 'Open this file in Emacs' button"
- "Add OpenCode as an agent I can launch"

After a change, the agent runs the checks and rebuilds agtk. Restart agtk to use the new build: your sessions keep running while it restarts. The agent opens again whenever agtk starts with nothing open, and you can always launch one in the checkout yourself. Without Claude Code or Codex, or when the checkout agtk was built from is gone, agtk opens a shell instead.

From then on your copy is yours. Commit to it like any other repository. My later changes stay here; ask your agent to merge them in if you want them.

I use agtk every day on Arch Linux with GNOME on Wayland. Other distributions and desktops are untested. If yours differs, tell the agent what breaks.

To install by hand, install the [requirements](#requirements), fork or clone the repository, and run:

```sh
./scripts/install-local.sh
```

This builds agtk, links its binaries under `~/.local/bin`, and adds a GNOME launcher. Keep the checkout and its build output in place. Start "agtk" from the GNOME overview, or run `~/.local/bin/agtk`.

- To install somewhere else, set `PREFIX` to an absolute path.
- To use code changes, rebuild and restart agtk.
- The installer adds `agtk-mcp` as an MCP server named `agtk` to Claude Code and Codex, when they are installed. See [MCP](#mcp).
- To remove agtk, run `./scripts/uninstall-local.sh`. It also removes the `agtk` MCP server. Your saved sessions and settings are kept.

If agtk does not start from the overview, look in the user journal for its output.

An agent's sandbox may block package downloads or access to your desktop. If downloads fail or GTK reports `Failed to open display`, run the installer and launch agtk from a terminal in your GNOME session:

```sh
./scripts/install-local.sh
setsid -f ~/.local/bin/agtk
```

`setsid` keeps agtk running when the terminal or agent command ends. If you used a custom `PREFIX`, use its `bin/agtk` path instead.

### Requirements

- Linux with GNOME on Wayland
- GTK 4.22, libadwaita 1.9, VTE 0.84, WebKitGTK 6.0, and SQLite
- Rust 1.92 or newer
- Node.js and npm, only to build the Changes viewer

On Arch Linux:

```sh
sudo pacman -S gtk4 libadwaita vte4 webkitgtk-6.0 sqlite rust nodejs npm
```

Optional tools:

- `claude`, `codex`, [Antigravity CLI (`agy`)](https://antigravity.google/docs/cli), or `gemini` for the agents you want to run
- The GitHub CLI, signed in with `gh auth login`, for the pull requests of GitHub projects on the [board](#board)
- The Azure CLI with the Azure DevOps extension, signed in with `az login`, for pull requests and the board of an Azure DevOps project
- `emacsclient` for the Emacs actions
- `pyright` for go to definition and find references in Python, and TypeScript 7 or `typescript-language-server` for TypeScript and JavaScript (`sudo pacman -S pyright typescript-language-server`)

## Using agtk

### Sessions

- Sessions are grouped by project in the sidebar. Each project has buttons to launch, pin, resume, and manage worktrees and pull requests.
- Use a project's browser button to open its repository. The link uses the first Git remote and supports GitHub and Azure DevOps HTTPS and SSH URLs.
- When the last session in a project closes, the project moves to Inactive Projects at the bottom of the sidebar. Click it to launch a session there, or use the clock button to resume a recent session. Use the star to pin it, or the trash button to remove it from the list. This does not delete any files.
- To start or resume a session in any project, also from the queue, open the Start menu above the session list. It lists the pinned projects first, then the others with sessions, and the ones without sessions last. Click a project's name or its plus button for the launch dialog, the Claude button to start Claude right away with default settings, or the clock button to resume a recent session.
- A pinned project stays at the top of the sidebar, even without sessions. Pin or unpin a project from its menu.
- Launch Claude, Codex, Antigravity, Gemini, a shell, or a custom command in an exact directory and worktree.
- Pick startup options in the launch dialog. Claude and Gemini show model aliases. Codex shows models from its local cache. For Antigravity, enter a model from `agy models` or leave the field blank for the CLI default. Choose an execution mode and an effort supported by your model. MCP `launch_agent` takes `model` and `effort` for Claude, Codex and Antigravity. Codex that another session starts through MCP `launch_agent` or `agtkctl` runs in full auto (`--approve-for-me`), unless its arguments choose an approval policy, sandbox or profile.
- Sessions keep running when the window closes, crashes, or is rebuilt. Start agtk again and it attaches to them.
- A session you start without a name gets one from agtk, such as "shop 5" or the name of its worktree. Once a Claude agent knows what the work is, it gives the session a name that says so, and that name stays. Double-click a session's row or tab to rename it, or ask its agent to. An agent never replaces a name that you or another agent gave, and leaves an [Always On](#queue-and-parking) session alone. Codex does not name its sessions.
- Each agent row shows a state: busy, waiting, ready, or idle. See [Agent states](#agent-states).
- Resume a closed Claude or Codex conversation with `Ctrl+Shift+R`. The list shows where each one stopped and which files it changed.
- Resume an Antigravity conversation with `/resume` inside the CLI, or launch with `--continue` to open the latest conversation.
- Restart Agent in the row menu stops an agent and resumes the same conversation, so an updated Claude or Codex takes over. Restart Idle Agents in the main menu does this for every agent that is between turns and has nothing running in the background. Restart Agent asks first when it would stop a turn or background work.
- Fork Conversation in the row menu starts a copy of a Claude or Codex conversation in a new row below it. The original keeps running. Both agents use the same worktree, so give them work on different files.
- Switch Claude model and effort with presets, or with the model and effort menus in the status bar. See [Status bar](#status-bar).
- Choose the model and effort new Claude sessions start with, in Preferences under Claude or in the status bar menus. Every Claude launch that names no model or effort gets them: from the launch dialog's Default choice, a project's Claude button, MCP `launch_agent` or a PR review. A fixed version such as Opus 5.6 stays the same model when Claude Code moves its `opus` alias on. Claude's own default leaves the choice to Claude Code's settings. A restarted or forked session keeps the model it started with.
- Each project row has a Claude button that launches Claude in the project's main checkout in one click.
- Drag a session to reorder it, or drop it on another project. A session in a Git worktree stays in its repository's project.
- Choose Start Claude with Remote Control in a project's menu to start every Claude session in that project with `--remote-control`.
- When Claude installs an update, an idle Claude agent restarts on its own and resumes its conversation. It waits until it has been idle for a minute, is not the session you look at, has nothing typed or queued, and has no shell or monitor running in the background.
- Closing the last session in a worktree offers to remove the worktree too. Uncommitted changes are saved to the attic first, and the branch can go with it after an attic tag.

- Read a Claude session as a conversation instead of a terminal. See [Reader view](#reader-view).
- Answer an agent with one click: a model on your own computer suggests two replies. See [Suggested replies](#suggested-replies).
- Pin one session to the right sidebar to keep it in view next to the session you work in. See [Pinned session](#pinned-session).
- Show only the sessions you work on now, and hide the rest until you are done. See [Focus mode](#focus-mode).
- Open a second window on the same sessions, for example on another monitor. See [More windows](#more-windows).

Sessions do not survive a reboot, and terminal scrollback is not saved. After a reboot, agtk lists the sessions that were open and offers to start them again: agents resume their conversation, shells open in the same directory. Later, press Enter in the terminal of an exited agent to resume it.

### Queue and parking

The sidebar lists the sessions by project, or as a queue. Switch with Projects and Queue above the list.

- Queue starts with what needs you and then groups the sessions by what they wait for:
  - Your Turn has each [ask](#asks) from an agent, and the sessions that cannot go on without you: one that wants a permission, one whose agent has exited, or one whose own pull request is approved, has new comments, a vote for changes or a failed build.
  - Nothing to Do has the agents without work that need nothing from you: they ended a turn with a result, an answer or an offer, or have had no work yet. What you have not read is on top, in green and the longest waiting first. Once you have read a session and go on to another one, it moves below those, the one used last first. Nothing there waits for you, so it has no count.
  - Always On has the sessions you keep going, Working the agents at work, and Waiting on Others the agents that wait on reviewers, a deploy or another session.
  - Terminals has the shells and other programs, and Parked the parked sessions, the last one parked at the top.
- The one that waited longest is at the top, with how long it has waited. Looking at a session does not reset that time: only work you give the agent does. Click a group's header to fold it or show it again; only Parked starts folded.
- A session moves between groups only once its new state has lasted four seconds, so an agent that stops or starts for a moment stays where it is. The state mark on its row changes at once. What you do yourself, such as a drag or parking, also takes effect at once.
- A session that an agent of the same project started shows that agent's name in front of its worktree, where other sessions show their project. So you see which sessions belong to one manager, and which are on their own. When the started session starts another one, that one shows the manager too.
- When that agent also hears each time the session stops, with `notify_when_done`, it reads the result, so the session counts as read in Nothing to Do. What such a session asks goes to that agent as well; see [Asks](#asks).
- Choose Keep in Always On in the row menu of a session that is never finished, such as an assistant or a manager. It moves to the Always On group, which keeps the order of the project list. Its second line counts the sessions it started: how many are your turn, at work, or waiting on others. `Ctrl+Shift+Space` skips an always-on session unless it needs you. The mark stays when the session restarts. Remove from Always On takes it off.
- You can also ask an agent to keep its own session in Always On, or another one. It uses the MCP tool `set_always_on`, and `alwaysOn: false` takes the mark off. agtk never sets the mark by itself. From the command line, run `agtkctl session always-on SESSION_ID`, with `--off` to take it off. `list_sessions` gives `isAlwaysOn`.
- A session goes to Waiting on Others on its own once you have seen the agent's last turn and its own Azure DevOps pull request is published and nothing stops it: it waits for its reviewers, or it is approved and completes by itself. It shows how long nothing has happened on the PR. New review comments, an approval, a vote for changes or a failed build bring it to Your Turn, with the reason on its row. A new turn of the agent brings it to Nothing to Do until you have read it. A PR needing two approvals therefore comes back after the first one.
- A session also waits on others while an agent it started through agtk still works, such as a review it asked for with `launch_agent`, `fork_session`, `restore_agent_session` or `launch_pr_review`. Once you have seen its last turn it goes to Waiting on Others, until every agent it started has finished. A restart of either one keeps the link. A shell it opened does not count. Background agents inside one Claude session already make it count as working. A shell or monitor it left running does not: once its turn ends, the session is in Nothing to Do, unless the agent reports that it waits on others.
- An agent can report itself that it waits on others, such as a deploy, reviewers, another team or another session, with the MCP tool `set_waiting_on_others`. It does so at the end of its turn, and the session goes to Waiting on Others as soon as that turn ends, also when you have not seen it yet. It keeps its ready mark until you look at it. The agent can add a short reason, which the row shows under the caption. A session in Always On stays there.
- An agent can say what ends its wait: a time, or another session. When that time has passed without a new turn, or that session is closed, parked or exited, the session comes to Your Turn, and its row says why. So does a session that waits without either, also one you dragged there yourself, once nothing has happened for three days and agtk has nothing to watch: no open pull request of your own and no agent at work that it started. Drag it back to Waiting on Others to wait three more days.
- With the MCP tool `report_turn_end` an agent reports that its work is done, or that there is only something to read. Finished work gets a ✓ on its row, and the row under the session shows Done with a Close button. New work takes the mark away. agtk refuses the report while one of the agent's asks is open, its own pull request is open, or an agent it started still works, and in an Always On session.
- When a Claude agent ends a turn without any report while you are not looking at it, agtk asks it once how the turn ended. The agent then reports, and what it says about that stays out of the reader view. Agents that never report still get this: a question at the end of their message becomes an ask, and anything else goes to Nothing to Do. agtk does not ask Codex, an agent that left work running in the background, or an Always On session, unless that one ends with a question.
- A report that an agent waits on others lasts until the agent gets new work, an agent it started finishes, or its pull request has news: a new comment, approval or vote against it, or it closes. This also works when agtk finds the pull request only after the report. A restart of the agent or of agtk keeps the report. What it asks you stays in Your Turn next to it. The agent can take its report back, and you can drag the session back yourself.
- News that agtk sends an agent on its own, about its pull request or from other agents, is new work too and ends the report. The message then says so, and asks the agent to report again when it still waits. An open ask stays as it was.
- Drag a session to Your Turn or to Waiting on Others to say yourself whose move it is, for example after you commented on someone else's PR. Drop it on the group's header or on a session in the group. When you drop it on Waiting on Others, a small box asks what it is waiting for. Type a reason and press Enter, and the row shows it under the caption. Press Escape, or leave it empty, to give no reason; the session has moved either way. Your choice, with its reason, lasts until the agent gets work or ends a turn, or until the session's PR has review activity after your drag or closes. Without a PR it lasts until you drag it back or the agent moves. The time shown then starts at your drag. When you drag an ask to Waiting on Others, everything its session has asked so far goes with it.
- `Ctrl+Shift+Space` goes to the session that has waited on you longest, and from there to the next one. After Your Turn it goes through what you have not read in Nothing to Do. The [pinned session](#pinned-session) only counts while its turn is new or it asks something.
- Turn on Go On After Sending in Preferences, under Appearance, to go to the session that waited longest each time you send an agent a message.
- To park a session you want to pick up later, click the pause button on its row, which shows when you point at the row, or choose Park Session in its row menu. Its agent stops, and the row stays with "(parked)" after the name.
- Only a Claude or Codex agent whose conversation agtk knows can be parked, because it resumes from that conversation.
- A parked session stays parked when agtk restarts or crashes, and agtk does not offer to resume it after a reboot. agtk saves the mark before it stops the agent. The session keeps its worktree in use, so closing another session there or a worktree cleanup leaves the worktree alone.
- The row of a parked session says how it stood: what it asks, what it waits for, that it was done, or that it was stopped in the middle of its work. So you can go through Parked without opening each session.
- A conversation runs in one session only. When you restore one that is open, agtk goes to its session, and one that is parked or has stopped starts again in its own row. Two sessions can still get the same conversation, for example with `/resume` inside an agent. Close one of them, and the other takes over the sessions it started and the news it was to hear.
- Choose Park Until… in the row menu to get the session back on a day. It then comes to Your Turn, still stopped, and you resume it or park it again. On a parked session the same item sets or changes the day.
- Only you can put an ask away. When an agent parks a session that asks you something, the ask stays in Your Turn. Choose Keep Parked in the row menu to keep such a session, or one whose day has come, in Parked.
- To pick it up again, click the play button on its row, choose Resume Parked Session in its row menu, or press Enter in its terminal. The agent resumes its conversation in the same row, and agtk goes to it so you can type right away. A session resumed with `agtkctl` or over MCP leaves the selection alone.
- From the command line, run `agtkctl session park SESSION_ID`, with `--until 2027-01-04` for a day, or `agtkctl session unpark SESSION_ID`. An agent can use the MCP tools `park_session` and `unpark_session`. `list_sessions` gives `parkedAt`, `parkedUntil`, `waitingSince`, and `startedBy`: the session whose agent started it.
- To report from the command line that a session waits on others, run `agtkctl session waiting-on-others SESSION_ID --reason "review of PR 1234"`. The reason is optional and at most 120 characters. `--clear` takes the report back. With `set_waiting_on_others`, that is `waiting: false`. `list_sessions` and `agtkctl state` give a report that still stands as `waitingOnOthers`, with `since` and `reason`. Add `--until 2026-12-24T11:05` or `--session SESSION_ID` to say what ends the wait.
- To report the end of a turn from the command line, run `agtkctl session report-turn SESSION_ID done`, or `read` in place of `done`. `none` takes it back. `list_sessions` and `agtkctl state` give `doneAt`.
- The queue keeps its own order. Dragging there only moves a session to Your Turn or Waiting on Others; to reorder sessions, use the project list.

#### Asks

An ask is one thing an agent needs from you: a decision, an approval, or something only you can do. It has its own row in Your Turn, apart from the session, so one session can have several and can be at work at the same time. The row is there as soon as the agent asks, also when the agent then goes on with its turn. An Always On session stays in its own group, and what it asks is in Your Turn.

- The row has the question, with the project and the agent under it. Click it to go to the session, at the message where it was asked.
- A panel at the bottom of the session shows the context: what it is about, what the agent advises and why, what each suggested answer leads to, what to look at first, and which sessions wait for this one. With more than one ask, the arrows go through them.
- In the reader the panel takes the place of the message box. The arrow on the left, or Esc in the answer box, collapses it to its title, with the message box under it again. An ask that comes while you write a message starts collapsed, so your message stays in sight. In the terminal view the panel is under the terminal, which keeps its own input.
- Drag the panel's top edge to make it higher or lower. agtk keeps that height for every ask. One with less to show takes no more room than it needs, and part of the conversation always stays in sight. The panel's text is as large as in the [reader](#reader-view): hold Ctrl and scroll over either one to change both.
- Answer in the box under the context: Enter sends, Shift+Enter adds a line. The agent gets your answer with its question above it, and only that ask closes, so this is the way to answer one of several. A click on the row puts the keyboard in the box, and what you typed stays with the ask until you send it. When the agent has stopped or is parked, agtk starts it again and then sends your answer. When it waits for a permission, your answer goes after that.
- After your answer the view goes on to the next ask, with the keyboard in its box: first another one of the same session, and then the one below it in Your Turn. After the last one it starts again at the top. With no ask left it stays where it is, unless Go On After Sending is on. Answered and Later… do not go on. An ask of the [pinned session](#pinned-session) is skipped, as that session has no panel for it.
- When the agent suggests answers, they are buttons above the box, with the one it advises in color. A click sends that answer and closes the ask. What you typed in the box goes along as a remark, such as "but wait for Dino". Ctrl+click puts the answer in the box, so you can change it first. An ask from an agent that started before there were suggested answers has Yes and No when it said what those lead to. A click in the first half second after an ask appears does nothing, so a double click cannot answer the next ask as well. The replies a local model suggests under the session are hidden meanwhile.
- Or answer in the session as usual. Anything you type there closes the ask when it is the only one, except a command such as `/compact`; so does a prompt you send from another device, which agtk finds in Claude's log. With more of them, the agent closes the ones you answered. Until its turn ends they are out of Your Turn, and what it did not close comes back. When you only asked something back, the agent can open the ask again.
- Nothing else closes an ask: not a timer, news from agtk or a later message of the agent.
- Click Answered in the panel, or choose Mark as Answered in the row menu, when you settled it elsewhere. Later… and Put Off Until… take it out of Your Turn until a day you choose. In the project list, Mark Its Asks as Answered in the row menu closes all asks of a session.
- What an agent asks goes to the agent that started its session, when that one works in the same project and is neither closed nor parked. It gets the ask as a prompt, and either answers or asks you itself. The row then says that it asks its manager. When you gave the agent the work yourself, by typing in its session, its ask comes to you.
- agtk asks before it closes a session that still asks you something. In a session you parked, asks are quiet.
- An agent asks with the MCP tool `ask_user` and closes asks with `close_asks`. An ask needs a title and what it is about; without that, agtk refuses it. It can have up to four suggested answers. When agtk takes a question from an agent's message itself, the panel shows the end of that message and says so. For an ask that was saved with nothing but its question, agtk looks up that message in the agent's log when it starts.
- From the command line, run `agtkctl session ask SESSION_ID --json JSON` with the fields of `ask_user`, and `agtkctl session close-asks SESSION_ID ASK_ID...`. `list_sessions` and `agtkctl state` give the open ones as `asks`.

### Board

The board shows the tasks of a project in the main area. They come from the project's ticket system: [beads](https://github.com/steveyegge/beads) when the project has a `.beads` directory, or Azure DevOps when its `origin` is a repository there. agtk only reads the tasks; you and your agents change them where they are kept. In a project without a ticket system, [its sessions are the tasks](#sessions-as-tasks).

- Click Board above the session, next to the sidebar button, or press `Ctrl+Shift+B`. It shows the board of the session's project, with the session's task open. Click it again to go back to where you were. From a session outside a project it shows the board you looked at last.
- Click the project's name above the board to go to the board of another project. In the project list, clicking a project's name opens its board too; the arrow before it still shows or hides its sessions.
- A session that works on a task has a bar at the top with that task: its title, its state, whose move it is and how much it holds up. Click the bar to open the task on the board.
- The columns are the states of the ticket system, including the project's own, such as review. Epics have no card. Choose one above the board to see only its tasks.
- Azure DevOps has the work of a whole team, so there you choose what shows. Click Choose Epics and tick the epics you want: the board has everyone's tickets in them. Your own tickets outside those epics are under Other work, the finished ones for two weeks. Before you choose, the board has only your own tickets.
- The color of a card says whose move it is, and the line under the title why:
  - Green is your turn: an [ask](#asks) is about it, it is in review in beads, it has a label such as `who:anna`, or it is in progress and no agent works on it. The label `who:ai` leaves a task to agents. In Azure DevOps it is also your turn when your open pull request for the ticket is approved, has new comments, a vote for changes or a failed build.
  - Blue can start: nothing it needs is open, and nobody works on it.
  - Amber is being worked on by an agent.
  - Gray waits: for another task, for others, or because it was put away for later. It is gray too when its agent is done or has stopped and asks nothing. In Azure DevOps a ticket also waits when it is in review or in testing, when a colleague has it, or when it has the tag `on-hold` or `blocked`.
- "holds up 12" means that 12 open tasks cannot be done before this one, directly or further on. In each column your cards come first, then those at work, those that can start and those that wait, and within these the card that holds up the most. Finished tasks show the newest first. In Azure DevOps this comes from the Predecessor and Successor links between tickets. A ticket that is in testing is built, so it holds nothing up.
- Click New Session above the board, or the plus above the In progress column, to start a session in the project. In a project with a ticket system, the session gets a place on a card once its name has a task's ID.
- Running agent sessions that have no card on the board, such as a manager or a PR review, stand above the columns under Without a task. Managers come first: the sessions that started other agents, and those that are [always on](#queue-and-parking). Their line says how the agents they started stand, such as "agents: 2 working · 1 on others". Click one to go to the session. Parked sessions do not show here.
- Click the arrow above the column with finished tasks to fold it to a narrow strip with its name and count, and click the strip to show the cards again. This holds for every board and in every window, and is kept across restarts.
- The buttons above the board count the cards of each color. Click one to see only those cards, and click it again to see all.
- Click a card to open it on the Task page of the right sidebar, with its notes and description, what comes before and after it, and its sessions. For Azure DevOps it has a button that opens the ticket in the browser. The cards before and after it get an outline. Click the card again, press Escape or close the sidebar to close it. The Task page is only there while a card is open. When the card closes or you leave the board, the sidebar goes back to the page it had, or closes if it was closed.
- A card shows the pull requests of its sessions, such as "PR 42", "PR 42 draft" or "PR 42 merged". Click one to open it in the browser. A session under Without a task has its pull request next to its name, and an opened card has a button for each. For Azure DevOps a card also has the open pull requests that are linked to its ticket, and a click marks new comments as seen, as the PR button in the sidebar does. For GitHub agtk takes the pull request that Claude's log names, or else the one of the session's branch. It asks GitHub through `gh`, at most every two minutes and only while the board is in view. One that was closed without a merge does not show.
- Double-click a card to go to its session. When a task has several, it goes to one that asks you something, or else to the first one that is not parked. A card without an open session just opens, so that you can start an agent or resume a closed session there.
- A session belongs to a task when its name, or that of its worktree, has the task's ID, such as "shop-12 terms" or "4821-send-orders". Start Agent on a card starts Claude with default settings in the project, with the ID in its name and a prompt to work on the task. An opened card has buttons to go to each session on the task and to close it. It also lists closed Claude and Codex conversations about the task, to resume them.
- A card shows the oldest ask about its task, and how many more there are. The opened card shows them all with their context, and Answer goes to the session. An agent can name the tasks an ask is about, so one ask of a manager can stand on several cards. An ask that belongs to no task stands above the board. The board also shows what parked sessions ask.
- agtk reads the tasks again every minute while the board is in view, and when you click the refresh button. For the bar above a session it reads them every five minutes, and only while that session's project has a ticket system and agtk's window has the focus.
- From the command line, `agtkctl ui board PROJECT_ROOT` opens the board, with a task's ID after it to open that card. An agent uses the MCP tool `open_board`.

#### Sessions as tasks

A project without a ticket system has a board too, with a card for each of its agent sessions:

- In progress has the open sessions, Parked the [parked ones](#queue-and-parking), and Done the ones you closed, for two weeks after you last used them. Conversations that you hid under Resume Session, or that never got a prompt, do not show.
- The colors mean the same: green is your turn, because the agent asks something. Amber is at work. Gray waits, is done, has stopped, is parked or is always on.
- A session that reported that it waits for another one shows that, and the other one "holds up" the first.
- An opened card has what the agent said last and what you asked first. Open goes to the session, and Resume brings back a closed one.
- To close a session, click the cross that shows on its card under the pointer, or Close in the opened card. agtk asks first when the session still asks you something or is the last one in its worktree. The session then goes to Done.

### Reader view

A Claude session can show its conversation instead of its terminal: Claude's answers as prose in the UI font, your prompts as tinted bubbles, and tool calls folded into one quiet line per run.

- Click the reader button in the status bar, next to the model and effort, or press `Ctrl+Shift+T` to switch between the reader and the terminal. The choice holds for every Claude session, in every window, and is kept across restarts.
- The reader follows Claude's transcript as it is written, so it shows each answer once a block of it is complete, not word by word.
- Of what Claude writes right before it uses a tool, Claude Code often keeps only a summary. The reader shows it with "· summary" at the end, as the terminal does. The full text is not in the log.
- The reader has its own text size. Hold Ctrl and scroll over it to change it, set Reader Text Size in Preferences, or run `agtkctl appearance set --reader-font-size 15`. Sizes from 9 to 32 work. The panel of an [ask](#asks) has the same size.
- Scroll up and the reader stays where you are while Claude writes. The arrow buttons in the right margin take you to your previous or next prompt; past your last prompt, the down arrow goes on to the end. Below them, once you have scrolled away from the end, a third button takes you back to it.
- Click a folded line to see each tool call; click a call to see its input and output. The eye button next to the composer hides tool activity entirely.
- The new-page button next to the composer starts a new conversation, as `/clear` does. It works while Claude is idle.
- Point at a code block in an answer and click the button in its corner to copy the code.
- A code block that starts with `! `, such as `! gcloud auth login`, has a run button. It runs the command, without the `! `, in a new shell in the session's directory and takes you there.
- Paths to files in Claude's answers and in your prompts are links, as in the terminal: click one to open the file in the viewer at that line, or `Ctrl+click` it to open it in Emacs.
- URLs are links too, also in code blocks and in the input and output of tool calls. Click one to open it in the browser. Right-click a link to copy it.
- Select text to copy it and comment on it, as in the [terminal](#terminal): the box opens under the selection and sends your comment with the text to Claude. A selection stays within one paragraph, list item or code block.
- Type in the composer at the bottom. Enter sends to Claude's terminal, Shift+Enter adds a line, and Esc interrupts Claude. It has the usual [Emacs keys](#keyboard-shortcuts).
- Press Up in the composer to bring back an earlier prompt, as in Claude's terminal: first those of this conversation, then the project's others, newest first. Down goes forward again, and past the newest back to what you were typing. In a message of several lines, Up and Down move between its lines first.
- Point at one of your prompts and click the pencil to edit it. When you send it, Claude goes back to that point and the conversation continues from there. Files stay as they are. Esc or Cancel stops the edit. Claude has to be idle, and cannot go back to before a compaction.
- A message you send while Claude is busy shows above the composer until Claude takes it.
- Paste an image in the composer to send it with your message. It shows above the text until you send, and in your prompt after that. To remove it before you send, open the terminal.
- The Claude terminal keeps running underneath. When Claude asks for permission or shows a dialog, the reader says so; open the terminal to answer. Slash commands that open a menu also need the terminal.
- `agtkctl ui show reader` switches Claude sessions to the reader.

### Suggested replies

When Claude or Codex finishes, agtk can offer two short replies to its last message, in a row under the session. A small model on your own computer writes them, so the conversation does not leave it.

- Install [Ollama](https://ollama.com) and run `ollama pull qwen3:4b`. agtk finds it within a minute. Without Ollama the row only shows for finished work.
- Click a reply to send it right away. Ctrl+click puts it in the input instead, so you can change it first.
- The replies show a few seconds after the agent finishes, only for sessions that are on screen. They make way as soon as you type, and stay away while the agent asks for permission.
- They are best when the agent ends with a question. Otherwise they are a guess at a next step, so read before you click.
- When the agent's last message reads like finished work, the row also shows Looks done, with a Close button. That is a guess by the same model, and it is wrong now and then: read the message before you close. It never moves or closes a session. It does not show after a question, yours or the agent's, or in a session that waits on others or is Always On. An agent that reports it shows Done instead, also without Ollama; see [Queue and parking](#queue-and-parking).
- To turn them off, use Suggest Replies in Preferences, under Appearance.

### On your phone

agtk has a page for your phone with the queue, the conversation of a Claude session and the panel of its [asks](#asks). It needs [Tailscale](https://tailscale.com) on this computer and on your phone, with the same account.

1. Turn on Phone Access in Preferences, under Phone.
2. Run the command shown there once, such as `sudo tailscale serve --bg unix:/run/user/1000/agtk/default/web.sock`. Tailscale lets only root serve a Unix socket, and keeps it across restarts. The first time it can ask you to turn on HTTPS for your tailnet.
3. Open the address shown there on your phone. Add the page to your home screen to open it as an app.

- The queue has the same groups as on the computer. A shelved project is left out. What [focus mode](#focus-mode) hides is there, as that is for one window.
- Answer an ask with a suggested answer, your own words, or both. The page then goes on to the next ask. What the windows on your computer show stays as it is. An agent that has stopped starts again for your answer.
- Reading a finished turn on the phone counts as reading it.
- Sessions other than Claude show the screen of their terminal instead of a conversation.
- When an agent shows a dialog in its terminal, such as for a permission, the page shows that screen. Make the choice on the computer. The comments of a PR review are also decided on the computer.
- Your computer has to be awake and agtk has to run. The page does not send notifications.

agtk opens no network port: the page is on a Unix socket that only you and root can open, and Tailscale passes your phone's requests on. agtk answers only the Tailscale account that this computer is signed in with. Whoever has that account can give your agents work, so do not put this socket behind Tailscale Funnel or another proxy.

### Pinned session

Pin one session, such as your assistant, to the right sidebar. It then stays in view next to whichever session you select.

- Choose Pin to Side Panel in the session's row menu, or run `agtkctl session pin SESSION_ID`. An agent can use the MCP tool `pin_session`. This opens the right sidebar.
- The session's terminal moves to a panel under the Changes, Files, Brief and Updates pages. Drag the line above the panel to resize it.
- One session is pinned at a time. Pinning another one moves the first back to the main area.
- The row stays in the sidebar with a pin mark. Click it to go to the panel. Next and previous session skip it. Next session waiting on you goes to the panel when the pinned agent is ready or waiting.
- A finished turn of the pinned agent stays ready until you click or type in the panel.
- Copy, paste and Close selected session act on the pinned session while you type in its panel. Search and the Claude preset stay with the selected session.
- A file path clicked in the panel opens in the main area, with the tabs of the selected session.
- To move the session back, click the pin button in the panel, choose Unpin from Side Panel in the row menu, or run `agtkctl session unpin`. An agent can use `unpin_session`.
- The panel has its own text size. Hold Ctrl and scroll over the panel to change it, or run `agtkctl appearance set --pinned-font-size 9`. Sizes from 6 to 32 work. Until you change it, the panel uses the terminal size. The size stays with the panel: a session gets the terminal size back when you unpin it.
- A script or the pinned agent itself can show a short message above the panel: `agtkctl nudge "The review waits for you"`, or the MCP tool `post_nudge`. The message can be 300 characters long and opens the right sidebar. A new one replaces the one before. It stays until you click its close button, or until `agtkctl nudge --clear` or `clear_nudge` removes it. `agtkctl state` and `list_sessions` give the message that still shows as `nudge`.
- agtk remembers the pinned session when it restarts. It stays pinned after Restart Agent and after a resume following a reboot.
- In a narrow window the right sidebar lies over the main area. Going to a session in the main area then closes the sidebar. Going to the pinned session opens it again.

### Shelving a project

Shelve a project when you are not working on it, and bring it back when you are. Parking is for one session, shelving for the whole project.

- Choose Shelve Project in the project's menu, or click the button with the down arrow on its row in the Start menu. agtk stops the sessions that run, and hides the project everywhere: in the project list, the queue, the counts, the tabs, the board and the Updates page.
- agtk asks first when an agent is at work, or when a session cannot come back as it was.
- To bring the project back, open Shelved at the bottom of the project list and click Bring Back, or do so in the Start menu, where shelved projects are at the end. Right after shelving, the message at the bottom has the same button.
- The sessions that ran then start again. The ones you had parked stay parked, and the ones that had exited stay exited.
- An agent resumes its conversation. One that was stopped in the middle of its work comes to Your Turn, and its row says so: it does not go on by itself.
- A shell, a custom command, Gemini and Antigravity start afresh in the same directory, without what ran or showed there.
- A shelved project stays quiet. Its row under Shelved says how many sessions are open and parked, how many updates there are on your own PRs since you shelved it, and how many parked sessions have reached their day. agtk starts no automatic reviews there.
- Nothing starts in a shelved project. The launch and resume dialogs leave it out, and a script or an agent that tries gets an error that says to bring it back first.
- The project stays on the shelf when agtk restarts, and after a reboot agtk does not offer to resume its sessions. Its worktrees stay in use, so a cleanup leaves them alone.
- A pinned session of the project leaves the side panel, and is not pinned again when the project comes back.
- From the command line, run `agtkctl project shelve /absolute/project` and `agtkctl project unshelve /absolute/project`. Shelving is refused when it stops work or loses something, with the names of the sessions; add `--force` to do it anyway. `agtkctl state` gives `shelvedAt` for a project, and `isShelved` for its sessions.

### Focus mode

Focus mode shows only the sessions you choose in the session list. The other sessions keep running, out of sight, until you exit focus mode.

- Choose Focus Mode in the main menu. Check the sessions you want, then click Start Focus. If no set was chosen before, the selected session is checked.
- A bar over the session list says that focus mode is on and how many sessions it hides. Click Exit in the bar, or choose Exit Focus Mode in the main menu, to see every session again.
- Only an exit brings the hidden sessions back. Next and previous session, Next session waiting on you and Last session skip them. The main area's tabs leave them out, and so do projects that have no session in focus.
- The focus block starts in a new agtk window by default. Turn off New Window to start it in this window instead; while this window is in focus mode, the dialog starts with it off. The new window takes the name in the dialog and opens the first checked session; the sessions leave any focus set they were in.
- Click Select All next to a project to check all its sessions. This also turns on New Window and names the window after the project. Click Select None to clear them again.
- To change the set while focus mode is on, open Focus Mode in the main menu again and click Update Focus. To take one session out, choose Remove from Focus in its row menu. When you remove the last session, focus mode turns off.
- A session that starts while focus mode is on joins the set and shows. This is also true for sessions an agent or script starts.
- An automatic PR review joins the focus of the window that holds sessions of its project, so a review for that project shows where you work on it. When more windows hold the project, it goes to the window that holds the most of its sessions.
- A closed session leaves the set. Restart Agent and a resume after a reboot keep the new session on the same side: in focus or hidden.
- The [pinned session](#pinned-session) always shows, also when it is not in the set.
- agtk remembers focus mode and the set when it restarts. When you exit, agtk keeps the set for the next time.
- Run `agtkctl focus enter [--name NAME] SESSION_ID...` and `agtkctl focus exit`. An agent can use the MCP tools `enter_focus_mode` and `exit_focus_mode`, for example at the start and end of a focus block. `agtkctl state` and `list_sessions` give `focusMode`, with `active`, `sessionIds` and `windowName`.
- Name a window with Rename Window… in the main menu, or in the Focus Mode dialog when you start a focus block. The name shows in the window title and the sidebar header, and stays across a restart.
- While focus mode is on, `select_session`, `open_diff` and `open_file` refuse a hidden session.

### More windows

A second window shows the same sessions, for example on another monitor.

- Choose New Window in the main menu, or press `Ctrl+Shift+N`.
- Every window lists every session. Each window has its own selected session, tabs, right sidebar, pinned session and focus mode.
- A terminal shows in one window at a time. Selecting a session that another window shows moves it to your window. The other window then says where it went, with a Show Here button to take it back.
- Closing an extra window moves its terminals back to the main window. Closing the main window quits agtk.
- agtk only remembers the main window's layout when it restarts: its size, selected session, pinned session and focus mode.
- `agtkctl` commands and MCP tools act on the window you used last. When they run in an agtk session that a window's focus holds, they act on that window instead. So the sessions an agent starts join its focus.

### Status bar

- On the left: the quota left on your Claude and Codex accounts. Click it for reset times and a graph of the week so far, with the rest of the week projected at the current pace.
- In the middle: the selected session's tokens, a ring that shows how full its context is, and its model and effort. For a Claude session, a button after those switches between the terminal and the [reader](#reader-view). For an agent session, the clipboard button [shares the clipboard](#terminal) with it as a file. Claude and Codex token usage comes from their local logs. Codex logs report the context size. Claude Code reports it to a silent status line that agtk adds, unless you have a status line of your own.
- Click the model or the effort of a Claude session to open a menu above it. Pick a model or an effort level under This session, and agtk sends it to Claude and closes the menu. The model menu ends with Presets and other models…, which opens the Claude Model dialog.
- Below that, New sessions shows the model or effort new Claude sessions start with. Open it to pick another; a mark shows the current one. It changes no running session.
- On the right: CPU and RAM of the whole machine.

### Terminal

- True color, search, and copy and paste.
- Selected text is copied to the clipboard.
- Select text with the mouse in an agent session to comment on it. A box opens under the selection: type your comment and press `Enter` to send it with the selected text to the same session. `Shift+Enter` adds a line and `Escape` closes the box. Shells only copy.
- Share the clipboard with an agent as a file: press `Ctrl+Shift+Alt+V`, click the clipboard button in the status bar, or choose Share Clipboard as File in the session's menu. A box opens at the bottom of the terminal that names the file. Type a comment if you like and press `Enter`: agtk saves the clipboard to the `rut-notes` folder in the project's main checkout and sends the file's path with your comment to the session. The message also asks the agent to rename the file to what it holds, because agtk itself can only name it by the time (`paste-2026-12-30-143012.txt`). agtk picks the extension from the text: `.json`, `.diff`, `.csv`, `.tsv` or `.txt`. To use another one, type it in the field after the file name (`Shift+Tab` from the comment). Images are saved as `.png`. `Escape` closes the box without saving.
- Click a file path such as `src/main.rs:42:7` to open it in the file viewer at that line, or `Ctrl+click` it to open it in Emacs. Click a URL to open it in the browser. The program in the terminal does not get that click, so Claude Code does not open the link as well. Dragging or double-clicking on a link still selects text. Right-click a link to copy it instead; the program does not get that click either.
- `Ctrl++` and `Ctrl+-` scale the font of the whole window.
- `Ctrl+Scroll` up or down increases or decreases text size under the pointer: the UI, terminals, the [reader](#reader-view) with the panel of an [ask](#asks), the [pinned session](#pinned-session)'s panel, or file/diff viewer. Each surface has its own saved size; terminal size applies to all sessions in the main area, and viewer size applies to all file and diff tabs.

### Changes and files

- The Changes sidebar shows staged, unstaged, untracked, branch, and commit diffs, with added and deleted line counts per file and per group. It is read only.
- Choose what to compare with: a branch, or a number of commits back. Type to search the branch list, which starts with the repository's default branch. By default a branch is compared with origin's copy of its base branch, such as origin/main.
- The Files page lists every file on disk in the worktree, including untracked, hidden and ignored files, with a filter. Git metadata stays hidden. Files open read only in the same viewer. Right-click a file to open it in Emacs, show it in its folder in the file manager, or copy its path. The clock button next to the filter swaps the tree for a flat list with the most recently edited files first. That list leaves out Git-ignored files, so build output does not crowd the top, but keeps ignored notes: `CLAUDE.md`, `REVIEW.md` and anything in a `rut-notes` folder. agtk remembers the choice.
- Review on a group in the Changes sidebar opens a review tab: the diffs of all the group's files stacked in one scroll, with unchanged lines folded away. Click a file's header to fold it. The previous and next change buttons move across files, and `Ctrl+F` searches all of them. Select text to send a comment on it to an agent.
- Each worktree has one file tab and one diff tab. Use the arrow beside either tab to return to a previously opened file or diff. New entries appear at the top; reopening an existing entry leaves its position unchanged.
- Relative file links in terminal output try the session's associated worktree first, then the terminal's current and launch directories and their Git roots. Changing a session's worktree also changes where these links look first.
- Open an image from Files or a path in the terminal to view it in agtk. Use **Fit to window** or **Actual size (100%)**, with scrolling for large images. PNG, JPEG, GIF, WebP, SVG, BMP, ICO, and AVIF files up to 20 MiB are supported; decoding depends on WebKit's installed codecs. Transparent areas show a checkerboard, and changed images get the same reload banner as text files.
- In Python, TypeScript and JavaScript files and diffs, press `F12` or `Ctrl+click` a name to go to its definition. Press `Shift+F12` to list its references, and double-click a reference to open it. Right-click a name for the same actions and for Peek.
- Select text in a file or diff to comment on it. A box opens under the selection: start typing, pick one of the worktree's agent sessions, and press `Enter` to send the file path, line numbers, selected text and comment to that session. In a rendered Markdown preview it sends the selected words without line numbers. `Shift+Enter` adds a line and `Escape` closes the box. Shell sessions are not offered, and the box only opens when the worktree has an agent session. After you send, the session moves to the panel in the right sidebar, so its answer shows next to the code. Open it in the main area, or click the panel's hide button, to move it back.
- Press `Alt+Left` to go back to where you were before a jump, and `Alt+Right` to go forward again. The mouse's back and forward buttons do the same.
- In a diff, lookups read the new version of the file as you see it. Other files come from the worktree on disk. Python lookups use the worktree's `.venv`, or the one in the main checkout when the worktree has none.
- Markdown files show rendered, with a switch between Source and Preview. File tabs start in Preview and diffs in Source, and agtk remembers your choice for each. In a diff, Preview marks changed blocks with a bar in the margin: green for added, amber for edited. A red dot marks where text was removed; hover it to read the removed lines. Previous and next change step through these marks. Links to other files open them in the viewer, at the line for links like `main.rs#L12`. Web links open in the browser. Images show as placeholders, because the viewer cannot read files or reach the network.

### Worktrees

- Create a worktree with a generated branch name from the launch dialog. It starts from origin's default branch, such as origin/main or origin/master, unless you pick another base.
- Remove a finished worktree safely. agtk saves uncommitted work and tags the branch tip before it deletes anything.
- A branch counts as merged when its commits or its changes are in the default branch, so also after a squash merge and later work on the same lines. agtk looks in origin's copy of the default branch as it was last fetched, and in your local one. A commit you made on the branch after the merge makes it unproven again.

### Integrations

- Azure DevOps pull requests: see PRs that need your attention, with when each was created and last updated. Each PR's Launch button opens the launcher with its worktree selected, or its source branch ready to check out when you launch. Choose an agent, then Launch for a regular session or Launch review for a review in its own detached `pr-<id>` checkout. Both use the selected agent and launch options. Reviews use the configured PR review prompt unless you enter an Initial Prompt. Review sessions open in the background and do not take the selection, and so do sessions started by `agtkctl` or an agent over MCP. Once a reviewed PR is merged, agtk closes its review sessions and removes its `pr-<id>` checkout, saving any edits to the attic first.
- PR review settings: open the gear in Pull Requests to choose the agent (Claude or Codex), model, reasoning effort, review prompt, and the agent's own permission options: approval policy and sandbox for Codex, permission mode for Claude. The settings apply to automatic reviews and reviews started through `agtkctl` or MCP; empty fields inherit the agent's own configuration. Use `{pr_id}` in the prompt for the PR number. A review runs in the background, so choose options that avoid permission prompts for the commands it needs.
- The comments of a PR review are one [ask](#asks) in Your Turn, such as "PR #42: 5 review comments to decide". Its panel shows them one at a time, the blocking ones first, with the code, the agent's reason, which is only for you, and buttons to approve, edit or reject. After each choice it goes on to the next. Type in the box to say something about the comment to the agent. When it changes the text, you decide that one again. The last page lists the approved comments, and nothing is posted before you click Post there. agtk then posts them in Azure DevOps under your name. It warns you first when the PR has newer commits than those reviewed, and it does not post a comment that is already there. It never votes. The agent writes the comments to `REVIEW.json` in its checkout; agtk tells it how when it starts a review. In a review you start by hand in a `pr-<id>` checkout, an agent that writes the same file gets the same panel. See [the decisions](docs/decisions/0016-review-comments.md).
- A session that works on a PR, or reviews one, shows a PR button in its sidebar row and a PR bar above its terminal. Both open the PR in the browser. A check on the button means at least one reviewer other than its author approved the PR. Both buttons are filled while the PR is out for review, and plain for a draft. They are blue on your own PRs and gray on someone else's. Once the PR is merged they stay, also plain: the row's shows a merge sign, the PR bar's says merged. The session keeps the merged PR until it works on another one. An abandoned PR leaves its session.
- The unresolved count in the PR bar opens the PR's comment threads, open threads first, with the file and line each one is about. In an agent session, the send button on a comment asks the agent to look into it: the agent gets the comment's text, author, thread and the PR link. If the agent is busy or asking for input, the request waits until it is ready, and text you were typing is sent along with it. The reply button on a comment opens a text box under it: Reply, or Ctrl+Enter, posts your text to that thread in Azure DevOps, and Escape closes the box.
- An agent that works on your own PR hears the news on it by itself: a failed build, a new comment, an approval or a vote against, a merge conflict, and that the PR was merged or abandoned. agtk sends all of it in one message once the agent has rested at its prompt for a few seconds. It waits while the agent works, shows a dialog, or has a message in its input box that you are typing. What was already on a PR when agtk first saw it is no news, and neither are your own comments or a build that has passed since. A merge is no news either when the agent has ended a turn after it, unless the PR was set to complete by itself. When more agents work on the branch, one of them hears it; an agent that reviews your PR does not. News for a parked session waits until you resume it.
- agtk looks for PR news every two minutes while one of its windows has focus, and every four minutes while you are elsewhere and an agent runs in an Azure DevOps project. For builds it reads the build policies of your own PRs.
- Emacs: agents can open Magit or a branch review for a session over MCP, and so can `agtkctl session magit SESSION_ID` and `agtkctl session review SESSION_ID`.
- PR updates: the Updates page in the right sidebar lists, newest first, comments and votes by other people on the PRs you wrote, review, or commented or voted on, and any PR someone else published (opened ready for review, or took out of draft), merged or abandoned, in the selected session's Azure DevOps project. The tab is hidden while that project has no updates. All lists every one of them; My PRs lists only the updates on PRs you wrote. Merged and abandoned PRs are listed for a week. Your own comments, votes and status changes are left out. A dot on the Updates tab means something came in since you last looked; looking at the page clears it, and the rows that were new keep a dot until you leave the page. Click a row to close it: it moves to Closed at the bottom of the page, where clicking it again opens it again. Mark all read at the top does that for every update listed, so with My PRs on only for your own PRs. A row's link button opens it in Azure DevOps at its thread, and its terminal button goes to the session on that PR and shows its comments. Closing only changes the page, not the comment or vote. Closed updates do not light the dot.
- Daily brief: an assistant posts your brief over MCP, and the Brief page in the right sidebar shows it by section. The tab title shows the time since the assistant last posted, such as `Brief (2m)`. Click an item to mark it done. To mark it done with a comment for your assistant, such as "replied by phone" or "won't do", use its comment button: Enter saves the comment and marks the item done, Shift+Enter adds a line, and Escape closes without either. The comment shows under the item until an assistant has handled it. Click it to edit it, and save it empty to remove it. Use an item's other buttons to go to its agent session, open the link, or hide it. Hidden items go to Hidden at the bottom of the page. Open Hidden and use the eye button to show an item again. Done also hides an item: it shows struck through in Hidden. Click it or its check mark there to undo done and bring it back. Done and hide only change the panel: agtk does not change the task or mail. Your assistant reads the done marks and comments and acts on them. See [Daily brief](#daily-brief).
- A command line tool (`agtkctl`) and an MCP server (`agtk-mcp`) control agtk from scripts and agents. Both use a local socket. Nothing listens on the network.

## Keyboard shortcuts

These work while the terminal has focus. Change them under Keyboard Shortcuts in the main menu.

| Action | Default |
| --- | --- |
| Launch in the selected session's project and worktree | `Ctrl+Shift+Backquote` |
| Close selected session | `Ctrl+Shift+Q` |
| Toggle sidebar | `Ctrl+Shift+Backslash` |
| Next or previous session | `Ctrl+Shift+]` or `Ctrl+Shift+[` |
| Next session waiting on you | `Ctrl+Shift+Space` |
| Back to last visited session | `Ctrl+Shift+L` |
| Resume a closed agent session | `Ctrl+Shift+R` |
| Reopen PR list | `Alt+Shift+P` |
| Show or leave the board | `Ctrl+Shift+B` |
| Switch Claude model preset | `Ctrl+Shift+M` |
| Switch Claude between reader and terminal | `Ctrl+Shift+T` |
| Copy or paste | `Ctrl+Shift+C` or `Ctrl+Shift+V` |
| Search terminal | `Ctrl+Shift+F` |
| Share the clipboard with the session as a file | `Ctrl+Shift+Alt+V` |
| Search open file or diff | `Ctrl+F` |
| Increase or decrease font size | `Ctrl++` or `Ctrl+-` |

The shortcuts for the next, previous and last visited session skip sessions in collapsed projects. The one for the next session waiting on you does not, so you don't miss an agent there. Next and previous session also skip the [pinned session](#pinned-session).

The Claude preset shortcut opens a chooser for the selected Claude session. Press the shortcut again to move to the next preset, Enter to apply it, and Escape to cancel. Apply a preset only when Claude is at an empty prompt.

The reader's composer and every comment box have the usual Emacs keys: `Ctrl+A/E/B/F/P/N/D/H/K` and `Alt+B/F/D/Backspace`. That covers comments on a terminal or reader selection, a file or diff, or a Brief item, and replies to PR comments. There `Ctrl+A` goes to the start of the line, and `Ctrl+F` moves forward a character instead of opening Find.

## Agent states

| Glyph | State | Meaning |
|---|---|---|
| ◐ | busy | The agent is working on a turn |
| ◆ | waiting | Stopped in the middle of a turn until you act: a permission prompt, dialog, or usage limit |
| ● | ready | The turn finished and you have not viewed it yet |
| ○ | idle | Nothing is running, or you viewed the finished turn |
| ✓ | done | The agent reported that its work is done; the state itself is ready or idle |
| ‖ | parked | You stopped the agent to pick it up later; see [Queue and parking](#queue-and-parking) |

Staying on a ready session for 7 seconds marks it as viewed, so a quick pass through the list leaves the mark alone. The timer shows how long the session has been in its state. A [pinned session](#pinned-session) is always in view, so its ready turn counts as viewed when you click or type in its panel.

Claude sessions report their state through hooks that agtk generates. You do not need to change your Claude configuration. Codex, Gemini and Antigravity sessions are read from the screen once a second. The Codex and Gemini rules come from [agent-manager](https://github.com/YoanWai/agent-manager).

### State hook

agtk can run a command of yours whenever an agent becomes ready or waiting, so a script hears about it right away instead of polling:

```sh
agtkctl hook set --command 'notify-send "$AGTK_SESSION_NAME" "$AGTK_NEW_STATE"'
agtkctl hook set --states ready,waiting,idle --command '~/bin/agent-event'
agtkctl hook show
agtkctl hook clear
```

`--states` takes any of `busy`, `waiting`, `ready` and `idle`, and defaults to `ready,waiting`. The hook runs once per state change, through `sh -c`, with the PATH your sessions get. It gets these variables; unknown values are empty:

| Variable | Value |
|---|---|
| `AGTK_SESSION_ID` | The session ID, as `list_sessions` and `agtkctl` use it |
| `AGTK_SESSION_NAME` | The name in the sidebar |
| `AGTK_SESSION_KIND` | `claude`, `codex`, `antigravity`, `gemini`, `shell` or `custom` |
| `AGTK_SESSION_CWD` | The session's working directory |
| `AGTK_CONVERSATION_ID` | The Claude or Codex conversation, once agtk knows it |
| `AGTK_OLD_STATE`, `AGTK_NEW_STATE` | The states before and after, such as `busy` and `ready` |
| `AGTK_INSTANCE`, `AGTK_CONTROL_SOCKET` | Where `agtkctl` reaches this agtk |

Each hook runs in the background on its own, so neither the window nor the next hook waits for it. A ready turn you are already looking at becomes idle at once, so it runs the hook only if you chose `idle`. Restarting agtk does not run it again for sessions that were already ready. A hook that runs longer than 30 seconds is stopped. Failures go to agtk's output in the user journal, with the exit status and stderr. A hook that starts a background process should detach it from stdout and stderr, or agtk waits for it. The hook is saved with agtk's settings and is set only through `agtkctl`, not over MCP.

## Control from the command line

`agtkctl` prints JSON to stdout.

```sh
agtkctl state
agtkctl session create --kind codex --cwd /absolute/project
agtkctl session create --kind antigravity --cwd /absolute/project
agtkctl session create --kind claude --cwd /absolute/project --independent
agtkctl session text SESSION_ID --lines 200
agtkctl session restart SESSION_ID
agtkctl session fork SESSION_ID
agtkctl session pin SESSION_ID
agtkctl session unpin
agtkctl session visits
agtkctl nudge "The review waits for you"
agtkctl focus enter SESSION_ID SESSION_ID
agtkctl focus exit
agtkctl ui inspect
agtkctl ui capture
agtkctl ui show changes
agtkctl ui diff SESSION_ID --scope unstaged --path src/main.rs
agtkctl ui board /absolute/project
agtkctl project shelve /absolute/project
agtkctl project unshelve /absolute/project
agtkctl pr list /absolute/project
agtkctl claude presets
agtkctl claude apply SESSION_ID opus-high
```

Run `agtkctl --help` to see every command. Add `--instance NAME` before the command to talk to another instance than `default`.

In `agtkctl state`, `window.isActive` says whether one of agtk's windows has keyboard focus. A dictation script can read it to press Enter only when you dictate into agtk.

New sessions infer missing project and worktree associations from their working directory. A session inside a Git checkout appears under its repository, including when started from a subdirectory or linked worktree. Explicit associations take precedence; directories outside Git stay under Other. The MCP launch tools use the same behavior.

Processes inside a session get `AGTK_INSTANCE`, `AGTK_SESSION_ID`, and `AGTK_CONTROL_SOCKET`. A hook of your own can report the agent state:

```sh
agtkctl session state "$AGTK_SESSION_ID" busy
```

The states are `busy`, `waiting`, `ready`, and `idle`. `waiting` means waiting for you; for a wait on someone else, see [Queue and parking](#queue-and-parking). Add `--hook-input` when the command runs as a Claude Code hook.

### Session visits

agtk keeps a log of which session was selected in the main area, and when. A script or an assistant can read it to see which sessions you used, without asking for `agtkctl state` again and again.

```sh
agtkctl session visits
agtkctl session visits --since 1795712000000 --limit 50
agtkctl wait --visit-after 1795712000000 --timeout-ms 3600000 --poll-ms 1000
```

- Each visit has `at` in Unix milliseconds, the `sessionId`, and the session's `name` at that time. A visit lasts until the next one.
- The result also has `now`. Pass it as `--since` the next time to read only what is new. `--limit` keeps the latest visits, 200 by default.
- `agtkctl wait --visit-after MS` prints the new visits as soon as you select another session. It ends with exit code 4 when the time is up.
- An agent can use the MCP tool `list_session_visits`.
- agtk keeps visits for 30 days. The log does not show the [pinned session](#pinned-session), or the time you spend in other windows.

## MCP

`./scripts/install-local.sh` registers a user-wide MCP server named `agtk` in Claude Code, Codex and Antigravity CLI when installed. Use Restart Idle Agents to reload the tools in Claude and Codex, or open a new Antigravity session. If you installed Antigravity after agtk, register the server with `agy mcp add agtk ~/.local/bin/agtk-mcp`.

Without `--instance`, `agtk-mcp` talks to the instance of the session it runs in, or `default` outside agtk.

To add it to another MCP client, use it as a local stdio server:

```json
{
  "mcpServers": {
    "agtk": {
      "command": "/home/you/.local/bin/agtk-mcp"
    }
  }
}
```

An agent can open a shell with `spawn_shell` and give it an `initialCommand`, such as a `sudo` command. Type the password in that shell, and the agent reads the result with `snapshot`. agtk itself never runs anything as root.

Sessions that agtk starts run outside any sandbox the agent has. An agent with the `agtk` tools can therefore run commands beyond its own sandbox, through `spawn_shell`, `send_input`, or `launch_agent`. Give the tools only to agents you would let run commands. PR reviews start Claude and Codex without the `agtk` tools, because they read code from someone else.

The tools cover sessions, parking, the pinned session and its nudge, focus mode, session visits, terminal input and text, diffs, a project's board, worktrees, recent conversations, Claude presets, Emacs actions, pull requests, the daily brief, and screenshots of the agtk window. The server never captures the rest of the desktop.

`list_sessions` gives each session's `conversationId`, and for Claude and Codex agents `lastAgentMessage`: the agent's last message from its Claude or Codex log, cut to 500 characters, with `lastAgentMessageAt` in Unix milliseconds. Both are null until agtk knows the conversation and the agent has answered. `list_sessions` also gives `selectedSessionId`, `pinnedSessionId`, the session in the side panel, or null, and `focusMode`. So a caller can tell what an agent finished or asks without reading its terminal with `snapshot`. An agent that supervises others hears about a finished turn with [`notify_when_done`](#managers), and a script with the [state hook](#state-hook).

### Managers

An agent can start other agents with `launch_agent` and give them work, as a manager. agtk does not hand out work itself; it passes on the news between them.

- An agent can also start a session that works for you and not for that agent: `launch_agent` with `independent: true`, or `agtkctl session create` with `--independent`. agtk then does not record who started it, so `startedBy` is null. What the session asks goes to you, its row shows its project instead of a manager, the agent that started it does not wait for it, and `message_manager` is refused. Ask an agent to hand something off to a separate session to get one.
- The manager calls `notify_when_done` with the ID of a session it wants to hear about, and again with `notify: false` to turn that off. It is off until the manager asks for it.
- agtk then sends the manager a prompt each time that agent stops: it ended its turn, asks something, reports a question for you, that its work is done or that it waits on others, exited, or its session was closed. Each stop is sent once. An agent that still waits for agents it started itself has not stopped, and neither has a parked one.
- A stop that asks nothing of the manager does not wake it. agtk sends it along with the next news, or on its own once the agent has rested for 30 minutes. That goes for work you gave the agent yourself in its own session, a wait for something else such as a deploy or reviewers, and the same wait as before. An agent that left a shell or agents running in the background is told after 10 minutes. Messages, permission questions, finished work, and waits on the manager or on you are sent at once.
- The other way round, an agent calls `message_manager` with a text of at most 4000 characters. It goes to the agent that started its session.
- agtk sends the prompt once the manager has rested for five seconds with its input box on screen, and with nothing in it that you typed. News from several agents goes in one prompt. A message waits up to fifteen seconds for the end of its sender's turn, when the manager follows that agent, so that both arrive together.
- Both keep working when agtk or one of the sessions restarts.
- Two agents cannot follow each other, directly or through others, because they would wake each other without end.
- `list_sessions` and `agtkctl state` give `notifiesWhenDone` for each session: the sessions that hear about it.
- `agtkctl session notify-when-done SESSION_ID`, with `--off` to stop, and `agtkctl session message-manager TEXT` do the same from a command an agent runs. They act for the session they run in.

### Daily brief

`post_brief` adds items to the brief. Each item has a stable `id`, such as `ado-pr:105687` or `gmail:THREAD_ID`, a `section`, `text`, and an optional http or https `link`.

An optional `timestamp` says when the thing happened or is due, such as when a mail came in. The panel shows it small and gray after the text, such as "Dec 14, 14:30". It is an ISO 8601 date (`2026-12-14`) or date and time (`2026-12-14T14:30`). Without a UTC offset it is local time. Post the item without `timestamp` to remove it.

An item about an agent session can also have a `session`. Copy `id`, `kind` as `provider`, and `conversationId` from `list_sessions`:

```json
{"id":"agent:review-105687","section":"Waiting on you","text":"The PR review is ready",
 "session":{"id":"SESSION_ID","provider":"claude","conversationId":"CONVERSATION_ID"}}
```

The session button selects that session. If it is closed, agtk looks for a session on the same conversation. If there is none, it offers to restore the conversation where it last ran. That needs `provider` and `conversationId`; `id` alone only finds a session that is still open.

- Post an existing `id` to update it. It keeps its read, hidden and done marks and its comment.
- A new `id` starts unread. The panel does not show read: it is set when the link or session button is used or the item is marked done, and `get_brief` reports it.
- `replaceSections` replaces all items of those sections with the posted ones, in posted order. Post no items for a section to empty it. A section with no items leaves the brief.
- `retireIds` takes items out of the brief.
- `unhideIds` shows hidden items again, for example when they need attention again. It does not change read or done.
- `links` sets the fixed links at the top of the page, such as Google Calendar and Todoist: up to 8, each with a `label` of up to 30 characters and an http or https `url`. They stay until a post with `links` replaces them. Post `"links": []` to remove them.
- `clearComments` clears comments you have handled: `[{"id":"todoist:7","commentedAt":1793614530000}]`. Pass the `commentedAt` you read. If it no longer matches, the user edited the comment after you read it, so it stays: read it again. `changes.commentsCleared` lists what was cleared.
- agtk keeps the marks of items that left the brief for 30 days. If the same `id` comes back, so do its marks. A pending comment stays on the retired item until you clear it, with no time limit.

`get_brief` returns the items with `read`, `hidden`, `done` and `comment`, the sections that hold items, in order, the `links` at the top, and `retired`: the marks and comments agtk still keeps for items that left the brief. `lastPostedAt` is when an assistant last posted, in Unix milliseconds. `doneAt` is when the item was marked done, in Unix milliseconds. `comment` is what the user wrote on the item, and `commentedAt` when, in Unix milliseconds. Both are null without a comment. Only the panel can write a comment. Act on every comment, in `items` and in `retired`, also on items that are read, hidden or done, then clear it. Apart from comments, skip items that are read, hidden or done. For a done Todoist task, complete the task in Todoist, then take the item out with `retireIds`.

From a shell, run `agtkctl brief` to read the brief, or `agtkctl brief post --json JSON` to post.

## Where things are stored

- Settings and session data: `$XDG_STATE_HOME/agtk/default`, or `~/.local/state/agtk/default`
- Sockets and Claude hook settings: `$XDG_RUNTIME_DIR/agtk/default`, or `/tmp/agtk-UID/agtk/default` without `XDG_RUNTIME_DIR`. agtk makes these directories private to you and refuses one that someone else can change.
- Worktrees: `~/worktrees/REPO/BRANCH`, or where `git config agtk.worktreeTemplate` says (placeholders `{repo-name}`, `{repo-root}`, `{branch}`; relative paths start at the project, `~` is your home). PR reviews use the same place with branch `pr-ID`.
- Work saved before a worktree is removed: `attic` in the settings directory. agtk stages it in a private directory under `/tmp` first.

Account quota uses `curl`, when installed, to read Claude and Codex usage once a minute using their existing local sign-ins. Credentials are sent only to the matching provider's HTTPS usage endpoint and are never stored by agtk or included in process arguments. To graph the week, agtk keeps the weekly percentages it reads, for two weeks, in its local database. Expired sign-ins and unavailable quota are shown in the account details; agtk does not refresh credentials. Pull requests and the tickets on the board go through the Azure CLI, and a PR review fetches the branch with `git fetch`. Go to definition starts a language server in the worktree on the first lookup, and stops it after ten minutes without lookups. For TypeScript it uses the project's own TypeScript from `node_modules` when there is one, so it runs that code. Building agtk downloads the crates in `Cargo.lock` and the npm packages in `viewer/package-lock.json`, without running their install scripts.

To use another program for a tool, set `AGTK_CLAUDE_BIN`, `AGTK_CODEX_BIN`, `AGTK_ANTIGRAVITY_BIN`, `AGTK_EMACSCLIENT`, `AGTK_AZURE_BIN`, `AGTK_GITHUB_BIN`, or `AGTK_TAILSCALE_BIN`.

## Development

agtk has four binaries:

- `agtk` is the GTK window with the terminals.
- `agtk-session` runs one terminal process. This is why sessions survive a restart of the window.
- `agtkctl` is the command line tool.
- `agtk-mcp` is the MCP server.

Run `./scripts/install-local.sh` once. This links the installed commands to this checkout's build output. After a change, choose **Rebuild and restart agtk** in the main menu. The window stays open during the build and shows the build output if it fails. To rebuild from a terminal, run `./scripts/build-viewer.sh` and `cargo build --locked --bins`, then restart agtk. Sessions keep running while agtk restarts. Keep the checkout and its build output in place.

Run the checks:

```sh
cargo fmt --all -- --check
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
```

If tests report `/tmp is not private to this user` inside a sandbox, use a private temporary directory under your home:

```sh
mkdir -m 700 -p "$HOME/.agtk-test-tmp"
TMPDIR="$HOME/.agtk-test-tmp" cargo test --all-targets
```

The directory and its parents must be owned by you or root. If the sandbox also changes those owners or blocks local sockets, run the checks from a normal terminal.

Render the UI without touching your running agtk or your desktop:

```sh
scripts/ui-preview.sh              # capture the main window and every dialog
scripts/ui-preview.sh --dark launch
```

The script needs `mutter` and `sqlite3`. It starts a private headless compositor and a separate instance with demo sessions, and prints the PNG paths. Add `--keep` to leave the instance running so you can drive it with `agtkctl`.

To update the screenshots in this README, run `scripts/readme-screenshots.sh`. It needs `mutter`, `sqlite3` and `jq`. It uses demo projects and fake agents and writes the pictures to `docs/screenshots`.

The UI tests use the same kind of compositor. This runs all of them, spread over four compositors at once, or only those whose name contains one of the words you give:

```sh
scripts/test-native-ui.sh
scripts/test-native-ui.sh pinned focus_mode
```

Run `scripts/test-image-viewer.sh` to check image rendering, sizing, errors, and file switching in a private WebKit window. For a screenshot, run `AGTK_DIFF_IMAGE=/absolute/path/to/image.png scripts/diff-viewer-preview.sh`. `AGTK_DIFF_MARKDOWN=diff scripts/diff-viewer-preview.sh` captures the Markdown preview of a diff.

## Acknowledgements

- agtk grew out of [agmux](https://github.com/rjprins/agmux), my earlier web UI for managing coding-agent terminal sessions.
- The Codex and Gemini status rules are ported from [agent-manager](https://github.com/YoanWai/agent-manager).

## License

MIT. See [LICENSE](LICENSE).
