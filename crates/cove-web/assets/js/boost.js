// Instant navigation (E08.7): a click on an ordinary link inside <main data-boost> loads the next page in the
// background and swaps <main> and the title in place, inside a view transition. The address and the history
// work as usual (back and forward swap again, the scroll position is restored). Anything unusual (another
// origin, a download, a new tab, a modified click, a response that is no page, a page that needs a script this one
// does not load) is left to the browser, which then navigates the normal way.
import { fetchPage, replaceFrom } from "cove/fragment.js";

const main = () => document.getElementById("main");

const scripts = (doc) => [...doc.head.querySelectorAll("script[src]")].map((n) => n.getAttribute("src"));
const sheets = (doc) => [...doc.head.querySelectorAll("link[rel=stylesheet][href]")];

/** A page can be shown in place when it needs no script this page lacks (stylesheets are added). */
function compatible(doc) {
  const have = new Set(scripts(document));
  return scripts(doc).every((file) => have.has(file));
}

/** Loads the stylesheets of `doc` that this page lacks, before the content that needs them appears. */
async function addSheets(doc) {
  const have = new Set(sheets(document).map((n) => n.getAttribute("href")));
  const waits = sheets(doc)
    .filter((n) => !have.has(n.getAttribute("href")))
    .map(
      (n) =>
        new Promise((resolve) => {
          const link = document.createElement("link");
          link.rel = "stylesheet";
          link.href = n.getAttribute("href");
          link.onload = link.onerror = resolve;
          document.head.append(link);
          setTimeout(resolve, 2000);
        }),
    );
  await Promise.all(waits);
}

function remember() {
  history.replaceState({ ...(history.state || {}), cove: true, boost: true, scroll: window.scrollY }, "");
}

/** Shows `url`; true when it is done in place. `after` runs when the new content is in place. */
async function show(url, push, after) {
  const page = await fetchPage(url);
  if (!page || !compatible(page.doc) || !page.doc.getElementById("app-header") || !page.doc.getElementById("main")?.hasAttribute("data-boost")) return false;
  await addSheets(page.doc);
  if (push) remember();
  return replaceFrom(page.doc, ["app-header", "main"], false, () => {
    if (push) history.pushState({ cove: true, boost: true, scroll: 0 }, "", page.url);
    after();
  });
}

function boosted(event) {
  if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return null;
  const link = event.target instanceof Element ? event.target.closest("a[href]") : null;
  if (!link || !link.closest("main[data-boost]") || link.matches("[data-swap], [download], [data-no-boost]")) return null;
  if ((link.target && link.target !== "_self") || link.origin !== location.origin) return null;
  const same = link.pathname === location.pathname && link.search === location.search;
  return same ? null : link;
}

export function initBoost(root) {
  if (!main()?.hasAttribute("data-boost")) return;
  history.scrollRestoration = "manual";
  remember();
  root.addEventListener("click", (event) => {
    const link = boosted(event);
    if (!link) return;
    event.preventDefault();
    main().setAttribute("aria-busy", "true");
    const settle = () => {
      if (link.hash) document.getElementById(decodeURIComponent(link.hash.slice(1)))?.scrollIntoView();
      else window.scrollTo(0, 0);
    };
    show(link.href, true, settle)
      .then((done) => done || location.assign(link.href))
      .catch(() => location.assign(link.href))
      .finally(() => main()?.removeAttribute("aria-busy"));
  });
  window.addEventListener("popstate", (event) => {
    const state = event.state;
    if (!state || !state.boost) return;
    show(location.href, false, () => window.scrollTo(0, state.scroll || 0))
      .then((done) => done || location.reload())
      .catch(() => location.reload());
  });
}
