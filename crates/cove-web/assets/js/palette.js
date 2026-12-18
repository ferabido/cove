// The command palette and the keyboard shortcuts (E08.6).
// - Ctrl+K / Cmd+K opens the palette: fixed actions (navigation, theme, shortcuts) filtered as you type, plus
//   the hits of /-/palette (repositories, issues, people, and the files and branches of the repository on
//   the page). Up/Down choose, Enter opens, Esc closes. The dialog is a native <dialog>, the input a combobox
//   with aria-activedescendant on a listbox.
// - Shortcuts (ignored while typing in a field or with a modifier): "/" focuses the search, "?" shows the list,
//   "g" then d / i / p / n goes to the dashboard / issues / pull requests / notifications.
// Without script the links of the header do the same.

const GO = { d: "/", i: "/issues", p: "/pulls", n: "/notifications" };
const GO_WINDOW_MS = 1200;
const DEBOUNCE_MS = 120;

const typing = (target) =>
  target instanceof Element && target.closest("input, textarea, select, [contenteditable=''], [contenteditable='true']");

function applyTheme() {
  const saved = localStorage.getItem("cove-theme");
  if (saved === "light" || saved === "dark") document.documentElement.dataset.theme = saved;
}

function toggleTheme() {
  const dark = document.documentElement.dataset.theme
    ? document.documentElement.dataset.theme === "dark"
    : window.matchMedia("(prefers-color-scheme: dark)").matches;
  const next = dark ? "light" : "dark";
  document.documentElement.dataset.theme = next;
  localStorage.setItem("cove-theme", next);
}

function fixed(root) {
  return [...root.querySelectorAll("#palette-actions a")].map((a) => ({
    kind: "action",
    title: a.textContent.trim(),
    detail: "",
    href: a.getAttribute("href"),
    action: a.dataset.action || "",
  }));
}

function kindLabels(root) {
  return Object.fromEntries([...root.querySelectorAll("#palette-kinds li")].map((li) => [li.dataset.kind, li.textContent.trim()]));
}

function render(list, items, labels, active) {
  list.replaceChildren(
    ...items.map((item, index) => {
      const li = document.createElement("li");
      li.id = `palette-item-${index}`;
      li.setAttribute("role", "option");
      li.setAttribute("aria-selected", String(index === active));
      li.className = "palette-item" + (index === active ? " is-active" : "");
      li.dataset.index = String(index);
      const title = document.createElement("span");
      title.className = "palette-title";
      title.textContent = item.title;
      const kind = document.createElement("span");
      kind.className = "badge";
      kind.textContent = labels[item.kind] || item.kind;
      li.append(kind, title);
      if (item.detail) {
        const detail = document.createElement("span");
        detail.className = "muted palette-detail";
        detail.textContent = item.detail;
        li.append(detail);
      }
      return li;
    }),
  );
}

export function initPalette(root) {
  const dialog = document.getElementById("palette");
  const help = document.getElementById("shortcuts");
  if (!dialog || !help || typeof dialog.showModal !== "function") return;
  const input = dialog.querySelector("#palette-input");
  const list = dialog.querySelector("#palette-list");
  const labels = kindLabels(dialog);
  const actions = fixed(dialog);
  let items = [];
  let active = 0;
  let timer = 0;
  let serial = 0;

  const show = () => {
    render(list, items, labels, active);
    input.setAttribute("aria-activedescendant", items.length ? `palette-item-${active}` : "");
    list.querySelector(".is-active")?.scrollIntoView({ block: "nearest" });
    if (!items.length) {
      const li = document.createElement("li");
      li.className = "palette-none muted";
      li.textContent = dialog.dataset.none;
      list.replaceChildren(li);
    }
  };

  const filtered = (text) => {
    const needle = text.trim().toLowerCase();
    return actions.filter((a) => !needle || a.title.toLowerCase().includes(needle));
  };

  const update = () => {
    const text = input.value;
    const mine = ++serial;
    items = filtered(text);
    active = 0;
    show();
    clearTimeout(timer);
    if (!text.trim()) return;
    timer = setTimeout(async () => {
      const repo = document.getElementById("repo-header")?.dataset.repo || "";
      try {
        const response = await fetch(`${dialog.dataset.endpoint}?q=${encodeURIComponent(text.trim())}&repo=${encodeURIComponent(repo)}`, {
          credentials: "same-origin",
          headers: { Accept: "application/json" },
        });
        if (!response.ok || mine !== serial) return;
        const found = (await response.json()).items || [];
        items = [...found, ...filtered(text)];
        active = 0;
        show();
      } catch {
        // The fixed actions stay.
      }
    }, DEBOUNCE_MS);
  };

  const open = () => {
    if (help.open) help.close();
    input.value = "";
    if (!dialog.open) dialog.showModal();
    update();
    input.focus();
  };

  const choose = (item) => {
    if (!item) return;
    dialog.close();
    if (item.action === "theme") toggleTheme();
    else if (item.action === "shortcuts") help.showModal();
    else if (item.href) location.assign(item.href);
  };

  input.addEventListener("input", update);
  input.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      if (!items.length) return;
      active = (active + (event.key === "ArrowDown" ? 1 : items.length - 1)) % items.length;
      show();
    } else if (event.key === "Enter") {
      event.preventDefault();
      choose(items[active]);
    }
  });
  list.addEventListener("click", (event) => {
    const li = event.target instanceof Element ? event.target.closest("[data-index]") : null;
    if (li) choose(items[Number(li.dataset.index)]);
  });
  // A click on the backdrop closes the dialog.
  for (const d of [dialog, help]) d.addEventListener("click", (event) => event.target === d && d.close());

  // Buttons that open the palette ("Go to file"); without script they link to the code search.
  root.addEventListener("click", (event) => {
    const button = event.target instanceof Element ? event.target.closest("[data-open-palette]") : null;
    if (button) {
      event.preventDefault();
      open();
    }
  });

  let pending = 0;
  root.addEventListener("keydown", (event) => {
    if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key.toLowerCase() === "k") {
      event.preventDefault();
      open();
      return;
    }
    if (event.ctrlKey || event.metaKey || event.altKey || typing(event.target) || dialog.open || help.open) return;
    if (event.key === "/") {
      const field = document.getElementById("header-search") || document.querySelector("input[type=search]");
      if (field) {
        event.preventDefault();
        field.focus();
      }
    } else if (event.key === "?") {
      event.preventDefault();
      help.showModal();
    } else if (event.key === "g") {
      pending = Date.now();
    } else if (pending && Date.now() - pending < GO_WINDOW_MS && GO[event.key]) {
      pending = 0;
      event.preventDefault();
      location.assign(GO[event.key]);
    } else {
      pending = 0;
    }
  });
}

applyTheme();
