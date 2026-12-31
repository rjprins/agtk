# Board

## Status

Accepted on 2026-12-23. Beads is the first ticket system and Azure DevOps the
second, built the same day. A project without one has its sessions as tasks since
2026-12-24. Todoist is meant to follow. What an agent asks about a task, and what a
finished agent does to a card, changed with [asks](0014-asks.md) that day.

## What it is for

agtk only knew sessions, so a session was also the memory of a piece of work. It
could not be closed, so it was parked, and nothing showed how the whole job stood.
On 2026-12-23 22 of 37 sessions belonged to two jobs, four of them to tasks that
were closed already, and work without a session, such as a review, did not show.

The idea comes from Paperclip, where the task is what you look at and agent
sessions come and go under it. Its own task store, comments and budgets are left
out: the tasks are in a ticket system already.

## Decisions

1. A board belongs to a ticket system, and a project points to one. Beads keeps
   its tasks in the project, so there the two are the same. A Todoist board would
   serve several projects, and Azure DevOps has the whole team's work.
2. The columns are the ticket system's own states. They differ per system, and one
   set for all would hide what the team means by them.
3. A task's state and a session's state are different things. The first says how
   far the work is and changes over days. The second says what an agent does now.
   Whose move a task is follows from both and from its dependencies, so nobody has
   to keep it up to date.
4. Whose move it is and the dependencies say what to do next, more than the state
   does. So they decide the color and the order of the cards. In the first data
   four reviews that were not marked urgent held up half of all the open work.
5. A list grouped by whose move it is was drawn too. It was harder to read than
   the board, and mixing it with states and epics on one page was worse. There is
   one grouping on a page: the columns.
6. agtk reads and never writes. A moved card would change a ticket that colleagues
   see, and agents move most tickets as they work. `bd` runs with `--readonly`.
7. A session is tied to a task by the task's ID in its name or in its worktree's
   name. People and agents did that already, it needs no store of its own, and it
   works for closed conversations too. An agent started from a card gets the ID in
   its name.
8. On the board a question of a parked session counts, though the queue keeps it
   silent. Parking puts a session out of sight; the board is about the task.
9. The count of what a task holds up is as good as the dependencies in the ticket
   system. A task that nothing depends on can still matter most.

## Azure DevOps

10. The user chooses which epics show, and gets all tickets in them. Their own
    tickets outside those are "Other work". The project had 341 open tickets of the
    whole team, too many for one board, and only 48 had the user's name on them. Most
    tickets of the epic the user works on have nobody's name, so the assignee alone
    is not enough either. The choice is kept per project in agtk.
11. In review and in testing are the move of others. In the 120 days before, 53 of
    the user's tickets were closed and colleagues closed them all, most of them one
    colleague. As "your turn", 44 finished tickets would hide the few that need
    the user.
12. A ticket in testing holds nothing up. The next ticket is built on merged code
    and does not wait until someone has tested it. An opened card says which of the
    tickets before it are still in testing.
13. The user's own open pull request says more than the state In review does, so its
    news makes the ticket the user's move. agtk follows those already, so the board
    asks nothing extra for it.
14. Azure DevOps puts In Progress, In review and Ready for testing in one category.
    A state with "review" or "test" in its name is read as such.
15. agtk reads through `az rest`: four or five calls, about two seconds. `az boards`
    needs one call per ticket for its links. The board has a queue of its own, so
    pull requests never wait for it.
16. Dependencies are the Predecessor links in Azure DevOps, not a list in agtk or in
    the user's notes. Then there is one place for them, and colleagues see them too.

## Getting to the board

Added on 2026-12-24, after a first day of use. The user keeps the sidebar on the
Queue view, where the board was three clicks away, and the project list was too
full of sessions to go through for it.

17. The way to the board is a button in the header above every session, always in the
    same place. The same button goes back, so a look at the board costs two clicks.
18. The board opens with the ticket of the session the user came from, and what comes
    before and after it. A session without a ticket opens the board and no card.
19. A session outside a project still has the button. It goes to the board looked at
    last, and the board's title leads to the others.
20. A session shows its ticket in a bar of its own, with the words and the color of its
    card. agtk reads the ticket system for it every five minutes, not every minute as
    for the board: the bar is there to glance at.

