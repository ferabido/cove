// Boards (E21.3): drag and drop with the pointer and full keyboard operation on top of plain forms.
// A move is applied to the page at once and sent with the neighbours it landed between and the version of
// the board; on a stale board or any error the board is loaded again from the server and a notice says so.
import { fetchPage, replaceFrom } from "cove/fragment.js";

const THRESHOLD = 5;
let queue = Promise.resolve();
let generation = 0;
let drag = null;
let picked = null;
let moving = false;

const board = () => document.getElementById("board");
const cardsOf = (list) => [...list.querySelectorAll(":scope > .board-card:not([hidden])")];
const fmt = (text, vars) => text.replace(/\{(\w+)\}/g, (_, key) => vars[key] ?? "");

function where(card) {
  const list = card.parentElement;
  const all = cardsOf(list);
  return {
    title: card.dataset.title,
    column: list.closest(".board-col").dataset.title,
    pos: all.indexOf(card) + 1,
    n: all.length,
  };
}

function say(key, card) {
  const root = board();
  const live = root?.querySelector("#board-live");
  if (!live) return;
  live.textContent = "";
  requestAnimationFrame(() => (live.textContent = fmt(root.dataset[key], where(card))));
}

function notice(kind) {
  const root = board();
  const box = root?.querySelector("#board-notice");
  if (!box) return;
  box.querySelector("div").textContent = root.dataset[kind === "stale" ? "msgStale" : "msgFailed"];
  box.hidden = false;
}

async function reload(kind) {
  generation += 1;
  try {
    const page = await fetchPage(location.href);
    // The swap may run in a view transition: say it once the new board is in.
    document.addEventListener("cove:swapped", () => notice(kind), { once: true });
    if (page && replaceFrom(page.doc, ["board"])) return;
  } catch {
    // Fall through to a full reload.
  }
  location.reload();
}

function snapshot(card) {
  const list = card.parentElement;
  return { list, next: card.nextElementSibling };
}

function restore(card, origin) {
  origin.list.insertBefore(card, origin.next);
}

function commit(card, origin) {
  const list = card.parentElement;
  const siblings = cardsOf(list);
  const at = siblings.indexOf(card);
  const above = siblings[at - 1]?.dataset.card ?? "";
  const below = siblings[at + 1]?.dataset.card ?? "";
  if (list === origin.list && card.nextElementSibling === origin.next) return;
  card.classList.add("is-pending");
  const mine = generation;
  queue = queue.then(() => (mine === generation ? send(card, list.dataset.column, above, below) : null));
}

async function send(card, column, above, below) {
  const root = board();
  const body = new URLSearchParams({ column, above, below, if_version: root.dataset.version });
  try {
    const response = await fetch(`${root.dataset.cardsUrl}/${card.dataset.card}/move`, {
      method: "POST",
      credentials: "same-origin",
      headers: {
        Accept: "application/json",
        "x-csrf-token": root.dataset.csrf,
        "content-type": "application/x-www-form-urlencoded",
      },
      body,
    });
    const data = await response.json().catch(() => ({}));
    if (response.ok && data.ok) {
      root.dataset.version = data.version;
      card.classList.remove("is-pending");
    } else await reload(response.status === 409 ? "stale" : "failed");
  } catch {
    await reload("failed");
  }
}

// ---- pointer

function insertAt(list, card, y) {
  for (const other of cardsOf(list)) {
    if (other === card) continue;
    const box = other.getBoundingClientRect();
    if (y < box.top + box.height / 2) return list.insertBefore(card, other);
  }
  list.append(card);
}

function over(card, x, y) {
  const hit = document.elementFromPoint(x, y)?.closest(".board-col");
  const list = hit?.querySelector(".board-cards");
  if (list) insertAt(list, card, y);
}

function onDown(event) {
  const root = event.currentTarget;
  if (event.button !== 0 || !root.dataset.write) return;
  const card = event.target.closest(".board-card");
  if (!card || event.target.closest("a, button, summary, input, select, textarea, details")) return;
  drag = { card, x: event.clientX, y: event.clientY, started: false, origin: snapshot(card), ghost: null };
}

function startDrag() {
  const { card } = drag;
  const box = card.getBoundingClientRect();
  drag.ghost = card.cloneNode(true);
  drag.ghost.classList.add("board-ghost");
  drag.ghost.style.width = `${box.width}px`;
  drag.dx = drag.x - box.left;
  drag.dy = drag.y - box.top;
  document.body.append(drag.ghost);
  card.classList.add("is-placeholder");
  drag.started = true;
}

function onMove(event) {
  if (!drag) return;
  if (!drag.started) {
    if (Math.hypot(event.clientX - drag.x, event.clientY - drag.y) < THRESHOLD) return;
    startDrag();
  }
  drag.ghost.style.left = `${event.clientX - drag.dx}px`;
  drag.ghost.style.top = `${event.clientY - drag.dy}px`;
  over(drag.card, event.clientX, event.clientY);
}

