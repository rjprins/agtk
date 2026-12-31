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
   agtk only puts what the parser finds in widgets, with the same nesting. On
   2026-12-28 a crate that has such widgets, `gtk4cmark` 0.1.0, was not good
   enough: it drops quotes and ignores the alignment of tables.
6. The choice is one global preference (`readerView`): every Claude session,
   in every window, shows the reader or the terminal together. A choice per
   session made switching sessions jump between the two.
7. Editing an earlier prompt works Claude's `/rewind` menu in the terminal,
   because Claude offers no other way to go back in a running session. agtk
   reads the screen after every key and stops when it does not see what it
   expects, so a changed menu gives an error, not a wrong choice. It picks
   "Restore conversation", never the files. Claude only goes back when the
   edited prompt is sent, so an edit can be cancelled. Going back to the very
   first prompt is not logged as a branch; the reader recognises it by the
   empty leaf and the new starting context Claude logs after it.
8. Messages Claude has not taken yet come from the `queue-operation` entries in
   the log. Taking one out does not say which: the user's messages go before
   automatic ones, oldest first.
9. Headless was weighed again on 2026-12-14 and still not chosen. The messages
   agtk would have to send are not documented for other languages than
   TypeScript and Python, Remote Control is documented only for terminal
   sessions, and permissions, questions and the menus would have to be rebuilt.
   Reasons to look again: the `/rewind` menu proves too fragile, or opening the
   terminal for permissions becomes the main annoyance.
10. Up and Down in the composer go through Claude Code's own prompt history
    (`history.jsonl` in its config directory), not the prompts in the
    transcript or agtk's history of the session. That is the list Up gives in
    Claude's terminal: it outlives `/clear` and an agtk restart, and holds
    the project's other conversations too. As Claude does, the conversation's
    own prompts come first, and the pasted text that Claude keeps apart is
    put back in.
11. What Claude writes right before a tool call can reach the log as a summary in
    a `thinking` block, in an entry with `thinkingDisplay` set to `updates`. The
    reader shows it as prose, marked as a summary, and it counts as a message of
    the agent for the suggested replies and the asks. Its reasoning is an empty
    block in such an entry. The Claude API documents this as
    [progress updates](https://platform.claude.com/docs/en/build-with-claude/thinking/progress-updates);
    the field in the log is not documented. Until 2026-12-31 the reader folded
    these away as thinking, so an answer that came with a tool call seemed missing.
