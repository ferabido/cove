// Deferred fragments: <section id="x" data-defer="/url"> is replaced by the element with id "x" at /url.
// With data-defer-on="visible" it waits until the element scrolls into view. Without the runtime the
// element shows its fallback content (usually a link to /url).
import { fetchPage, replaceFrom } from "cove/fragment.js";

async function load(element) {
  const page = await fetchPage(element.dataset.defer).catch(() => null);
  if (page) replaceFrom(page.doc, [element.id], "keepTitle" in element.dataset);
}

export function initDefer(root) {
  const scope = root instanceof Element || root instanceof Document ? root : document;
  const elements = [...scope.querySelectorAll("[data-defer][id]")];
  if (scope instanceof Element && scope.matches("[data-defer][id]")) elements.push(scope);
  const observer =
    "IntersectionObserver" in window
      ? new IntersectionObserver((entries) => {
          for (const entry of entries) {
            if (entry.isIntersecting) {
              observer.unobserve(entry.target);
              load(entry.target);
            }
          }
        })
      : null;
  for (const element of elements) {
    if (element.dataset.deferOn === "visible" && observer) observer.observe(element);
    else load(element);
  }
}