function endDrag(cancel) {
  const current = drag;
  drag = null;
  if (!current?.started) return;
  current.ghost.remove();
  current.card.classList.remove("is-placeholder");
  if (cancel) restore(current.card, current.origin);
  else {
    commit(current.card, current.origin);
    say("msgDrop", current.card);
  }
}

// ---- keyboard

function focusCard(card) {
  moving = true;
  card.focus();
  moving = false;
}

function pickUp(card) {
  picked = { card, origin: snapshot(card) };
  card.classList.add("is-picked");
  say("msgPickup", card);
}

function drop(cancel) {
  const { card, origin } = picked;
  picked = null;
  card.classList.remove("is-picked");
  if (cancel) {
    restore(card, origin);
    focusCard(card);
    say("msgCancel", card);
  } else {
    commit(card, origin);
    say("msgDrop", card);
  }
}

function step(card, key) {
  moving = true;
  try {
    return place(card, key);
  } finally {
    moving = false;
  }
}

function place(card, key) {
  const list = card.parentElement;
  const all = cardsOf(list);
  const at = all.indexOf(card);
  if (key === "ArrowUp" && at > 0) list.insertBefore(card, all[at - 1]);
  else if (key === "ArrowDown" && at < all.length - 1) list.insertBefore(card, all[at + 1].nextSibling);
  else if (key === "ArrowLeft" || key === "ArrowRight") {
    const col = list.closest(".board-col");
    const next = key === "ArrowLeft" ? col.previousElementSibling : col.nextElementSibling;
    const target = next?.querySelector(".board-cards");
    if (!target) return false;
    const there = cardsOf(target);
    target.insertBefore(card, there[Math.min(at, there.length)] ?? null);
  } else return false;
  card.focus();
  say("msgMove", card);
  return true;
}

function neighbour(card, key) {
  const list = card.parentElement;
  const all = cardsOf(list);
  const at = all.indexOf(card);
  if (key === "ArrowUp") return all[at - 1];
  if (key === "ArrowDown") return all[at + 1];
  let col = list.closest(".board-col");
  for (;;) {
    col = key === "ArrowLeft" ? col.previousElementSibling : col.nextElementSibling;
    if (!col) return null;
    const there = col.querySelector(".board-cards") && cardsOf(col.querySelector(".board-cards"));
    if (there?.length) return there[Math.min(at, there.length - 1)];
  }
}

function onKey(event) {
  const card = event.target;
  if (!(card instanceof Element) || !card.matches(".board-card")) return;
  const write = board().dataset.write;
  if (picked) {
    if (picked.card !== card) return;
    if (event.key === " " || event.key === "Enter") drop(false);
    else if (event.key === "Escape") drop(true);
    else if (!step(card, event.key)) return;
    event.preventDefault();
  } else if ((event.key === " " || event.key === "Enter") && write) {
    pickUp(card);
    event.preventDefault();
  } else if (event.key.startsWith("Arrow")) {
    const next = neighbour(card, event.key);
    if (next) focusCard(next);
    event.preventDefault();
  }
}

function onFocusIn(event) {
  const card = event.target;
  if (!(card instanceof Element) || !card.matches(".board-card")) return;
  for (const other of board().querySelectorAll(".board-card[tabindex='0']")) other.tabIndex = -1;
  card.tabIndex = 0;
}

function onFocusOut(event) {
  if (picked && !moving && event.target === picked.card) drop(true);
}

// ---- filter

function applyFilter() {
  const form = document.getElementById("board-filter");
  const root = board();
  if (!form || !root) return;
  const q = form.elements.q.value.trim().toLowerCase();
  const state = form.elements.state.value;
  for (const card of root.querySelectorAll(".board-card")) {
    card.hidden = !(card.dataset.text.includes(q) && (!state || card.dataset.state === state));
  }
}

function init() {
  const root = board();
  if (!root) return;
  const first = root.querySelector(".board-card");
  for (const card of root.querySelectorAll(".board-card")) {
    card.tabIndex = card === first ? 0 : -1;
    if (root.dataset.write) card.setAttribute("aria-roledescription", "draggable card");
  }
  root.addEventListener("pointerdown", onDown);
  root.addEventListener("keydown", onKey);
  root.addEventListener("focusin", onFocusIn);
  root.addEventListener("focusout", onFocusOut);
  applyFilter();
}

document.addEventListener("pointermove", onMove);
document.addEventListener("pointerup", () => endDrag(false));
document.addEventListener("keydown", (event) => {
  if (drag && event.key === "Escape") endDrag(true);
});
document.getElementById("board-filter")?.addEventListener("submit", (event) => {
  event.preventDefault();
  applyFilter();
});
document.getElementById("board-filter")?.addEventListener("input", applyFilter);
document.addEventListener("cove:swapped", (event) => {
  if (event.target.id === "board") init();
});
init();
