// Prefetch on hover: links inside an element with data-prefetch (or carrying it) are fetched into the
// HTTP cache after a short hover or on keyboard focus, so the click feels instant. Same origin only.

const seen = new Set();
const DELAY_MS = 65;

function candidate(target) {
  const link = target instanceof Element ? target.closest("a[href]") : null;
  if (!link || !link.closest("[data-prefetch]") || link.origin !== location.origin) return null;
  const url = link.href.split("#")[0];
  return seen.has(url) || url === location.href.split("#")[0] ? null : url;
}

function prefetch(url) {
  seen.add(url);
  const hint = document.createElement("link");
  hint.rel = "prefetch";
  hint.href = url;
  document.head.append(hint);
}

export function initPrefetch(root) {
  let timer = 0;
  root.addEventListener("mouseover", (event) => {
    const url = candidate(event.target);
    if (!url) return;
    clearTimeout(timer);
    timer = setTimeout(() => prefetch(url), DELAY_MS);
  });
  root.addEventListener("mouseout", () => clearTimeout(timer));
  root.addEventListener("focusin", (event) => {
    const url = candidate(event.target);
    if (url) prefetch(url);
  });
}
