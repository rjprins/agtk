// The phone's view on agtk: the queue, a session's conversation and its asks.
// Text of agents only comes in as HTML that agtk made safe (src/web/render.rs),
// and as plain text everywhere else.
"use strict";

const QUEUE_INTERVAL = 4000;
const SESSION_INTERVAL = 2000;
const EARLIER_BLOCKS = 60;
const FOLDED_AT_FIRST = ["parked", "terminals"];

const $ = (id) => document.getElementById(id);

function element(tag, className, text) {
  const made = document.createElement(tag);
  if (className) made.className = className;
  if (text !== undefined) made.textContent = text;
  return made;
}

/** An element with HTML that agtk made. */
function prose(html, className = "prose") {
  const made = element("div", className);
  made.innerHTML = html;
  return made;
}

// Requests

class Refused extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

async function request(path, body) {
  const options = { signal: AbortSignal.timeout(20000) };
  if (body !== undefined) {
    options.method = "POST";
    options.headers = { "X-Agtk": "1", "Content-Type": "application/json" };
    options.body = JSON.stringify(body);
  }
  const response = await fetch(path, options);
  const type = response.headers.get("Content-Type") ?? "";
  // Tailscale answers itself while agtk is not running.
  if (!type.startsWith("application/json")) throw new Error("agtk is not running");
  const answer = await response.json();
  if (!response.ok) throw new Refused(response.status, answer.error);
  return answer;
}

const sessionPath = (id) => `/api/sessions/${encodeURIComponent(id)}`;

// What the user typed stays when the browser drops the page.

const drafts = {
  get: (key) => sessionStorage.getItem(`draft:${key}`) ?? "",
  set(key, text) {
    if (text) sessionStorage.setItem(`draft:${key}`, text);
    else sessionStorage.removeItem(`draft:${key}`);
  },
};

function fitHeight(box) {
  box.style.height = "auto";
  box.style.height = `${box.scrollHeight + 2}px`;
}

/** Shows the draft with this key in the box, unless it is there already. */
function loadDraft(box, key) {
  if (box.dataset.draft === key) return;
  box.dataset.draft = key;
  box.value = drafts.get(key);
  fitHeight(box);
}

function clearDraft(box, key) {
  drafts.set(key, "");
  if (box.dataset.draft !== key) return;
  box.value = "";
  fitHeight(box);
}

// Where the user is: the queue, or a session with maybe one of its asks

function place() {
  const parameters = new URLSearchParams(location.hash.slice(1));
  return { session: parameters.get("s"), ask: parameters.get("a") };
}

function address(session, ask) {
  const parameters = new URLSearchParams({ s: session });
  if (ask) parameters.set("a", ask);
  return `#${parameters}`;
}

let toastTimer;
function toast(text) {
  $("toast").textContent = text;
  $("toast").hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { $("toast").hidden = true; }, 5000);
}

function showTrouble(text) {
  $("trouble").textContent = text ?? "";
  $("trouble").hidden = !text;
}

/** The page changed on the computer: load it again, but not under the user's hands. */
let ownPage;
function checkPage(page) {
  ownPage ??= page;
  const isTyping = document.activeElement?.tagName === "TEXTAREA";
  if (page !== ownPage && !isTyping) location.reload();
}

// The queue

const ages = [[86400, "d"], [3600, "h"], [60, "m"]];
function age(since, now) {
  const seconds = Math.max(0, (now - since) / 1000);
  const [size, unit] = ages.find(([size]) => seconds >= size) ?? [];
  return size ? `${Math.floor(seconds / size)}${unit}` : "now";
}

const folded = {
  is(group) {
    const saved = localStorage.getItem(`folded:${group}`);
    return saved === null ? FOLDED_AT_FIRST.includes(group) : saved === "yes";
  },
  set: (group, isFolded) => localStorage.setItem(`folded:${group}`, isFolded ? "yes" : "no"),
};

function queueRow(item, now) {
  const row = element("a", item.isUnread ? "row unread" : "row");
  row.href = address(item.session, item.ask);
  row.append(element("span", "title", item.title));
  row.append(element("span", "age", item.since === null ? "" : age(item.since, now)));
  if (item.reason) row.append(element("span", "under reason", item.reason));
  const caption = element("span", `under state ${item.state}`, item.caption);
  // The dot says it in color.
  caption.append(element("span", "unseen", ` (${item.state})`));
  row.append(caption);
  const line = element("li");
  line.append(row);
  return line;
}

