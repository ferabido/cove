// The diff component (src/code_pages/diff.rs): links with data-diff-swap="id" (expanding context, loading the
// next chunk of files) replace the element with that id in place, without touching the history. Without
// this script they are ordinary links.
import { fetchPage, replaceFrom } from "cove/fragment.js";

document.addEventListener("click", async (event) => {
  if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const link = event.target instanceof Element ? event.target.closest("a[data-diff-swap][href]") : null;
  if (!link || link.origin !== location.origin) return;
  event.preventDefault();
  link.setAttribute("aria-busy", "true");
  try {
    const page = await fetchPage(link.href);
    if (page && replaceFrom(page.doc, [link.dataset.diffSwap], true)) return;
  } catch {
    // Fall back to the navigation below.
  }
  location.assign(link.href);
});

// Viewed marks (E07.23): a checkbox in every file header, kept in the browser's local storage per page
// path. A viewed file is collapsed and its entry in the tree is dimmed. Without this script the checkbox
// stays hidden.
const storageKey = () => `cove:viewed:${location.pathname}`;

function loadViewed() {
  try {
    return new Set(JSON.parse(localStorage.getItem(storageKey()) || "[]"));
  } catch {
    return new Set();
  }
}

function saveViewed(set) {
  try {
    localStorage.setItem(storageKey(), JSON.stringify([...set]));
  } catch {
    // Storage is full or off: the marks last for this page view only.
  }
}

function treeLink(path) {
  return [...document.querySelectorAll("#diff-tree a[data-path]")].find((a) => a.dataset.path === path);
}

function showCount() {
  const output = document.getElementById("diff-viewed-count");
  if (!output || !output.dataset.msg) return;
  const links = [...document.querySelectorAll("#diff-tree a[data-path]")];
  const viewed = links.filter((a) => a.classList.contains("is-viewed")).length;
  output.textContent = output.dataset.msg.replace("{viewed}", viewed).replace("{total}", links.length);
  output.hidden = viewed === 0;
}

function mark(file, path, on, collapse) {
  file.toggleAttribute("data-viewed", on);
  if (collapse) file.open = !on;
  treeLink(path)?.classList.toggle("is-viewed", on);
}

function initViewed(root) {
  const set = loadViewed();
  for (const box of root.querySelectorAll("input[data-viewed]")) {
    if (box.dataset.ready) continue;
    box.dataset.ready = "1";
    const path = box.dataset.viewed;
    const file = box.closest("details.diff-file");
    box.closest("label").hidden = false;
    box.checked = set.has(path);
    if (box.checked) mark(file, path, true, true);
    box.addEventListener("change", () => {
      const now = loadViewed();
      if (box.checked) now.add(path);
      else now.delete(path);
      saveViewed(now);
      mark(file, path, box.checked, true);
      showCount();
    });
  }
  showCount();
}

// Next and previous file with j and k (not while typing, not with a modifier).
function files() {
  return [...document.querySelectorAll("details.diff-file")];
}

function goTo(file) {
  file.scrollIntoView({ block: "start" });
  history.replaceState(history.state, "", `#${file.id}`);
  file.querySelector("summary")?.focus({ preventScroll: true });
}

document.addEventListener("keydown", (event) => {
  if (event.metaKey || event.ctrlKey || event.altKey || event.defaultPrevented) return;
  if (event.key !== "j" && event.key !== "k") return;
  const target = event.target;
  if (target instanceof Element && target.closest("input, textarea, select, [contenteditable]")) return;
  const list = files();
  if (list.length === 0) return;
  // The first file whose end is below the top of the window is the current one.
  let current = list.findIndex((f) => f.getBoundingClientRect().bottom > 8);
  if (current < 0) current = list.length - 1;
  const top = list[current].getBoundingClientRect().top;
  let next;
  if (event.key === "j") next = top > 8 ? current : current + 1;
  else next = top < -8 ? current : current - 1;
  next = Math.max(0, Math.min(list.length - 1, next));
  event.preventDefault();
  goTo(list[next]);
});

initViewed(document);
document.addEventListener("cove:swapped", (event) => initViewed(event.target));
