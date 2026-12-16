// The Markdown editor (E10.11): toolbar, write/preview tabs and @/# completion over a plain textarea.
// The textarea and the forms work without this module; it only unhides the controls and adds to them.
// The preview and the completion lists are small endpoints under /-/ (CSRF header on the POST).

const csrfOf = (root) =>
  root.closest("form")?.querySelector("input[name=_csrf]")?.value ??
  document.querySelector("meta[name=csrf-token]")?.content ??
  "";

function changed(area) {
  area.dispatchEvent(new Event("input", { bubbles: true }));
  area.focus();
}

function wrap(area, before, after) {
  const { selectionStart: s, selectionEnd: e, value } = area;
  const chosen = value.slice(s, e);
  area.setRangeText(before + chosen + after, s, e, "end");
  area.setSelectionRange(s + before.length, s + before.length + chosen.length);
  changed(area);
}

function prefixLines(area, prefix) {
  const { selectionStart: s, selectionEnd: e, value } = area;
  const from = value.lastIndexOf("\n", s - 1) + 1;
  const text = value.slice(from, e);
  area.setRangeText(
    text
      .split("\n")
      .map((line) => prefix + line)
      .join("\n"),
    from,
    e,
    "select",
  );
  changed(area);
}

const ACTIONS = {
  bold: (a) => wrap(a, "**", "**"),
  italic: (a) => wrap(a, "_", "_"),
  code: (a) => {
    const chosen = a.value.slice(a.selectionStart, a.selectionEnd);
    if (chosen.includes("\n")) wrap(a, "```\n", "\n```");
    else wrap(a, "`", "`");
  },
  link: (a) => {
    const { selectionStart: s, selectionEnd: e, value } = a;
    const text = value.slice(s, e);
    a.setRangeText(`[${text}](url)`, s, e, "end");
    const url = s + text.length + 3;
    a.setSelectionRange(url, url + 3);
    changed(a);
  },
  list: (a) => prefixLines(a, "- "),
  quote: (a) => prefixLines(a, "> "),
};

async function showPreview(root, area, pane) {
  if (!area.value.trim()) {
    pane.textContent = pane.dataset.empty;
    return;
  }
  const body = new URLSearchParams({
    text: area.value,
    repo: root.dataset.repo ?? "",
    number: root.dataset.issue ?? "0",
  });
  try {
    const response = await fetch(root.dataset.previewUrl, {
      method: "POST",
      credentials: "same-origin",
      headers: { "x-csrf-token": csrfOf(root), "content-type": "application/x-www-form-urlencoded" },
      body,
    });
    if (!response.ok) throw new Error(String(response.status));
    // Sanitized by the server with the same renderer as the comments.
    pane.innerHTML = await response.text();
  } catch {
    pane.textContent = pane.dataset.failed;
  }
}

function initTabs(root, area, pane) {
  const tabs = root.querySelectorAll("[data-tab]");
  const select = (name) => {
    for (const tab of tabs) tab.setAttribute("aria-selected", String(tab.dataset.tab === name));
    const preview = name === "preview";
    area.hidden = preview;
    pane.hidden = !preview;
    if (preview) showPreview(root, area, pane);
    else area.focus();
  };
  for (const tab of tabs) tab.addEventListener("click", () => select(tab.dataset.tab));
}

