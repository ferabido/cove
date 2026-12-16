// Copy buttons: <button hidden data-copy="input-id" data-copied="Copied"> copies the value of the input. The
// buttons are hidden in the markup and shown here, so without the runtime only the readonly input remains.
async function copy(button) {
  const source = document.getElementById(button.dataset.copy);
  if (!source) return;
  try {
    await navigator.clipboard.writeText(source.value);
  } catch {
    source.select();
    document.execCommand("copy");
  }
  const label = button.getAttribute("aria-label");
  button.setAttribute("aria-label", button.dataset.copied || label);
  button.classList.add("is-done");
  setTimeout(() => {
    button.setAttribute("aria-label", label);
    button.classList.remove("is-done");
  }, 1500);
}

export function initCopy(root) {
  const scope = root instanceof Element || root instanceof Document ? root : document;
  for (const button of scope.querySelectorAll("button[data-copy]")) {
    if (button.dataset.ready) continue;
    button.dataset.ready = "1";
    button.hidden = false;
    button.addEventListener("click", () => copy(button));
  }
}
