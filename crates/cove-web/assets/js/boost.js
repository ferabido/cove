// Instant navigation (E08.7): a click on an ordinary link inside <main data-boost> loads the next page in the
// background and swaps <main> and the title in place, inside a view transition. The address and the history
// work as usual (back and forward swap again, the scroll position is restored). Anything unusual (another
// origin, a download, a new tab, a modified click, a response that is no page, a page that needs scripts or
// styles this one does not load) is left to the browser, which then navigates the normal way.
import { fetchPage, replaceFrom } from "cove/fragment.js";

const main = () => document.getElementById("main");

/** The files a page loads in <head>: stylesheets and scripts, to see whether the next page needs more. */
function assets(doc) {
  return [...doc.head.querySelectorAll("link[rel=stylesheet][href], script[src]")].map((n) => n.getAttribute("href") || n.getAttribute("src"));
}

function compatible(doc) {
  const have = new Set(assets(document));
  return assets(doc).every((file) => have.has(file));
}

function remember() {
  history.replaceState({ ...(history.state || {}), cove: true, boost: true, scroll: window.scrollY }, "");
}

/** Shows `url`; true when it was done in place. */
async function show(url, push) {
  const page = await fetchPage(url);
  if (!page || !compatible(page.doc) || !page.doc.getElementById("app-header") && page.doc.getElementById("main")?.hasAttribute("data-boost")) return false;
  if (push) remember();
  if (!replaceFrom(page.doc, ["app-header", "main"])) return false;
  if (push) history.pushState({ cove: true, boost: true, scroll: 0 }, "", page.url);
  return true;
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
    show(link.href, true)
      .then((done) => {
        if (!done) location.assign(link.href);
        else if (link.hash) document.getElementById(decodeURIComponent(link.hash.slice(1)))?.scrollIntoView();
        else window.scrollTo(0, 0);
      })
      .catch(() => location.assign(link.href))
      .finally(() => main()?.removeAttribute("aria-busy"));
  });
  window.addEventListener("popstate", (event) => {
    const state = event.state;
    if (!state || !state.boost) return;
    show(location.href, false)
      .then((done) => (done ? window.scrollTo(0, state.scroll || 0) : location.reload()))
      .catch(() => location.reload());
  });
}
