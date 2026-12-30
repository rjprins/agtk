# Review comments to decide one by one

An agent that reviews a pull request ends with comments to post. They were in a
long `REVIEW.md`, and the user had to tell the agent in words which ones to post
and what to change. Now they are in Your Turn, one at a time, with Approve, Edit
and Reject. agtk posts the approved ones.

The idea comes from Dino Hensen's "ade", where a review gives separate drafts.

Decisions:

1. A review is one ask, not one per comment. It has one row in Your Turn, and
   its comments are pages in the panel of that ask. After a decision the panel
   goes on to the next comment, as it goes on to the next ask after an answer.
2. The agent hands its comments over in a file, `REVIEW.json`, in the top folder
   of the review checkout. A review agent has no agtk tools, as it reads code
   from someone else, and a file works the same for Claude and Codex.
3. agtk tells the agent about the file when it starts the review: Claude in its
   system prompt, which it keeps after a restart, and Codex at the end of its
   prompt. So the review prompt or skill of the user stays as it is. A review
   that was started by hand works too when its agent writes the file.
4. agtk reads the file when the agent ends a turn. A comment keeps what the user
   decided as long as the agent leaves its text alone. New text has to be
   decided again.
5. A file that agtk cannot use goes back to the agent with the reason, at most
   twice. After that the user hears of it. A comment on a line that does not
   exist counts as such a mistake.
6. Nothing goes out before the user says so on the last page, which lists what
   will be posted. Approve alone posts nothing.
7. agtk posts the text itself, so what is on the pull request is what the user
   read. It first looks whether the pull request is still open and has no newer
   commits than those reviewed. If not, it says so and the user can post anyway.
8. A comment that is on the pull request already is not posted again: agtk
   compares the text with the threads there. So a try that failed halfway can be
   repeated, and it does no harm when the agent posted one itself.
9. What the user writes in the panel goes to the agent with the comment it is
   about, and settles nothing. That is also why a message in the session never
   closes a review, as it does with a single ask.
10. agtk does not vote. A vote is a decision about the pull request as a whole.
11. The author of the pull request controls the checkout. So agtk skips a
    `REVIEW.json` that came with the pull request or that is a link, and it
    takes the code it shows from the commit and not through the file system.
12. The file is on the ignore list of the repository that stays on this machine
    (`.git/info/exclude`). Otherwise each finished review would look like a
    checkout with edits.

Not done: other systems than Azure DevOps, comments on removed lines, and
shortcuts for the buttons.
