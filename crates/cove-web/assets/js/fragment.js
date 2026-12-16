// Loading a page and moving its elements into the current one.

const parser = new DOMParser();

/** Fetches `url` and parses the HTML response; null when it is no HTML page or not 2xx. */
export async function fetchPage(url, init = {}) {
  const response = await fetch(url, {
    credentials: "same-origin",
    ...init,
    headers: { Accept: "text/html", ...(init.headers || {}) },
  });
  const type = response.headers.get("content-type") || "";
  if (!response.ok || !type.startsWith("text/html")) return null;
  return { doc: parser.parseFromString(await response.text(), "text/html"), url: response.url };
}

/** Replaces each element with one of `ids` by its namesake in `doc`; false when one is missing. `keepTitle`
 * leaves the title of the current page alone (a fragment of a page that is not this one). `after` runs once
 * the elements are in place (a view transition applies them a moment later). */
export function replaceFrom(doc, ids, keepTitle = false, after = null) {
  const pairs = ids.map((id) => [document.getElementById(id), doc.getElementById(id)]);
  if (pairs.some(([here, there]) => !here || !there)) return false;
  const apply = () => {
    for (const [here, there] of pairs) {
      const node = document.importNode(there, true);
      here.replaceWith(node);
      node.dispatchEvent(new CustomEvent("cove:swapped", { bubbles: true }));
    }
    if (doc.title && !keepTitle) document.title = doc.title;
    if (after) after();
  };
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  if (document.startViewTransition && !reduced) document.startViewTransition(apply);
  else apply();
  return true;
}
