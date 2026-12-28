# The shelf

## Status

Accepted on 2026-12-28.

## What it is for

The user works on a project or does not. Without work on it, its sessions still filled
the project list and the queue. Parking was the only way out, one session at a time: on
2026-12-21 nine sessions of one project were parked within eight seconds. After that,
all sessions of the project were parked, and nothing told which ones had been in use and
which ones had been put away long before.

## Decisions

1. The word is Shelve, with Bring Back as its opposite. Park and Resume are taken by one
   session, and Close means that work is finished.
2. Shelving stops the sessions. Focus mode already hides sessions that keep running. An
   agent that works out of sight can ask something that nobody sees, and it takes memory.
3. A session that ran gets a mark, `shelved`, and starts again when the project comes
   back. Parked and exited sessions get none, so they come back as they were. The mark is
   apart from `parkedAt`: that one says "not now" about one session, and has to survive.
4. The project has the state, in `shelvedAt` of its settings. Whether a session shows
   follows from its project, so there is no second list to keep in step.
5. A shelved project is silent. What comes in shows only on its row under Shelved: updates
   on the user's own pull requests, and parked sessions that reached their day. The cost
   is that a comment of a colleague waits there until the user looks. The user agreed to
   that.
6. agtk keeps polling the project's pull requests for that row, but starts no automatic
   reviews and removes no merged ones.
7. An agent that was in the middle of a turn comes back in Your Turn, with the reason. Its
   conversation resumes, but the turn does not go on by itself, and nothing else would
   tell the user. A parked session says the same on its row while it is parked.
8. agtk asks before it shelves only when an agent is at work or a session cannot come back
   as it was. Otherwise it shelves right away, with Bring Back in the message.
9. Nothing starts in a shelved project. A new session there would run out of sight, and
   bringing the whole project back for it would start agents that nobody asked for. So
   it is refused, with what to do first.
10. Shelved starts folded each time agtk starts. The Start menu lists the shelved projects
    too, because the queue has no project rows.
11. There is no MCP tool. Only the user can put an ask away, and shelving puts away every
    ask of the project.

## When agtk stops in between

The marks and the project are saved before the first session stops. When agtk starts and
finds a session that runs in a shelved project, it stops that session and marks it. When
it finds a marked session in a project that is not on the shelf, the project was coming
back: the session joins the ones agtk offers to resume.

A project can be shelved and brought back while its sessions still stop or start. A
session keeps its mark until its successor runs, so it cannot be lost in between.
