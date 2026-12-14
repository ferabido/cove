// The "select all" box of the bulk bar on the issue list: ticks or clears every row's box.
for (const all of document.querySelectorAll("[data-bulk-all]")) {
  all.addEventListener("change", () => {
    for (const box of document.querySelectorAll(".bulk-check")) {
      box.checked = all.checked;
    }
  });
}