let shownQueue;
function showQueue(queue) {
  const shown = JSON.stringify([queue.groups, Math.floor(queue.now / 60000)]);
  if (shown === shownQueue) return;
  shownQueue = shown;
  const groups = queue.groups
    .filter((group) => group.items.length > 0 || group.name === "your-turn")
    .map((group) => {
      const section = element("details", group.name);
      section.open = !folded.is(group.name);
      section.addEventListener("toggle", () => folded.set(group.name, !section.open));
      const summary = element("summary", "", group.title);
      if (group.showsCount && group.items.length > 0) {
        summary.append(element("span", "count", String(group.items.length)));
      }
      section.append(summary);
      if (group.items.length === 0) {
        section.append(element("p", "nothing", "Nothing needs you now."));
      } else {
        const rows = element("ul", "rows");
        rows.append(...group.items.map((item) => queueRow(item, queue.now)));
        section.append(rows);
      }
      return section;
    });
  const top = $("queue").scrollTop;
  $("queue").replaceChildren(...groups);
  $("queue").scrollTop = top;
}

// A session

let open; // The session on screen and what is drawn of it.

function openSession(id) {
  open = { id, version: null, first: null, blocks: [], asks: "", session: null, isNew: true };
  $("blocks").replaceChildren();
  $("queued").replaceChildren();
  $("screen").hidden = true;
  $("earlier").hidden = true;
  $("ask").hidden = true;
  $("status").hidden = true;
  $("composer").hidden = true;
  $("title").textContent = "";
  $("caption").textContent = "";
  $("state").hidden = true;
}

function promptBubble(text, images) {
  const bubble = element("div", "prompt");
  const content = element("div", "long", text);
  bubble.append(content);
  content.addEventListener("click", () => content.classList.toggle("long"));
  if (images) bubble.append(element("small", "", images === 1 ? "1 image" : `${images} images`));
  return bubble;
}

function blockElement(block) {
  switch (block.kind) {
    case "prompt":
      return promptBubble(block.text, block.images);
    case "prose":
      return prose(block.html, block.isSummary ? "prose summary" : "prose");
    case "command": {
      const made = element("div", "command", block.text);
      if (block.output) made.append(element("pre", "", block.output));
      return made;
    }
    case "activity": {
      const made = element("details", "activity");
      made.append(element("summary", "", block.summary));
      const steps = element("ul");
      for (const step of block.steps) {
        const line = element("li", step.failed ? "failed" : "");
        line.append(element("b", "", step.title), ` ${step.detail}`);
        steps.append(line);
      }
      made.append(steps);
      return made;
    }
    case "turnEnd":
      return element("div", "turn-end", block.text);
    default:
      return element("div", "notice", block.text ?? "");
  }
}

function showBlocks(talk) {
  const container = $("blocks");
  // Earlier messages came in above, or the conversation started again.
  if (open.first !== talk.first) {
    container.replaceChildren();
    open.blocks = [];
    open.first = talk.first;
  }
  talk.blocks.forEach((block, index) => {
    const drawn = JSON.stringify(block);
    if (open.blocks[index] === drawn) return;
    const made = blockElement(block);
    const before = container.children[index];
    // A run of steps grows while the user has it open.
    if (before?.open) made.open = true;
    if (before) before.replaceWith(made);
    else container.append(made);
    open.blocks[index] = drawn;
  });
  while (container.children.length > talk.blocks.length) container.lastChild.remove();
  open.blocks.length = talk.blocks.length;
  $("earlier").hidden = talk.first === 0;
}

const isAtEnd = (view) => view.scrollHeight - view.scrollTop - view.clientHeight < 40;

/** The end, or the last prompt at the top when the answer to it is longer. */
function scrollToAnswer(view) {
  const prompts = $("blocks").querySelectorAll(":scope > .prompt");
  const last = prompts[prompts.length - 1];
  const end = view.scrollHeight - view.clientHeight;
  const top = last ? last.offsetTop - view.offsetTop - 12 : end;
  view.scrollTop = Math.min(end, Math.max(0, top));
}

