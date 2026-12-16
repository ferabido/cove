// The file view (E07.17): marks the lines named by the address (#L10 or #L10-L20), lets a click on a line
// number set the mark (shift-click extends it) and keeps the permalink button pointing at the same lines.
// Without this module the address still scrolls to and marks one line through :target.
const table = document.getElementById("code");
if (table) {
  const permalink = document.getElementById("permalink");
  let anchor = null;

  const parse = (hash) => {
    const m = /^#L(\d+)(?:-L?(\d+))?$/.exec(hash);
    if (!m) return null;
    const a = Number(m[1]);
    const b = m[2] ? Number(m[2]) : a;
    return a <= b ? [a, b] : [b, a];
  };

  const mark = (range, scroll) => {
    for (const row of table.querySelectorAll("tr.selected")) row.classList.remove("selected");
    if (!range) return;
    let first = null;
    for (let n = range[0]; n <= range[1]; n++) {
      const row = document.getElementById(`L${n}`);
      if (!row) break;
      row.classList.add("selected");
      first ??= row;
    }
    if (scroll && first) first.scrollIntoView({ block: "center" });
    if (permalink) permalink.href = permalink.dataset.base + (location.hash || "");
  };

  const apply = (scroll) => mark(parse(location.hash), scroll);

  table.addEventListener("click", (event) => {
    const link = event.target.closest("a[data-line]");
    if (!link) return;
    event.preventDefault();
    const n = Number(link.dataset.line);
    const range = event.shiftKey && anchor ? [Math.min(anchor, n), Math.max(anchor, n)] : [n, n];
    if (!event.shiftKey) anchor = n;
    const hash = range[0] === range[1] ? `#L${n}` : `#L${range[0]}-L${range[1]}`;
    history.replaceState(null, "", hash);
    mark(range, false);
  });
  addEventListener("hashchange", () => apply(true));
  apply(true);
}
