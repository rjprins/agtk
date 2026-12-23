# Board

## Status

Accepted on 2026-12-23. Beads is the first ticket system. Azure DevOps and
Todoist are meant to follow.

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

## Not decided

The queue still lists sessions. Whether it should list tasks, and how to say "not
now" about a task, waits until the board has been used for a while.
