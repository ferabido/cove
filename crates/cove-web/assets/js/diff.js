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
