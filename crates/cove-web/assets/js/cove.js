// The enhancement runtime (docs/dev/web.md). Pages work without it; it only improves them:
// - forms and links with data-swap="id1 id2" load their target and replace those elements in place;
// - elements with data-defer="/url" (and an id) are replaced by the element with the same id at that URL;
// - links inside [data-prefetch] are prefetched on hover or focus;
// - links inside <main data-boost> swap the page in place (boost.js: instant navigation, view transition,
//   history and scroll position);
// - Ctrl+K opens the command palette and a few keys are shortcuts (palette.js);
// - buttons with data-copy copy the value of an input (copy.js);
// - buttons with data-webauthn run passkey and security key ceremonies (webauthn.js).
// Modules are loaded through the import map of the base layout (bare specifiers "cove/<file>").
import { initSwap } from "cove/swap.js";
import { initDefer } from "cove/defer.js";
import { initPrefetch } from "cove/prefetch.js";
import { initWebauthn } from "cove/webauthn.js";
import { initCopy } from "cove/copy.js";
import { initBoost } from "cove/boost.js";
import { initPalette } from "cove/palette.js";

initSwap(document);
initBoost(document);
initPalette(document);
initPrefetch(document);
initDefer(document);
initWebauthn(document);
initCopy(document);
// Buttons with data-dismiss="id" (hidden without script) remove that element.
const showDismiss = (root) => {
  for (const button of root.querySelectorAll("[data-dismiss][hidden]")) button.hidden = false;
};
showDismiss(document);
document.addEventListener("click", (event) => {
  const button = event.target instanceof Element ? event.target.closest("[data-dismiss]") : null;
  if (button) document.getElementById(button.dataset.dismiss)?.remove();
});
document.addEventListener("cove:swapped", (event) => {
  initDefer(event.target);
  initCopy(event.target);
  showDismiss(event.target);
});