## Projects without a ticket system

Added on 2026-12-24.

21. There the sessions are the tasks. The user already used them as such: most have a
    name that reads like a ticket.
22. Every project has a board of its own, also when it has only one or two sessions.
    One board for all these projects together was offered and turned down.
23. The columns are In progress, Parked and Done. "Your turn" and "Working" are not
    columns: an agent changes between them all day, and the queue shows that already.
    The color of a card says it, as on the other boards.
24. Done is what the board adds to the queue: what was finished, with a way back to it.
    It has the closed conversations of the last two weeks from the agents' logs, so
    agtk keeps no list of its own. In that time agtk itself had 51.
25. Such a session has no bar with its ticket, which would only repeat its name.

## The columns

Added on 2026-12-26, at the user's request.

26. The plus is above the first column for work that has started, on every board. It
    opens the launch dialog, as the plus of a project in the sidebar does.
27. Only the finished tasks fold away: the other columns have the work to look at.
    They fold to a strip and do not disappear, so there is always a way back. It is
    one choice for all boards, as it is about the user and not about a project.

## The opened card

Added on 2026-12-28, at the user's request.

28. An opened card is a page of the right sidebar. It used to have a panel of its own
    in the board, so with the sidebar open there were two panels next to each other,
    and only one of them could change its width.
29. The page is there only while the board shows a card. The sidebar opens for it, and
    afterwards goes back to its page, or closes if it was closed. So a look at a card
    changes nothing for the sessions, and agtk does not save the page as the user's choice.
30. The page has no close button, as the sidebar has one right above it. Closing the
    sidebar on a card closes the card.
31. In a narrow window the right sidebar lies over the board, as it does over a session.

## Sessions without a task

Added on 2026-12-28, at the user's request.

32. A running session without a card stands in a row above the columns. A manager
    works on no ticket of its own, so a board with a ticket system showed it only
    while it asked something. Above, because the columns take all the height there is:
    below them the row would be out of sight or take their room.
33. The row has every such session and not only managers. agtk cannot tell a manager
    that has not started an agent yet from another session, and a PR review has no
    card either. So each running session of the project is on its board once: on a
    card or in the row. Managers come first and say how their agents stand.
34. Parked sessions stay out of it, as the row is about what runs now. What they ask
    still stands above the board.
35. New Session is a button with a label above the board, next to the plus of
    decision 26. The plus is small, and scrolls away with its column on a wide board.

## From a card to its session

Added on 2026-12-28, at the user's request.

36. A double-click on a card goes to its session. The first click opens the card right
    away, as it always did: waiting to see whether a second one follows would make every
    look at a card slower. So the sidebar shows for a moment on the way to the session.
37. The second click counts for the card of the first one. The sidebar that opens makes
    the columns narrower, so another card can be under the pointer by then.
38. A closed session is not resumed this way, as that starts an agent. The card opens,
    with Resume in it.

## Pull requests

Added on 2026-12-31, at the user's request.

39. A card links to the pull requests of its sessions. The link lies over the card, as
    the close button does, so a click on it does not open the card. It has the colors of
    the PR button in the sidebar: filled while it is in review, blue when it is the
    user's own.
40. For Azure DevOps the links come from what agtk follows already. A card also has the
    open pull requests linked to its ticket: a ticket often waits for its review after
    its session was closed.
41. For GitHub agtk had nothing. Claude writes the pull request an agent worked on in its
    log, also one of a contributor, which the branch would not lead to. Four sessions in
    three months of logs have it. Codex does not write it, so there, and for a pull
    request made another way, the session's branch leads to it. Only a branch in one of the project's own remotes
    counts, and never the default branch.
42. One question to GitHub answers for all sessions of a board, in about half a second.
    It has no part in the queue, the news to agents or the sidebar: those follow reviews
    and builds in Azure DevOps, and the request was for the board.
43. A merged pull request stays on the card and one that was closed without a merge does
    not, as for a session in the sidebar.

## Not decided

A session exists once it is started, so this board does not show work that is still to
do. A To do column would need a task list of agtk's own.


The queue lists what agents ask and the sessions, since 2026-12-24; see
[asks](0014-asks.md). Whether it should list tasks, and how to say "not now" about a
task, waits until the board has been used for a while.