// "@na" or "#12" just before the caret.
function trigger(area) {
  const pos = area.selectionStart;
  const found = /(^|[\s(])([@#])([\w.-]{0,40})$/.exec(area.value.slice(0, pos));
  return found ? { kind: found[2], query: found[3], start: pos - found[3].length - 1, end: pos } : null;
}

function initComplete(root, area) {
  const list = root.querySelector(".editor-suggest");
  let items = [];
  let active = 0;
  let current = null;
  let timer = 0;
  let serial = 0;

  const close = () => {
    list.hidden = true;
    items = [];
    current = null;
  };
  const choose = (index) => {
    const item = items[index];
    if (!item || !current) return;
    const insert = item.insert + " ";
    area.setRangeText(insert, current.start, current.end, "end");
    close();
    changed(area);
  };
  const paint = () => {
    list.replaceChildren(
      ...items.map((item, index) => {
        const li = document.createElement("li");
        li.setAttribute("role", "option");
        li.setAttribute("aria-selected", String(index === active));
        li.textContent = item.label;
        li.addEventListener("mousedown", (event) => {
          event.preventDefault();
          choose(index);
        });
        return li;
      }),
    );
    list.hidden = items.length === 0;
  };
  const load = async (found) => {
    const mine = ++serial;
    const params = new URLSearchParams({
      repo: root.dataset.repo ?? "",
      number: root.dataset.issue ?? "0",
      q: found.query,
    });
    const kind = found.kind === "@" ? "mentions" : "issues";
    try {
      const response = await fetch(`${root.dataset.completeUrl}/${kind}?${params}`, {
        credentials: "same-origin",
        headers: { accept: "application/json" },
      });
      if (!response.ok || mine !== serial) return;
      const data = await response.json();
      items = data.map((row) =>
        kind === "mentions"
          ? { insert: `@${row.name}`, label: row.display ? `${row.name} (${row.display})` : row.name }
          : { insert: `#${row.number}`, label: `#${row.number} ${row.title}` },
      );
      active = 0;
      current = found;
      paint();
    } catch {
      close();
    }
  };

  area.addEventListener("input", () => {
    clearTimeout(timer);
    const found = trigger(area);
    if (!found) return close();
    timer = setTimeout(() => load(found), 120);
  });
  area.addEventListener("keydown", (event) => {
    if (list.hidden || items.length === 0) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      active = (active + (event.key === "ArrowDown" ? 1 : items.length - 1)) % items.length;
      paint();
    } else if (event.key === "Enter" || event.key === "Tab") {
      choose(active);
    } else if (event.key === "Escape") {
      close();
    } else {
      return;
    }
    event.preventDefault();
  });
  area.addEventListener("blur", () => setTimeout(close, 100));
}

// Files dropped or pasted into the text are uploaded to /{owner}/{repo}/attachments (E15.5); the link is
// inserted as Markdown and the form carries the uuids in the field "attachments", so the server attaches
// them when the text is saved. Without JavaScript the form works without files.
function initUpload(root, area) {
  const repo = root.dataset.repo;
  if (!repo || !repo.includes("/")) return;
  const form = area.closest("form");
  if (!form) return;
  const field = () => {
    let input = form.querySelector("input[name=attachments]");
    if (!input) {
      input = document.createElement("input");
      input.type = "hidden";
      input.name = "attachments";
      form.append(input);
    }
    return input;
  };
  const upload = async (file) => {
    const marker = `![${file.name}](uploading...)`;
    area.setRangeText(marker + "\n", area.selectionStart, area.selectionEnd, "end");
    changed(area);
    try {
      const body = new FormData();
      body.append("file", file, file.name);
      const response = await fetch(`/${repo}/attachments`, {
        method: "POST",
        body,
        credentials: "same-origin",
        headers: { "x-csrf-token": csrfOf(root), accept: "application/json" },
      });
      if (!response.ok) throw new Error(String(response.status));
      const data = await response.json();
      const link = data.image ? `![${data.name}](${data.url})` : `[${data.name}](${data.url})`;
      area.value = area.value.replace(marker, link);
      const input = field();
      input.value = `${input.value} ${data.uuid}`.trim();
    } catch {
      area.value = area.value.replace(marker + "\n", "");
    }
    changed(area);
  };
  const files = (event) => [...(event.clipboardData ?? event.dataTransfer)?.files ?? []];
  area.addEventListener("paste", (event) => {
    const list = files(event);
    if (list.length === 0) return;
    event.preventDefault();
    list.forEach(upload);
  });
  area.addEventListener("dragover", (event) => {
    if (event.dataTransfer?.types?.includes("Files")) event.preventDefault();
  });
  area.addEventListener("drop", (event) => {
    const list = files(event);
    if (list.length === 0) return;
    event.preventDefault();
    list.forEach(upload);
  });
}

function init(root) {
  const area = root.querySelector("textarea");
  const pane = root.querySelector(".editor-preview");
  if (!area || !pane) return;
  root.querySelector(".editor-controls").hidden = false;
  for (const button of root.querySelectorAll("[data-md]")) {
    button.addEventListener("click", () => ACTIONS[button.dataset.md]?.(area));
  }
  initTabs(root, area, pane);
  initComplete(root, area);
  initUpload(root, area);
}

for (const root of document.querySelectorAll("[data-editor]")) init(root);
