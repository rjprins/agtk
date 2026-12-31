# News between agents

## Status

Accepted on 2026-12-22. Stops that ask nothing of the manager are held back since
2026-12-23.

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
   the user's behalf. An agent can pass on text it read elsewhere. How to read more of
   an agent is only there for a stop, as a message is in the prompt in full.
9. A stop that asks nothing of the manager starts no turn of its own; see below.
10. When the reader had reported that it waits on others, the prompt says that it
   ended that report; see [PR news](0004-pr-agent-notifications.md#news-ends-a-report-that-the-agent-waits-on-others).

11. What an agent asks goes to the agent that started it, also when that one does not
   follow it; see [asks](0014-asks.md). It is never held back.
12. An agent can start a session that is its equal, with `independent` on
   `launch_agent`. agtk then does not record who started it, since 2026-12-31. The words
   in the prompt alone were not enough: agtk still sent its asks to the agent that
   started it, and kept that agent waiting. It is a choice at the start and not the
   default, because most agents that start another one do need its result.

## Stops that are held back

On its first day this woke one manager with nine agents 73 times in seven hours.
In 21 of those turns it did something. Each turn reads the manager's whole
conversation again, which had grown to 610,000 tokens by the evening.

A held stop goes along with the next news for that manager. Without any, it is
told once the agent has rested for 30 minutes, so that a stuck agent is still
noticed. Held back are:

- the end of a turn, or a question, in work that only the user gave the agent, in
  its own session: they were there. agtk knows this from what is typed in its own
  terminal or reader. A prompt from another device counts as someone else's;
- a wait for something other than the manager or the user, such as a deploy or
  reviewers. Agents write the reason in their own words, so one that names the
  user, the manager's session or "manager" is told at once, and so is a wait
  without a reason;
- the same wait on the manager or the user as it heard last, when no agent has
  typed into the session since;
- the end of a turn that left a shell or agents running in the background. Those
  mostly start the next turn. This one is told after 10 minutes, because the shell
  can also be a server that never ends, with the agent done.

A message, a permission, a report of finished work, an exit and a close are never
held back. A stop that mattered and was not told yet still goes out at once when
the user types in the session after it.

Replaying that day with these rules left about 40 of the 73 turns. In the turns
that fell away the manager did nothing for the agent it heard about that this
agent did not already know.

## Stops that were none

Twice that day the manager heard that a turn had ended seconds after it began.

- agtk restarted while an agent worked, and took the state it had saved for the
  agent's state now. Until the agent's hook reports, or 30 seconds have passed, a
  session that agtk just connected to has not stopped.
- Claude reported a new turn, but its screen still showed the "Worked for" line of
  the turn before, which goes before the hook because Esc fires none. That line
  now counts only once the screen has changed after the prompt, or after 30
  seconds.
