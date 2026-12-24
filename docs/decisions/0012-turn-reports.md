# Reports of how a turn ended

## Status

Accepted on 2026-12-23. Since 2026-12-24 a question is an [ask](0014-asks.md), and a
turn without a report no longer goes to Your Turn. That replaces decisions 1, 2, 6 and
7 below; the rest still holds, with "ask" for "question".

## What it is for

The queue sorted sessions by what their agent does. Whose move it is had to be
read from the last message. A question got lost when anything came after it: on
2026-12-23 a manager asked something, its own timer then started a turn that
ended with "Nothing changed", and nothing on the screen told that a question was
open. Finished sessions looked the same as ones with a question.

The idea comes from Paperclip, where an agent has to leave each task in a state
that names the next step: done, in review with someone, or blocked by something.
Text in a comment does not count there.

## Decisions

1. An agent reports a question or finished work with `report_turn_end`. That
   others have the next step stays `set_waiting_on_others`. A turn that ends
   without a report goes to Your Turn, as before: agtk does not know, so the user
   looks.
2. A question stands until the user answers, whatever the agent does or says
   after it. It goes before Always On, before Working and before a later report
   that the agent waits on others. A drag to Waiting on Others goes before it, as
   that is the user's word.
3. Parked goes before everything. Parking is the user saying "not now", so a
   question there stays silent.
4. A line typed into the session is the answer, whoever typed it: a manager that
   answers with `send_input` counts too. A command, or a choice in a menu, does
   not.
5. A prompt that was not typed in agtk comes from the user's phone, a timer, a
   background task or agtk itself. Claude's hook reports all of them alike, with
   the prompt's id. Its log has that id with a `turnOrigin`, which is `human` only
   for the user. agtk leaves out what it sent itself, as a paste looks typed. When
   the log does not tell within fifteen seconds the question stays open: showing
   one that was answered is better than losing one. The fields come from Claude
   Code's logs and are not documented.
6. Agents forget to report. In the first try with a real agent it asked its
   question, reported nothing, and its timer buried the question. So when a turn
   ends without any report, agtk looks for a question near the end of the message
   in the log, as it does for the suggested replies, and keeps that one. It never
   replaces a question that already stands: that is the one a new message hides.
7. Finished work has no group of its own. The session stays in Your Turn, because
   the user still has the result to read, with a mark on its row and a Close
   button under it.
8. agtk checks a report of finished work against what it knows: an open question,
   the session's own open pull request, or an agent it started that still works.
   The refusal says what to report instead. The same check runs later, so the mark
   goes away when such a thing comes up.
9. Without a report agtk can still guess, with the model that writes the
   [suggested replies](0010-suggested-replies.md). A guess shows only under the
   session, as "Looks done", and does nothing else.

## Waits that nothing ends

A session in Waiting on Others is out of sight, so something has to bring it back.
A pull request and an agent it started do. A timer that a restart lost, or a
manager that was parked, does not, and then nobody would notice. So an agent can
say what ends its wait, and agtk brings the session to Your Turn when:

- the time it gave passed five minutes ago and no turn came of it;
- the session it waits for is closed, parked or exited;
- it gave neither, agtk has nothing to watch, and three days have passed. This
  one also counts for a session the user dragged there.

agtk does not wake the agent itself. Whether the wait is really over is for the
user or the agent to say, and a wake-up costs a turn.

## Parked

Parked had become both "later" and "finished", and it hid questions: of 28 parked
sessions, at least 7 ended with a question and 6 were done. It stays a silent
group all the same, with only its count in sight. What changes is that:

- each row says how the session stood when it was parked. For sessions parked
  before this, agtk looks once in their logs for the question they ended with;
- a session can be parked until a day. It comes back stopped, because starting an
  agent costs a turn and the user may only want to put it off again;
- an agent that parks a session does not silence its question.

## How good the guess is

Tried on 2026-12-23 with `qwen3:4b` on the last messages of real conversations,
only those that end without a question. With five examples in the prompt it
recognised all 26 finished ones in the first set, but on 46 messages kept apart it
called 5 of 10 unfinished ones finished. Three of those asked for a decision in a
plain sentence, such as "To start, reply OK". With two more examples of that kind,
on 44 new messages, it recognised about 16 of 19 unfinished ones. Most of what was
left were answers to a question of the user, so agtk does not ask the model then.
The labels are by hand, and some are open to debate.
