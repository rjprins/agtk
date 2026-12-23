# News between agents

## Status

Accepted on 2026-12-22.

## What it is for

A manager agent starts other agents and gives them work. agtk showed the user
when one of them was done, but nobody told the manager, so it had to poll or the
user passed it on. The other way round, an agent could only type into its
manager's terminal with `send_input`, in the middle of a turn or of what the user
was typing, and with a session id that changes when the manager restarts.

agtk hands out no work itself. The manager decides who does what and whom it
wants to hear about; agtk only carries the news.

## Decisions

1. The manager turns it on and off per session, with `notify_when_done`. It is
   not on for every agent it starts: some it waits for itself, and each prompt
   costs a turn.
2. It stays on for later turns, because a manager often sends an agent more work.
   Each stop is told once. An agent that already rests when it is followed is no
   news; the answer to the tool call shows its state.
3. A stop is the end of a turn, a question, a wait on others, an exit or a close.
   All of them mean that the agent does not go on by itself, and a manager that
   heard only of finished work would wait for a stuck agent without end. An agent
   that still waits for agents it started itself has not stopped, and neither has
   one the user parked.
4. As with [PR news](0004-pr-agent-notifications.md), every tick works out the
   stop from the session as it is, so one that no longer applies is never sent.
   Saved is only who follows whom, and whether the agent worked since its
   follower last heard.
5. `message_manager` goes to the agent that started the session, never to one the
   sender picks. agtk knows that one also after a restart. Its text is saved until
   it is delivered.
6. Delivery is that of the PR news: the reader has rested for five seconds with
   its input box on screen and nothing in it that the user typed. All there is to
   tell goes in one prompt. A message waits up to fifteen seconds for its sender
   to end the turn, when the reader follows it, because agents often report as the
   last thing they do.
7. Following in a circle is refused, also through other agents. Each would wake
   the next one without end.
8. The prompt says that a message comes from an agent and gives no permission on
   the user's behalf. An agent can pass on text it read elsewhere.
9. When the reader had reported that it waits on others, the prompt says that it
   ended that report; see [PR news](0004-pr-agent-notifications.md#news-ends-a-report-that-the-agent-waits-on-others).
