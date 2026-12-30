# The queue on the phone

Agents wait for an answer when their user is away from the desk. agmux, agtk's
predecessor, was a web app for that reason, and its terminal in the browser never
worked well. The queue, the reader and the asks are text and buttons, so those
can go to the phone without a terminal.

Decisions:

1. The page has the queue, a session's conversation with a message box, and the
   panel of its asks. It is no second agtk: what needs a terminal, a diff or the
   review comments stays on the computer.
2. agtk itself serves the page. The queue's groups and the asks only exist in its
   window, and an answer has to go the same way as one from the panel: closing
   the ask, waiting for an agent that cannot take it, starting one that stopped.
3. An answer from the phone changes nothing in what a window shows. The panel's
   own steps, such as going on to the next ask, are apart from handing over the
   answer.
4. The page is on a Unix socket in agtk's private runtime directory, not on a
   port. `tailscale serve` runs as root and can reach it; other users, and web
   pages that try localhost, cannot. So its header with the login name can be
   trusted: Tailscale removes the ones a client sends itself.
5. Only the login that owns this computer gets an answer, also for the page
   itself. agtk asks `tailscale status` who that is, so there is nothing to set
   up. A device with a tag has no owner, and Funnel gives no login: both are
   refused. There is no password of agtk's own.
6. Agents often run without permission prompts, so a message to one is as good as
   a shell. What changes something needs a header that another site cannot send
   without agtk's consent, which it never gives.
7. An agent's text can come from anywhere. It becomes HTML from the same blocks
   as the reader, with a short list of tags and only links to the web. The
   content policy runs no script but the page's own.
8. The page asks for news every few seconds while it is in view. A stream would
   be faster, but it has to survive a phone that sleeps and changes networks. A
   conversation is only sent again when its log grew.
9. A message has a key, so one that is sent again after a lost connection arrives
   once. An ask takes one answer.
10. A message is refused when the agent does not show its message box. In a
    dialog the text would be taken for a choice.
11. The page is plain HTML, CSS and JavaScript inside the binary, with no build
    step. An open page loads again after agtk is updated.
12. It is off until the user turns it on.

Not done: notifications, dialogs in the terminal, review comments, putting an ask
off, files and diffs, and a conversation view for Codex.
