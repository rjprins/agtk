# Claude reader view

The reader view shows a Claude session as a conversation: prose in the UI
font, the user's prompts set apart, tool calls folded away.

Decisions:

1. The reader renders Claude Code's transcript (its JSONL log), and the
   Claude TUI keeps running in its terminal underneath. The alternative, a
   headless session kind that drives `claude --output-format stream-json`,
   would give token streaming and native permission prompts, but needs its
   own host protocol, composer, permission UI and restart handling, and loses
   the TUI's slash commands and pickers. The transcript works for every
   existing session and survives restarts without new machinery.
2. The transcript is a tree: a rewound or edited prompt branches from an
   earlier entry. The reader shows the chain from the newest entry back to
   the root, so abandoned branches drop out. Sidechain entries (subagents)
   are left out.
3. The reader follows the conversation id the Claude hooks report, so
   `/clear` and resumed conversations switch the view along. It polls the
   file only while it is on screen, and reads and parses on a worker thread.
4. The composer types into the terminal with the same path as
   `agtkctl session input`. Esc sends Escape, which interrupts Claude.
   Prompts that need the TUI (permissions, dialogs, menu commands) are not
   rebuilt: the reader shows that Claude is waiting and offers the terminal.
5. Rendering is native GTK, with markdown turned into Pango markup by
   pulldown-cmark, not WebKit: it matches the rest of the chrome and costs
   no web process per session. Only blocks that changed are rebuilt, and a
   growing run of tool calls updates in place so unfolded calls stay open.
6. The choice is one global preference (`readerView`): every Claude session,
   in every window, shows the reader or the terminal together. A choice per
   session made switching sessions jump between the two.
