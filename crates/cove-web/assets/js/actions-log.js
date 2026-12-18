// The live log of a job (E22.4): follows the server-sent events of the stream, appends the lines the
// server rendered (escaped, with colour classes) to their step and keeps the step list and states up to date.
const root = document.getElementById("log");
const url = root && root.dataset.logStream;

function step(box, info) {
  let el = document.getElementById(info.id);
  if (!el) {
    el = document.createElement("details");
    el.id = info.id;
    const summary = document.createElement("summary");
    const name = document.createElement("span");
    name.className = "log-step-name";
    const state = document.createElement("span");
    state.className = "muted log-step-status";
    summary.append(name, " ", state);
    const body = document.createElement("div");
    body.className = "log-body";
    el.append(summary, body);
    box.append(el);
    const none = document.getElementById("no-log");
    if (none) none.remove();
  }
  el.className = `log-step status-${info.status}`;
  const name = el.querySelector(".log-step-name");
  if (name) name.textContent = info.name;
  else if (el.firstChild && el.firstChild.firstChild) el.firstChild.firstChild.textContent = info.name;
  const state = el.querySelector(".log-step-status");
  if (state) state.textContent = info.label;
  if (info.open) el.open = true;
  return el;
}

function status(data) {
  const el = document.getElementById("log-status");
  if (el) {
    el.className = `badge run-status status-${data.status}`;
    el.textContent = data.label;
  }
}

if (url && "EventSource" in window) {
  const box = document.getElementById("log-steps");
  const source = new EventSource(url);
  source.addEventListener("lines", (event) => {
    const data = JSON.parse(event.data);
    for (const info of data.steps) step(box, info);
    for (const group of data.groups) {
      let el = document.getElementById(group.step);
      if (!el) {
        el = step(box, { id: group.step, name: "", status: "none", label: "", open: true });
      }
      el.querySelector(".log-body").insertAdjacentHTML("beforeend", group.html);
    }
    status(data);
  });
  source.addEventListener("done", (event) => {
    source.close();
    status(JSON.parse(event.data));
    const live = document.getElementById("log-live");
    if (live) live.remove();
  });
}
