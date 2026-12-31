# PR news for running agents

## Status

Revised on 2026-12-22. agtk first sent new PR comments to linked agents on its
own. From 2026-11-11 it only showed them, with a button to send one. It now does
both: news on the user's own PR goes to the agent that works on it, and the
button stays for the rest.

## News on the user's own PR

Agents no longer watch their own PR, so without this nobody tells them that a
build failed. The news is: a failed build, a new comment, an approval or a vote
against, a merge conflict, and that the PR was merged or abandoned.

Sending everything to every linked agent is what went wrong before. So:

- Only the user's own PRs count. A comment there is nearly always for the agent
  that wrote the change; on someone else's PR it is not.
- One session per PR hears the news: two agents in a worktree must not both start
  on the same failed build. The one that heard it before goes on, else the first
  in the list that none of the others started. Review sessions hear nothing.
- Each poll works out the news from the PR as it is, and compares it with what
  the agent has heard. News that no longer applies is never sent. There is no
  queue to go stale, and what is saved is only ids, never the text of a comment.
- What is on a PR at first sight counts as heard, unless the PR was opened since
  the last poll: a build can fail before agtk first sees the PR.
- Votes and builds have their own ids, so a new approval after a reset, or a
  build that fails again, is news. A conflict is news again once it was solved.
- A merge is no news when the agent ended a turn after it. Someone completed the PR
  by hand, mostly the agent itself or its manager, who tells it. On 22 and 23
  December, 7 of 9 agents that heard of a merge already knew. A PR that was set to
  complete by itself is always told. agtk remembers that from before the merge, as
  Azure DevOps clears the field.
- The user's own comments are left out. The agent writes under the same name, so
  sending them would make it answer itself.

The prompt goes out once the agent has rested for five seconds with its input
box on screen. Text in the box holds it back only when the user typed it: a
suggested prompt looks the same on screen, and counting that as a draft once kept
news from arriving at all. Comments are quoted as untrusted input, long ones are
cut, and names cannot start a line of their own. The prompt says that the user did
not type it. An open question that agtk shows on the session's row need not be asked
again, and the prompt says so.

The prompt is kept short, since 2026-12-31: it had come to more words of instructions
than of news. Without an open ask it also told the agent to repeat a question agtk may
have missed. That is gone, as agtk keeps [asks](0014-asks.md) itself and makes one of a
question at the end of a message. A decision asked for without a question mark can
still get lost behind the news, when the agent did not report it and was not reminded.

PR polling goes on without window focus while an agent runs in an Azure DevOps
project, every four minutes instead of two, because each poll runs az a few times
per open PR. The session hosts do not poll: agtk has to run.

A failed build is a build policy whose last run is `rejected` and not expired, as
`az repos pr policy list` reports it. Azure DevOps documents the
[policy statuses](https://learn.microsoft.com/en-us/rest/api/azure/devops/policy/evaluations/list?view=azure-devops-rest-7.1),
but not the build's id and name in the evaluation's `context`; those follow from
what it returns. A pipeline that is no build policy is not seen.

## News ends a report that the agent waits on others

An agent reports with `set_waiting_on_others` that the next step is not the
user's. News starts a new turn, and a new turn ends the report. An agent that
answered "nothing to do" and did not report again then stood in Your Turn, with
nothing for the user to do.

agtk does not keep the report through a turn it started itself. It cannot tell
from an answer in plain text whether the agent now needs the user or is done. A
failed build, a conflict or a message from another agent does not end a report by
itself, so a question about one of those would stay hidden in Waiting on Others.
Missing that is worse than one session too many in Your Turn.

So the prompt says which report it ended, and asks the agent to report again
unless it needs the user or is done. That sentence is only there when there was a
report, also one that the news itself, such as an approval, had already ended.

Later: a check for agents that still forget it, by the local model that writes the
[suggested replies](0010-suggested-replies.md). It would only read an answer to
agtk's own news, without a report and without a closing question, and put the old
report back when the model says that others have the next step. In any other case,
also without Ollama, the session goes to Your Turn. In a trial on 2026-12-23 with
six examples in the prompt, `qwen3:4b` missed none of 16 answers that needed the
user, of which 12 were written for the trial, and recognised 9 of 12 answers to
news that did not. Its mistakes were all on the safe side, but two of the three
prompts without examples called nearly every answer the user's.

## The comments popover

The unresolved thread count in the PR bar above a session opens a popover with
the PR's comment threads. The PR poll already fetches every thread to count them,
so agtk keeps that text in memory with the PR and the popover opens at once. It
then fetches the threads again in the background, and shows the new list unless
it is unchanged or a reply is being written. The text is never saved to disk, so
right after a restart the popover waits for its first fetch. Open threads come first; each shows its file
and line and its comments with author and age.

In an agent session each comment has a send button. It asks the agent to look into
that comment, quoting its text and naming the PR, thread, file, line and author.
The text is marked as untrusted input, and control characters are replaced so a
comment cannot inject terminal sequences.

The request is submitted once the agent rests at its prompt: it waits while the
agent works or shows a permission dialog. Text in the input box does not hold it
back; the request is added after it and sent with it, because the user asked for
it now. A comment sent this way is not sent again as news.

Every comment also has a reply button. It opens a text box under the comment;
Reply, or Ctrl+Enter, posts the text to that comment's thread in Azure DevOps as
the signed-in az account, with the comment as its parent. az takes a request body
only from a file, so the reply goes through a private temporary file that is
removed after the call. A failed post keeps the text in the box. After a post the
threads are fetched again, so the reply shows up in the list.

Comment fields follow the
[Azure DevOps PR threads schema](https://learn.microsoft.com/en-us/rest/api/azure/devops/git/pull-request-threads/list?view=azure-devops-rest-7.1),
and replies the
[PR thread comments create API](https://learn.microsoft.com/en-us/rest/api/azure/devops/git/pull-request-thread-comments/create?view=azure-devops-rest-7.1).
