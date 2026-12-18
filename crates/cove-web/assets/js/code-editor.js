// The file editor and the upload form (E07.28, E07.29). Without this module the forms work as plain forms:
// a text area and a file input. With it: CodeMirror (a vendored bundle, loaded on demand), a Markdown
// preview, a preview of the changes, drag and drop for uploads and a branch name field that shows when needed.

const LANGUAGES = {
  md: "markdown", markdown: "markdown", js: "javascript", mjs: "javascript", cjs: "javascript",
  jsx: "javascript", ts: "typescript", tsx: "typescript", json: "json", css: "css", html: "html",
  htm: "html", rs: "rust", py: "python", xml: "xml", svg: "xml", yml: "yaml", yaml: "yaml", toml: "toml",
};
const languageOf = (path) => LANGUAGES[path.split("/").pop().split(".").pop().toLowerCase()] ?? "";

// A line diff of two texts as [sign, line] pairs: common ends are cut, the middle is an LCS table.
export function diffLines(before, after) {
  const a = before === "" ? [] : before.split("\n");
  const b = after === "" ? [] : after.split("\n");
  let head = 0;
  while (head < a.length && head < b.length && a[head] === b[head]) head++;
  let tail = 0;
  while (tail < a.length - head && tail < b.length - head && a[a.length - 1 - tail] === b[b.length - 1 - tail]) tail++;
  const x = a.slice(head, a.length - tail);
  const y = b.slice(head, b.length - tail);
  if (x.length * y.length > 4_000_000) return null;
  const w = y.length + 1;
  const t = new Uint32Array((x.length + 1) * w);
  for (let i = x.length - 1; i >= 0; i--)
    for (let j = y.length - 1; j >= 0; j--)
      t[i * w + j] = x[i] === y[j] ? t[(i + 1) * w + j + 1] + 1 : Math.max(t[(i + 1) * w + j], t[i * w + j + 1]);
  const out = [];
  const context = (lines) => lines.map((line) => [" ", line]);
  const ctxHead = context(a.slice(Math.max(0, head - 3), head));
  let i = 0;
  let j = 0;
  while (i < x.length || j < y.length) {
    if (i < x.length && j < y.length && x[i] === y[j]) { out.push([" ", x[i]]); i++; j++; }
    else if (j < y.length && (i === x.length || t[i * w + j + 1] > t[(i + 1) * w + j])) out.push(["+", y[j++]]);
    else out.push(["-", x[i++]]);
  }
  // Context lines only around changes.
  const keep = out.map(([s]) => s !== " ");
  const near = keep.map((_, k) => keep.slice(Math.max(0, k - 3), k + 4).some(Boolean));
  const shown = out.filter((_, k) => near[k]);
  return [...(shown.length ? ctxHead : []), ...shown, ...(shown.length ? context(a.slice(a.length - tail, a.length - tail + 3)) : [])];
}

function initEditor(form) {
  const area = form.querySelector("#content");
  const tabs = form.querySelector("#editor-tabs");
  const preview = form.querySelector("#editor-preview");
  const diff = form.querySelector("#editor-diff");
  const path = form.querySelector("#path");
  if (!area || !tabs) return;
  tabs.hidden = false;
  const original = area.dataset.original ? area.value : "";
  let language = area.dataset.language || (path ? languageOf(path.value) : "");
  let editor = null;
  const value = () => (editor ? editor.getValue() : area.value);

  import(form.dataset.editorSrc)
    .then((cm) => {
      editor = cm.mount(area, language, undefined, form.dataset.cspNonce);
      area.hidden = true;
    })
    .catch(() => {}); // the text area stays

  path?.addEventListener("input", () => {
    const next = languageOf(path.value);
    if (next !== language) { language = next; editor?.setLanguage(next); }
  });

  const show = (name) => {
    for (const b of tabs.querySelectorAll("button")) b.setAttribute("aria-pressed", String(b.dataset.tab === name));
    const host = editor ? editor.dom : area;
    host.hidden = name !== "edit";
    preview.hidden = name !== "preview";
    diff.hidden = name !== "diff";
  };
  tabs.addEventListener("click", async (event) => {
    const button = event.target.closest("button[data-tab]");
    if (!button) return;
    const name = button.dataset.tab;
    show(name);
    if (name === "preview") {
      const body = new URLSearchParams({ text: value(), repo: form.dataset.repo ?? "" });
      const token = form.querySelector("input[name=_csrf]")?.value ?? "";
      const response = await fetch("/-/preview", { method: "POST", headers: { "x-csrf-token": token }, body });
      preview.innerHTML = response.ok ? await response.text() : "";
    } else if (name === "diff") {
      const lines = diffLines(original, value().replace(/\r\n/g, "\n"));
      diff.replaceChildren();
      if (lines && !lines.some(([s]) => s !== " ")) diff.textContent = diff.dataset.none ?? "";
      for (const [sign, text] of lines ?? []) {
        const row = document.createElement("span");
        row.className = `diff-line diff-${sign === "+" ? "add" : sign === "-" ? "del" : "ctx"}`;
        row.textContent = `${sign}${text}\n`;
        diff.append(row);
      }
    }
  });
}

function initUpload(form) {
  const input = form.querySelector("#files");
  const zone = form.querySelector("#dropzone");
  const list = form.querySelector("#file-list");
  if (!input || !zone) return;
  const names = () => {
    list.replaceChildren(...[...input.files].map((f) => Object.assign(document.createElement("li"), { textContent: f.name })));
  };
  input.addEventListener("change", names);
  zone.addEventListener("dragover", (e) => { e.preventDefault(); zone.classList.add("dragging"); });
  zone.addEventListener("dragleave", () => zone.classList.remove("dragging"));
  zone.addEventListener("drop", (e) => {
    e.preventDefault();
    zone.classList.remove("dragging");
    if (e.dataTransfer?.files?.length) { input.files = e.dataTransfer.files; names(); }
  });
}

function initTarget(form) {
  const field = form.querySelector("#new_branch")?.closest(".field");
  const radios = form.querySelectorAll("input[name=target]");
  if (!field || !radios.length) return;
  const update = () => { field.hidden = form.querySelector("input[name=target]:checked")?.value !== "new"; };
  for (const r of radios) r.addEventListener("change", update);
  update();
}

for (const form of document.querySelectorAll("#edit-form")) initEditor(form);
for (const form of document.querySelectorAll("#upload-form")) initUpload(form);
for (const form of document.querySelectorAll("#edit-form, #change-form, #upload-form")) initTarget(form);
