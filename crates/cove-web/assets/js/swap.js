// Form submission and links with fragment swap: <form data-swap="greeting"> or <a data-swap="list">.
// On any failure the browser does what it would have done without the runtime.
import { fetchPage, replaceFrom } from "cove/fragment.js";

function ids(element) {
  return (element.dataset.swap || "").split(/\s+/).filter(Boolean);
}

async function load(element, url, init, push) {
  const targets = ids(element);
  element.setAttribute("aria-busy", "true");
  try {
    const page = await fetchPage(url, init);
    if (page && replaceFrom(page.doc, targets)) {
      if (push) history.pushState({ cove: true }, "", page.url);
      return true;
    }
  } catch {
    // Network failure: fall through to the normal navigation.
  } finally {
    element.removeAttribute("aria-busy");
  }
  return false;
}

function onSubmit(event) {
  const form = event.target;
  if (!(form instanceof HTMLFormElement) || !form.matches("[data-swap]") || event.defaultPrevented) return;
  event.preventDefault();
  const data = new FormData(form, event.submitter);
  const method = (form.getAttribute("method") || "get").toLowerCase();
  const action = new URL(form.action, location.href);
  let init;
  if (method === "get") {
    action.search = new URLSearchParams(data).toString();
    init = { method: "GET" };
  } else {
    const multipart = form.enctype === "multipart/form-data";
    init = { method: "POST", body: multipart ? data : new URLSearchParams(data) };
  }
  load(form, action.href, init, method === "get").then((done) => {
    if (done) return;
    if (method === "get") location.assign(action.href);
    else HTMLFormElement.prototype.submit.call(form);
  });
}

function onClick(event) {
  if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
  const link = event.target instanceof Element ? event.target.closest("a[data-swap][href]") : null;
  if (!link || event.defaultPrevented || link.origin !== location.origin) return;
  event.preventDefault();
  load(link, link.href, { method: "GET" }, true).then((done) => {
    if (!done) location.assign(link.href);
  });
}

export function initSwap(root) {
  root.addEventListener("submit", onSubmit);
  root.addEventListener("click", onClick);
  // A swapped page in the history is not stored: going back or forward loads it again.
  window.addEventListener("popstate", (event) => {
    if (event.state && event.state.cove && !event.state.boost) location.reload();
  });
  if (!history.state) history.replaceState({ cove: true }, "");
}
