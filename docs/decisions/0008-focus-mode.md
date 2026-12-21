# Focus mode

Focus mode shows only a chosen set of sessions in the session list. It is for
a focus block: the user, or the work assistant, picks the sessions for the
block, and the rest stay out of sight until the block ends.

Decisions:

1. The state is a set of session ids and an on/off flag, kept in the
   `focusMode` preference. Both survive a restart of agtk. Exiting keeps the
   set, so the next block can start from it.
2. Only an explicit exit shows the hidden sessions again: the bar over the
   session list, Exit Focus Mode in the main menu, `agtkctl focus exit` or
   `exit_focus_mode`. A jump to a hidden session from the Brief, the Updates
   page or a worktree tab shows a toast and does nothing. `select_session`,
   `open_diff` and `open_file` refuse it with `OPERATION_REFUSED`.
3. Hidden sessions keep running. They leave the session list, the main
   area's tabs and session navigation. A project without a session in focus
   leaves the list too, and so does Inactive Projects.
4. Every session that starts while focus mode is on joins the set, also one
   that an agent or script starts. The assistant that starts work during a
   block means it to be seen. An automatic PR review has no window that
   started it: it joins the focus set that holds the most sessions of its
   project, since that window is where the user works on the project.
5. A session that replaces another one keeps its side. Restart Agent and a
   resume after a reboot start a new session with a new id, so the launch
   carries whether the old one was hidden. A closed session leaves the set.
   Focus mode stays on when the set becomes empty: the bar still shows the
   way out.
6. The pinned session always shows, whether or not it is in the set. Its
   panel is in view anyway, and it is often the assistant that runs the
   block. `list_sessions` reports the set as it is, without the pinned
   session added.
7. The set is chosen in a dialog that lists every session by project, not
   with marks in the session list, because hidden sessions are not in the
   list. `enter_focus_mode` replaces the set and refuses unknown ids, so an
   assistant cannot hide everything by mistake.
