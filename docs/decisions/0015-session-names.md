# Names that agents give their sessions

## Status

Accepted on 2026-12-28.

## What it is for

A session that the user started without a name was called "shop 5", after its
project. The user renamed such sessions by hand, or looked for the right one among
several of them. Sessions that an agent started had good names already, because
`launch_agent` asks for one.

## Decisions

1. The agent names its own session, once, as soon as it knows what the work is. The
   titles that Claude Code makes itself come from the first message, and that is often
   too early: a session that turned out to be about saving money was called after the
   shopping list it began with.
2. After that the name stays. The user finds a session by its name, so one that changes
   costs more than one that is a bit out of date. Of 602 sessions in the four weeks
   before, 26 had changed name, nearly all of them once.
3. agtk keeps to this itself: it refuses a rename by the session's own agent unless agtk
   made up the name. For a rename that the user asks the agent for, there is
   `userAsked`. Other agents, such as a manager, can rename a session as before.
4. agtk stores that it made a name up, and does not guess that from how the name looks. A
   user can call a session "shop" on purpose. Sessions from before this have no such mark
   and keep their name.
5. The mark, and that the user renamed a session, go along when the session starts again.
   Before, a restart forgot the latter.
6. A fork has a made-up name too, as it goes its own way. An Always On session is not
   asked: it has no single task to be named after.
7. agtk asks with the prompt, through the hook that reports it, and again with the next
   one while there is no name. So a session that starts with "hi" gets its name later.
8. Claude Code takes the name over with the next prompt, through `sessionTitle` in the
   answer to that hook. agtk does not type `/rename` for it, as it does when the user
   renames a session. That counts as new work, so right after the first turn it would undo
   the agent's report that it is done, and it could land in a message that the user is
   typing.
9. A review keeps its name "review: PR #7", by which agtk finds its pull request.
10. Codex is left out. It has no hook for a prompt here, and agtk's MCP server does not
    know in which session its Codex runs.
