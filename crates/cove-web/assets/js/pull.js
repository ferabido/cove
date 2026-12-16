// Follows the head of a pull request (E11.23): asks the state endpoint every 20 seconds and shows the note
// "this pull request changed" when the tag differs from the one the page was built from. The note's link swaps
// the page's live part (`#pull-main`, see swap.js); without script the page holds a plain reload link.

const INTERVAL_MS = 20000;
let busy = false;

async function tick() {
  const live = document.getElementById("pull-live");
  if (!live || !live.dataset.poll || document.hidden || busy) return;
  busy = true;
  try {
    const response = await fetch(live.dataset.poll, {
      credentials: "same-origin",
      headers: { "If-None-Match": live.dataset.etag || "" },
    });
    const note = live.querySelector("#pull-changed");
    if (response.status === 200 && note) note.hidden = false;
  } catch {
    // Offline or a failing server: ask again later.
  } finally {
    busy = false;
  }
}

if (document.getElementById("pull-live")) setInterval(tick, INTERVAL_MS);