function showSession(session) {
  const view = $("session");
  const follows = isAtEnd(view);
  open.session = session;
  $("title").textContent = session.name;
  $("caption").textContent = session.caption;
  $("caption").hidden = !session.caption;
  $("state").className = `state ${session.state}`;
  $("state").textContent = session.state;
  $("state").hidden = false;

  const talk = session.conversation;
  if (talk?.blocks) {
    showBlocks(talk);
    open.version = talk.version;
  }
  const queued = (talk?.queued ?? []).map((text) => {
    const bubble = element("div", "prompt queued", text);
    bubble.append(element("small", "", "Waits until the agent takes it"));
    return bubble;
  });
  $("queued").replaceChildren(...queued);
  const screen = session.screen ?? "";
  $("screen").hidden = !screen.trim();
  if ($("screen").textContent !== screen) $("screen").textContent = screen;

  showAsk(session);
  $("status").textContent = session.status ?? "";
  // It is about the message box, which an open ask covers.
  $("status").hidden = !session.status || $("composer").hidden;
  $("message").disabled = !session.takesMessage;
  $("composer").querySelector("button").disabled = !session.takesMessage;
  loadDraft($("message"), session.id);

  if (open.isNew) {
    open.isNew = false;
    scrollToAnswer(view);
  } else if (follows) {
    view.scrollTop = view.scrollHeight;
  }
  if (session.state === "ready" && document.visibilityState === "visible") {
    request(`${sessionPath(session.id)}/read`, {}).catch(() => {});
  }
}

$("earlier").addEventListener("click", async () => {
  const view = $("session");
  const fromEnd = view.scrollHeight - view.scrollTop;
  const from = Math.max(0, open.first - EARLIER_BLOCKS);
  const id = open.id;
  $("earlier").disabled = true;
  try {
    const session = await request(`${sessionPath(id)}?from=${from}`);
    if (open?.id !== id) return;
    showSession(session);
    view.scrollTop = view.scrollHeight - fromEnd;
  } catch (error) {
    toast(error.message);
  } finally {
    $("earlier").disabled = false;
  }
});

// An ask of the session, over the message box until the user folds it

const askKey = (session, ask) => `${session}/${ask}`;

function section(title, ...content) {
  const made = element("div", "section");
  made.append(element("h2", "", title), ...content);
  return made;
}

function askInView() {
  const asks = open?.session?.asks ?? [];
  const wanted = place().ask;
  const index = Math.max(0, asks.findIndex((ask) => ask.id === wanted));
  return { asks, index, ask: asks[index] };
}

function showAsk(session) {
  const { asks, index, ask } = askInView();
  $("ask").hidden = !ask;
  if (!ask) {
    open.asks = "";
    $("composer").hidden = false;
    return;
  }
  const isFolded = open.foldedAsk === ask.id;
  $("composer").hidden = !isFolded;
  $("ask-toggle").setAttribute("aria-expanded", String(!isFolded));
  $("ask-body").hidden = isFolded;
  $("ask-form").hidden = isFolded || ask.isReview;
  const drawn = JSON.stringify([ask, index, asks.length]);
  if (open.asks === drawn) return;
  const isOther = open.shownAsk !== ask.id;
  open.asks = drawn;
  open.shownAsk = ask.id;

  $("ask-title").textContent = ask.title;
  $("ask-pager").hidden = asks.length < 2;
  $("ask-count").textContent = `${index + 1} of ${asks.length}`;
  $("ask-previous").disabled = index === 0;
  $("ask-next").disabled = index === asks.length - 1;

  const context = [];
  if (ask.about) context.push(section("About", prose(ask.about)));
  if (ask.advice) context.push(section("Advice", prose(ask.advice)));
  if (ask.links.length > 0) {
    const links = element("ul", "links");
    for (const link of ask.links) {
      const line = element("li");
      if (link.url) {
        const anchor = element("a", "", link.label);
        anchor.href = link.url;
        anchor.target = "_blank";
        anchor.rel = "noopener noreferrer";
        line.append(anchor);
      } else {
        line.append(link.label, element("small", "", `${link.path} (on the computer)`));
      }
      links.append(line);
    }
    context.push(section("Look at", links));
  }
  if (ask.isReview) context.push(element("p", "nothing", "Decide on these comments on the computer."));
  $("ask-context").replaceChildren(...context);

  const answers = ask.isReview ? [] : ask.answers.map((answer) => {
    const button = element("button", answer.isAdvised ? "answer advised" : "answer", answer.text);
    button.type = "button";
    if (answer.result) button.append(prose(answer.result, "result"));
    button.addEventListener("click", () => sendAnswer(answer.text));
    return button;
  });
  $("ask-answers").replaceChildren(...answers);
  $("ask-text").placeholder = answers.length > 0 ? "Or your own answer, or a remark to go with one" : "Your answer";
  loadDraft($("ask-text"), askKey(session.id, ask.id));
  if (isOther) $("ask-body").scrollTop = 0;
}

