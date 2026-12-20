#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Create the GitHub milestones, labels, epics and issues of plan/plan.txt.

Usage: python3 plan/create_issues.py [--dry-run | --check | --sync]

  --check    parse and validate the plan, print the counts
  --dry-run  additionally print every issue with its computed number
  --sync     rewrite title, body and milestone of the existing issues and the milestone
             descriptions where they differ from the plan (the plan is the
             source; text edited by hand on GitHub is overwritten)

Issue numbers are computed before creation (the repository must have had no
issues or pull requests before): the epics first, then the sub-issues in
milestone order, so numbers follow the planned order of work. Every created
number is checked; the state is kept in plan/created.json so an interrupted
run can be continued.
"""
import json
import re
import subprocess
import sys
import time
from pathlib import Path

REPO = "ferabido/cove"
HERE = Path(__file__).parent
STATE = HERE / "created.json"
SIZES = {"S": "under a day", "M": "1-2 days", "L": "3-5 days", "XL": "more than a week; split when started"}
INTERFACES = (("MCP", "mcp"), ("Web:", "web"), ("API:", "api"))
ISSUE = re.compile(r"- (E\d\d\.\d+) (M\d\d) \[(S|M|L|XL)\] (.*)")


# Order of work when it differs from the milestone numbers: `! order M00 M02 ...` in plan.txt lists the
# milestones that come first, in their order; the rest follow by number (docs/concept/11).
ORDER = []


def rank(ms):
    return (0, ORDER.index(ms)) if ms in ORDER else (1, ms)


def parse():
    """Return (milestones, epics); raises SystemExit on any inconsistency."""
    milestones, epics, cur = {}, [], None
    for n, raw in enumerate((HERE / "plan.txt").read_text().splitlines(), 1):
        line = raw.rstrip()
        if not line or line.startswith("#") and not line.startswith("## "):
            continue
        if line.startswith("! order "):
            ORDER[:] = line[len("! order "):].split()
        elif line.startswith("@ "):
            key, title, accept = [x.strip() for x in line[2:].split(" | ")]
            milestones[key] = {"key": key, "title": title, "accept": accept}
        elif line.startswith("## "):
            key, area, title = [x.strip() for x in line[3:].split(" | ")]
            cur = {"key": key, "area": area, "title": title, "issues": []}
            epics.append(cur)
        elif line.startswith("goal:"):
            cur["goal"] = line[5:].strip()
        elif line.startswith("exit:"):
            cur["exit"] = line[5:].strip()
        elif m := ISSUE.fullmatch(line):
            parts = [p.strip() for p in m.group(4).split(" | ")]
            if not 3 <= len(parts) <= 4:
                raise SystemExit(f"line {n}: expected title | scope | done when [| depends on]")
            title, scope, done = parts[:3]
            deps = [d.strip() for d in parts[3].split(",")] if len(parts) == 4 else []
            cur["issues"].append({"key": m.group(1), "ms": m.group(2), "size": m.group(3), "title": title,
                                  "scope": scope, "done": done, "deps": deps, "epic": cur["key"], "area": cur["area"]})
        else:
            raise SystemExit(f"line {n}: cannot parse: {line[:80]}")
    validate(milestones, epics)
    return milestones, epics


def validate(milestones, epics):
    issues = {i["key"]: i for e in epics for i in e["issues"]}
    errors = []
    for e in epics:
        for want, i in enumerate(e["issues"], 1):
            if i["key"] != f"{e['key']}.{want}":
                errors.append(f"{i['key']}: expected {e['key']}.{want} (keys count up inside an epic)")
            if i["ms"] not in milestones:
                errors.append(f"{i['key']}: unknown milestone {i['ms']}")
            for d in i["deps"]:
                if d not in issues:
                    errors.append(f"{i['key']}: unknown dependency {d}")
                elif rank(issues[d]["ms"]) > rank(i["ms"]):
                    errors.append(f"{i['key']} ({i['ms']}) depends on {d} ({issues[d]['ms']}), which comes later")
        if "goal" not in e or "exit" not in e:
            errors.append(f"{e['key']}: goal or exit missing")
    if errors:
        raise SystemExit("\n".join(errors))


def ordered(epics):
    """Sub-issues in the order of work: by milestone, then as written."""
    flat = [i for e in epics for i in e["issues"]]
    return sorted(flat, key=lambda i: i["ms"])


def number(epics):
    nums = {e["key"]: n for n, e in enumerate(epics, 1)}
    for n, i in enumerate(ordered(epics), len(epics) + 1):
        nums[i["key"]] = n
    return nums


def labels_of(issue):
    out = [f"area:{issue['area']}", f"size:{issue['size']}"]
    out += [label for prefix, label in INTERFACES if issue["title"].startswith(prefix)]
    return out


def items(milestones, epics, nums):
    """(key, title, body, milestone, labels, parent key) in creation order."""
    out = []
    for e in epics:
        lines = [e["goal"], "", f"**Exit criterion:** {e['exit']}", "", "## Sub-issues by milestone", ""]
        ms = None
        for i in sorted(e["issues"], key=lambda i: i["ms"]):
            if i["ms"] != ms:
                ms = i["ms"]
                lines += ["", f"**{ms} {milestones[ms]['title']}**", ""]
            lines.append(f"- #{nums[i['key']]} ({i['size']})")
        lines += ["", "Concept: `docs/concept/` (overview in `00-overview.md`, roadmap in `10-roadmap.md`)."]
        first = min(i["ms"] for i in e["issues"])
        out.append((e["key"], f"{e['key']}: {e['title']}", "\n".join(lines), first, ["epic", f"area:{e['area']}"], None))
    titles = {e["key"]: e["title"] for e in epics}
    for i in ordered(epics):
        b = [f"Part of #{nums[i['epic']]} ({i['epic']}: {titles[i['epic']]}). Milestone {i['ms']} {milestones[i['ms']]['title']}. "
             f"Size {i['size']} ({SIZES[i['size']]}).", "", "## Scope", "", i["scope"], "", "## Done when", "", i["done"], ""]
        if i["deps"]:
            b += ["## Depends on", ""] + [f"- #{nums[d]}" for d in i["deps"]] + [""]
        if i["area"] == "ferabido-lib":
            b += ["## Where", "", "This work is carried out in the ferabido repository (ferabido/ferabido) under ferabido's rules "
                  "(clean room, conformance gate). This issue tracks it because a milestone of ferabido-cove waits for it; "
                  "it is closed when ferabido-cove pins an ferabido revision that contains the change.", ""]
        b += ["Rules: `CLAUDE.md`. Functions first: the service in `cove-core`, then the MCP tool, then pages and REST. "
              "Test what this issue adds locally and in a targeted way; the complete suite runs in CI on the milestone pull request."]
        out.append((i["key"], i["title"], "\n".join(b), i["ms"], labels_of(i), i["epic"]))
    return out


def gh(*args, inp=None):
    r = subprocess.run(["gh", *args], capture_output=True, text=True, input=inp)
    if r.returncode != 0:
        raise RuntimeError(r.stderr.strip())
    return r.stdout


def api_all(path):
    return json.loads(gh("api", "--paginate", "--slurp", path))


def ensure_milestones(milestones):
    have = {m["title"] for page in api_all(f"repos/{REPO}/milestones?state=all&per_page=100") for m in page}
    for m in milestones.values():
        title = f"{m['key']} {m['title']}"
        if title not in have:
            gh("api", f"repos/{REPO}/milestones", "-f", f"title={title}", "-f", f"description={m['accept']}")
            print(f"milestone {title}", flush=True)
            time.sleep(1)


def ensure_labels(epics):
    have = {l["name"] for page in api_all(f"repos/{REPO}/labels?per_page=100") for l in page}
    want = {"epic": ("5319e7", "Epic with sub-issues"), "mcp": ("0e8a16", "MCP tools, resources or prompts"),
            "web": ("1d76db", "Web UI"), "api": ("fbca04", "REST API")}
    want |= {f"area:{e['area']}": ("c5def5", e["title"]) for e in epics}
    want |= {f"size:{s}": ("ededed", d) for s, d in SIZES.items()}
    for name, (colour, desc) in want.items():
        if name not in have:
            gh("api", f"repos/{REPO}/labels", "-f", f"name={name}", "-f", f"color={colour}", "-f", f"description={desc[:100]}")
            print(f"label {name}", flush=True)
            time.sleep(0.5)


def sync(milestones, todo, nums):
    """Bring titles, bodies and milestone descriptions on GitHub in line with the plan."""
    have = {i["number"]: i for page in api_all(f"repos/{REPO}/issues?state=all&per_page=100") for i in page
            if "pull_request" not in i}
    ms_numbers = {m["title"].split(" ")[0]: m["number"]
                  for page in api_all(f"repos/{REPO}/milestones?state=all&per_page=100") for m in page}
    changed = 0
    known = json.loads(STATE.read_text()) if STATE.exists() else {}
    missing = [key for key, *_ in todo if key not in known]
    if missing:
        raise SystemExit(f"not created yet: {', '.join(missing)} - run without --sync first, then sync")
    for key, title, body, ms, _labels, _parent in todo:
        cur = have.get(nums[key])
        if cur is None:
            raise SystemExit(f"{key}: issue #{nums[key]} does not exist - create the issues first")
        cur_ms = (cur.get("milestone") or {}).get("title", "").split(" ")[0] or None
        patch = {}
        if cur["title"] != title or (cur["body"] or "").replace("\r\n", "\n") != body:
            patch.update(title=title, body=body)
        if ms is not None and cur_ms != ms:
            patch["milestone"] = ms_numbers[ms]
        if not patch:
            continue
        gh("api", "-X", "PATCH", f"repos/{REPO}/issues/{nums[key]}", "--input", "-", inp=json.dumps(patch))
        changed += 1
        moved = f" (milestone {cur_ms} -> {ms})" if "milestone" in patch else ""
        print(f"updated #{nums[key]} {key}{moved}", flush=True)
        time.sleep(1)
    for page in api_all(f"repos/{REPO}/milestones?state=all&per_page=100"):
        for m in page:
            want = milestones[m["title"].split(" ")[0]]
            title = f"{want['key']} {want['title']}"
            if m["title"] != title or (m["description"] or "") != want["accept"]:
                gh("api", "-X", "PATCH", f"repos/{REPO}/milestones/{m['number']}", "-f", f"title={title}",
                   "-f", f"description={want['accept']}")
                changed += 1
                print(f"updated milestone {title}", flush=True)
                time.sleep(1)
    print(f"{changed} updated")


def main():
    milestones, epics = parse()
    nums = number(epics)
    # Issues that exist keep their numbers: the prediction above follows the plan order, which changes
    # when an issue moves to another milestone (13.12.2026: a sync with predicted numbers wrote 33 issues).
    known = json.loads(STATE.read_text()) if STATE.exists() else {}
    nums.update({key: entry["number"] for key, entry in known.items()})
    # An issue added to the plan later gets the next free number on GitHub (pull requests count too), not
    # its place in the plan order, which belongs to an existing issue (15.12.2026: a sync wrote a new
    # issue over #299).
    new = [key for key in nums if key not in known]
    if known and new and ("--sync" in sys.argv or len(sys.argv) == 1):
        latest = json.loads(gh("api", f"repos/{REPO}/issues?state=all&sort=created&direction=desc&per_page=1"))
        following = (latest[0]["number"] if latest else 0) + 1
        order = [key for key, *_ in items(milestones, epics, nums)]
        for key in sorted(new, key=order.index):
            nums[key] = following
            following += 1
    todo = items(milestones, epics, nums)
    print(f"{len(milestones)} milestones, {len(epics)} epics, {len(todo) - len(epics)} sub-issues, {len(todo)} issues in total")
    if "--check" in sys.argv:
        return
    if "--dry-run" in sys.argv:
        for key, title, _body, ms, labels, _parent in todo:
            print(f"#{nums[key]:>3} {key:<7} {ms} {','.join(labels):<32} {title}")
        print("\n--- sample ---\n" + todo[len(epics) + 40][2])
        return
    if "--sync" in sys.argv:
        sync(milestones, todo, nums)
        return
    state = json.loads(STATE.read_text()) if STATE.exists() else {}
    ensure_milestones(milestones)
    ensure_labels(epics)
    repo = json.loads(gh("api", f"repos/{REPO}"))["node_id"]
    ms_ids = {m["title"].split(" ")[0]: m["node_id"] for page in api_all(f"repos/{REPO}/milestones?state=all&per_page=100") for m in page}
    label_ids = {l["name"]: l["node_id"] for page in api_all(f"repos/{REPO}/labels?per_page=100") for l in page}
    q = ("mutation($r:ID!,$t:String!,$b:String!,$m:ID,$l:[ID!],$p:ID){createIssue(input:{repositoryId:$r,title:$t,body:$b,"
         "milestoneId:$m,labelIds:$l,parentIssueId:$p}){issue{id number}}}")
    for key, title, body, ms, labels, parent in todo:
        if key in state:
            continue
        payload = {"query": q, "variables": {"r": repo, "t": title, "b": body, "m": ms_ids[ms],
                                             "l": [label_ids[l] for l in labels],
                                             "p": state[parent]["id"] if parent else None}}
        for attempt in range(6):
            try:
                res = json.loads(gh("api", "graphql", "--input", "-", inp=json.dumps(payload)))
                break
            except RuntimeError as err:
                print(f"  retry {key}: {err}"[:300], flush=True)
                time.sleep(90 * (attempt + 1))
        else:
            raise SystemExit(f"giving up at {key}")
        issue = res["data"]["createIssue"]["issue"]
        if issue["number"] != nums[key]:
            raise SystemExit(f"{key}: expected #{nums[key]}, got #{issue['number']} - stop and repair")
        state[key] = issue
        STATE.write_text(json.dumps(state, indent=0))
        print(f"#{issue['number']} {key} {title}", flush=True)
        time.sleep(3)


if __name__ == "__main__":
    main()
