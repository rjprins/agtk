# Suggested replies

When an agent finishes its turn, three buttons under the session offer short
replies to its last message.

Decisions:

1. A local model in Ollama writes them, over its HTTP API on localhost. It
   costs no quota and the conversation stays on the machine. Only `qwen3:4b` is
   supported: `qwen3:1.7b` is faster but often answers as the agent.
2. agtk only asks for sessions on screen, one at a time, and once per turn. A
   request takes about two seconds on an integrated GPU.
3. The input is the agent's last message from the conversation log, with the
   user's prompt before it. The terminal screen would need each agent's layout
   taken apart.
4. A small model overlooks a question and copies from examples that do not fit.
   So agtk finds the closing question itself and names it in the prompt, and
   shows one example: for a question, or for a message without one. Without an
   example the model mixes up who is talking.
5. A click sends, because that is the point of the buttons. A reply that starts
   like a command (`/`, `!`, `#`, `$`, `@`) is never offered: the text comes
   from a model that read agent output, and one click would run it.
6. The row keeps its height when it is empty, so the terminal does not resize
   and redraw at the start and end of each turn. It takes no room when Ollama
   is missing or the feature is off.
7. The HTTP client is a few lines over a socket. Two requests to localhost do
   not justify a client library.