$("ask-toggle").addEventListener("click", () => {
  const { ask } = askInView();
  open.foldedAsk = open.foldedAsk === ask.id ? null : ask.id;
  showSession(open.session);
});

for (const [id, step] of [["ask-previous", -1], ["ask-next", 1]]) {
  $(id).addEventListener("click", () => {
    const { asks, index } = askInView();
    location.replace(address(open.id, asks[index + step].id));
  });
}

let isSending = false;

/** Sends something once, with everything that sends out of reach meanwhile. */
async function send(action) {
  if (isSending) return;
  isSending = true;
  $("dock").inert = true;
  try {
    await action();
  } catch (error) {
    toast(error instanceof Refused ? error.message : "No connection to agtk. Try again: it arrives only once.");
  } finally {
    isSending = false;
    $("dock").inert = false;
    refresh();
  }
}

function sendAnswer(picked) {
  const { ask } = askInView();
  const { id } = open;
  const text = $("ask-text").value;
  if (!picked && !text.trim()) return;
  send(async () => {
    const path = `${sessionPath(id)}/asks/${encodeURIComponent(ask.id)}/answer`;
    const { note, next } = await request(path, { picked, text });
    clearDraft($("ask-text"), askKey(id, ask.id));
    toast(note ?? "Sent");
    // Back goes to the queue, however many asks the user went through.
    if (next) location.replace(address(next.session, next.ask));
    else if (note) location.replace("#");
    else location.replace(address(id));
  });
}

$("ask-form").addEventListener("submit", (event) => {
  event.preventDefault();
  sendAnswer();
});

$("composer").addEventListener("submit", (event) => {
  event.preventDefault();
  const { id } = open;
  const text = $("message").value.trim();
  if (!text) return;
  // Sent again after a lost connection, the same message has the same key.
  if (open.unsent?.text !== text) open.unsent = { text, key: messageKey() };
  const { unsent } = open;
  send(async () => {
    await request(`${sessionPath(id)}/message`, unsent);
    if (open?.unsent === unsent) open.unsent = null;
    $("toast").hidden = true;
    clearDraft($("message"), id);
    $("session").scrollTop = $("session").scrollHeight;
  });
});

function messageKey() {
  const bytes = crypto.getRandomValues(new Uint8Array(12));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

for (const box of document.querySelectorAll("textarea")) {
  box.addEventListener("input", () => {
    drafts.set(box.dataset.draft, box.value);
    fitHeight(box);
  });
  box.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) box.form.requestSubmit();
  });
}

// Keeping up with agtk, while the page is in view

let timer;
let round = 0;

async function refresh() {
  clearTimeout(timer);
  if (document.visibilityState !== "visible") return;
  const own = ++round;
  const { session } = place();
  try {
    if (session) {
      const query = new URLSearchParams();
      if (open.version !== null) {
        query.set("version", open.version);
        query.set("from", open.first);
      }
      const answer = await request(`${sessionPath(session)}?${query}`);
      if (own !== round) return;
      checkPage(answer.page);
      showSession(answer);
    } else {
      const queue = await request("/api/queue");
      if (own !== round) return;
      checkPage(queue.page);
      showQueue(queue);
    }
    showTrouble(null);
  } catch (error) {
    if (own !== round) return;
    if (error instanceof Refused && error.status === 404 && session) {
      toast(error.message);
      location.replace("#");
      return;
    }
    showTrouble(error instanceof Refused ? error.message : "No connection to agtk on your computer");
  }
  timer = setTimeout(refresh, session ? SESSION_INTERVAL : QUEUE_INTERVAL);
}

function goToPlace() {
  const { session } = place();
  $("queue").hidden = Boolean(session);
  $("session").hidden = !session;
  $("dock").hidden = !session;
  $("back").hidden = !session;
  if (!session) {
    open = null;
    $("title").textContent = "agtk";
    $("caption").hidden = true;
    $("state").hidden = true;
  } else if (open?.id !== session) {
    openSession(session);
  } else if (open.session) {
    open.foldedAsk = null;
    showSession(open.session);
  }
  refresh();
}

/** iOS lays the keyboard over the page instead of making it smaller. */
function fitScreen() {
  document.documentElement.style.setProperty("--height", `${visualViewport.height}px`);
  window.scrollTo(0, 0);
}

visualViewport?.addEventListener("resize", fitScreen);
window.addEventListener("hashchange", goToPlace);
document.addEventListener("visibilitychange", refresh);
goToPlace();
