#!/usr/bin/env python3
"""Benchmark ferabido-cove against Gitea (E24.4; docs/dev/benchmarks.md). Run by hand, never in CI.

    scripts/bench/run.py --repo target/reference-repos/medium.git [--ferabido-cove target/release/ferabido-cove]
                         [--gitea-image gitea/gitea:1.24] [--only cove|gitea] [--runs 7] [--out DIR]

What it does: starts ferabido-cove (a temporary data directory, loopback port) and, unless --only cove, a Gitea
container (docker, a temporary volume, SQLite), pushes the reference repository to both, then times the
same operations on both:

  git:   clone, fetch (nothing new), push (one new commit), ls-remote
  reads: directory listing, file read, commit log, one commit's diff, blame, code search
         (ferabido-cove through the MCP tools, Gitea through its REST API: the closest each offers)

Each operation runs --runs times (the first is a warm-up and dropped); the median and the range are written
to DIR/results.json and DIR/results.md. The server process memory (peak RSS) is sampled from /proc (ferabido-cove)
and `docker stats` (Gitea) before and after. Prints no secrets. Needs git, curl-free (urllib), docker for Gitea.
"""
import argparse, json, os, shutil, signal, socket, statistics, subprocess, sys, tempfile, time, urllib.request


def free_port():
    s = socket.socket(); s.bind(("127.0.0.1", 0)); p = s.getsockname()[1]; s.close(); return p


def timed(fn, runs):
    times = []
    for i in range(runs + 1):
        t = time.perf_counter(); fn(); d = time.perf_counter() - t
        if i: times.append(d)  # the first run warms caches
    return {"median_ms": round(statistics.median(times) * 1000, 1),
            "min_ms": round(min(times) * 1000, 1), "max_ms": round(max(times) * 1000, 1), "runs": runs}


def git(*args, cwd=None, env=None):
    e = dict(os.environ, GIT_TERMINAL_PROMPT="0", GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_SYSTEM="/dev/null",
             HOME=env["HOME"] if env else "/nonexistent")
    subprocess.run(["git", *args], cwd=cwd, env=e, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def rss_kb(pid):
    try:
        for line in open(f"/proc/{pid}/status"):
            if line.startswith("VmHWM:"): return int(line.split()[1])
    except OSError: pass
    return None


class Mcp:
    """A minimal MCP client over streamable HTTP: initialize once, then tools/call."""
    def __init__(self, base, token):
        self.url, self.token, self.sid, self.n = f"{base}/mcp?toolsets=code,repositories", token, None, 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "bench", "version": "1"}})
        self.rpc("notifications/initialized", None, notify=True)

    def rpc(self, method, params, notify=False):
        self.n += 1
        body = {"jsonrpc": "2.0", "method": method}
        if params is not None: body["params"] = params
        if not notify: body["id"] = self.n
        h = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
             "Authorization": f"Bearer {self.token}"}
        if self.sid: h["Mcp-Session-Id"] = self.sid
        with urllib.request.urlopen(urllib.request.Request(self.url, json.dumps(body).encode(), h)) as r:
            self.sid = r.headers.get("Mcp-Session-Id", self.sid)
            text = r.read().decode()
        if notify or not text.strip(): return None
        if text.lstrip().startswith("event:") or "data:" in text:
            text = next(l[5:] for l in text.splitlines() if l.startswith("data:") and l[5:].strip().startswith("{"))
        out = json.loads(text)
        if "error" in out or out.get("result", {}).get("isError"): raise RuntimeError(f"{method}: {text[:300]}")
        return out["result"]

    def call(self, tool, args): return self.rpc("tools/call", {"name": tool, "arguments": args})


def http_json(url, token=None, data=None, method=None, auth=None):
    h = {"Content-Type": "application/json"}
    if token: h["Authorization"] = f"token {token}"
    if auth: h["Authorization"] = auth
    req = urllib.request.Request(url, json.dumps(data).encode() if data is not None else None, h, method=method)
    with urllib.request.urlopen(req) as r: return json.loads(r.read() or b"null")


def start_cove(binary, work):
    port = free_port()
    env = dict(os.environ, COVE_DATA_DIR=f"{work}/cove", COVE_HTTP_LISTEN=f"127.0.0.1:{port}",
               COVE_SSH_LISTEN="127.0.0.1:0", COVE_BASE_URL=f"http://127.0.0.1:{port}",
               COVE_BOOTSTRAP_ADMIN_NAME="bench", COVE_BOOTSTRAP_ADMIN_EMAIL="bench@example.org",
               COVE_BOOTSTRAP_TOKEN_FILE=f"{work}/cove.token", HOME=work)
    p = subprocess.Popen([binary, "serve"], env=env, stdout=subprocess.DEVNULL, stderr=open(f"{work}/cove.log", "w"))
    for _ in range(300):
        if os.path.exists(f"{work}/cove.token") and os.path.getsize(f"{work}/cove.token"):
            try:
                urllib.request.urlopen(f"http://127.0.0.1:{port}/healthz"); break
            except OSError: pass
        time.sleep(0.1)
    else: raise SystemExit("ferabido-cove did not start; see " + f"{work}/cove.log")
    return p, f"http://127.0.0.1:{port}", open(f"{work}/cove.token").read().strip()


def start_gitea(image, work):
    port = free_port()
    name = f"bench-gitea-{os.getpid()}"
    subprocess.run(["docker", "run", "-d", "--name", name, "-p", f"127.0.0.1:{port}:3000",
                    "-e", "GITEA__security__INSTALL_LOCK=true", "-e", "GITEA__database__DB_TYPE=sqlite3",
                    "-e", "GITEA__server__ROOT_URL=http://127.0.0.1:%d/" % port, image],
                   check=True, stdout=subprocess.DEVNULL)
    for _ in range(300):
        try: urllib.request.urlopen(f"http://127.0.0.1:{port}/api/healthz"); break
        except OSError: time.sleep(0.5)
    else: raise SystemExit("gitea did not start")
    subprocess.run(["docker", "exec", "-u", "git", name, "gitea", "admin", "user", "create", "--username", "bench",
                    "--password", "bench-password-1", "--email", "bench@example.org", "--admin",
                    "--must-change-password=false"], check=True, stdout=subprocess.DEVNULL)
    return name, f"http://127.0.0.1:{port}"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repo", required=True, help="a bare reference repository (scripts/reference-repos.sh)")
    ap.add_argument("--ferabido-cove", default="target/release/ferabido-cove")
    ap.add_argument("--gitea-image", default="gitea/gitea:1.24")
    ap.add_argument("--only", choices=["cove", "gitea"])
    ap.add_argument("--runs", type=int, default=7)
    ap.add_argument("--read-path", default="README.md", help="a file in the reference repository")
    ap.add_argument("--query", default="fn", help="a search term present in the repository")
    ap.add_argument("--out", default="bench-out")
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    work = tempfile.mkdtemp(prefix="cove-bench-")
    results, cleanup = {}, []
    try:
        if a.only != "gitea":
            p, base, token = start_cove(a.ferabido_cove, work); cleanup.append(lambda: (p.send_signal(signal.SIGTERM), p.wait()))
            mcp = Mcp(base, token)
            mcp.call("create_repository", {"name": "ref"})
            url = f"http://bench:{token}@{base[7:]}/bench/ref.git"
            git("push", "--mirror", url, cwd=a.repo, env={"HOME": work})
            repo = {"owner": "bench", "name": "ref"}
            r = results["ferabido-cove"] = {}
            r["rss_after_import_kb"] = rss_kb(p.pid)
            bench_git(r, url, work, a.runs, "cove")
            r["list_directory"] = timed(lambda: mcp.call("list_directory", {"repository": repo}), a.runs)
            r["read_file"] = timed(lambda: mcp.call("read_file", {"repository": repo, "path": a.read_path}), a.runs)
            r["list_commits"] = timed(lambda: mcp.call("list_commits", {"repository": repo, "limit": 50}), a.runs)
            r["get_diff"] = timed(lambda: mcp.call("get_diff", {"repository": repo}), a.runs)
            r["blame_file"] = timed(lambda: mcp.call("blame_file", {"repository": repo, "path": a.read_path}), a.runs)
            r["search_code"] = timed(lambda: mcp.call("search_code", {"repository": repo, "query": a.query}), a.runs)
            r["rss_peak_kb"] = rss_kb(p.pid)
        if a.only != "cove":
            name, base = start_gitea(a.gitea_image, work)
            cleanup.append(lambda: subprocess.run(["docker", "rm", "-f", "-v", name], stdout=subprocess.DEVNULL))
            basic = "Basic " + __import__("base64").b64encode(b"bench:bench-password-1").decode()
            http_json(f"{base}/api/v1/user/repos", data={"name": "ref"}, auth=basic)
            url = f"http://bench:bench-password-1@{base[7:]}/bench/ref.git"
            git("push", "--mirror", url, cwd=a.repo, env={"HOME": work})
            api = f"{base}/api/v1/repos/bench/ref"
            get = lambda path: http_json(api + path, auth=basic)
            r = results["gitea"] = {}
            bench_git(r, url, work, a.runs, "gitea")
            r["list_directory"] = timed(lambda: get("/contents"), a.runs)
            r["read_file"] = timed(lambda: get(f"/contents/{a.read_path}"), a.runs)
            r["list_commits"] = timed(lambda: get("/commits?limit=50"), a.runs)
            sha = get("/commits?limit=1")[0]["sha"]
            r["get_diff"] = timed(lambda: urllib.request.urlopen(urllib.request.Request(f"{api}/git/commits/{sha}.diff", headers={"Authorization": basic})).read(), a.runs)
            r["search_code"] = {"note": "Gitea's code search needs the indexer; not part of the comparison"}
            r["blame_file"] = {"note": "no REST endpoint; not part of the comparison"}
            out = subprocess.run(["docker", "stats", "--no-stream", "--format", "{{.MemUsage}}", name],
                                 capture_output=True, text=True).stdout.strip()
            r["memory_docker_stats"] = out
    finally:
        for c in reversed(cleanup):
            try: c()
            except Exception as e: print("cleanup:", e, file=sys.stderr)
        shutil.rmtree(work, ignore_errors=True)
    json.dump(results, open(f"{a.out}/results.json", "w"), indent=2)
    ops = sorted({k for r in results.values() for k, v in r.items() if isinstance(v, dict)})
    lines = ["| Operation | " + " | ".join(results) + " |", "|---|" + "---|" * len(results)]
    for op in ops:
        cells = [str(r[op]["median_ms"]) + " ms" if op in r and "median_ms" in r[op] else "-" for r in results.values()]
        lines.append(f"| {op} | " + " | ".join(cells) + " |")
    open(f"{a.out}/results.md", "w").write("\n".join(lines) + "\n")
    print("\n".join(lines))


def bench_git(r, url, work, runs, tag):
    clone = f"{work}/clone-{tag}"
    def do_clone():
        shutil.rmtree(clone, ignore_errors=True); git("clone", "-q", url, clone, env={"HOME": work})
    r["git_clone"] = timed(do_clone, runs)
    r["git_fetch_nothing"] = timed(lambda: git("fetch", "-q", cwd=clone, env={"HOME": work}), runs)
    r["git_ls_remote"] = timed(lambda: git("ls-remote", url, env={"HOME": work}), runs)
    n = [0]
    def do_push():
        n[0] += 1
        open(f"{clone}/bench.txt", "w").write(f"{tag} {n[0]} {time.time()}\n")
        git("add", "bench.txt", cwd=clone, env={"HOME": work})
        git("-c", "user.name=b", "-c", "user.email=b@example.org", "commit", "-q", "-m", f"bench {n[0]}", cwd=clone, env={"HOME": work})
        git("push", "-q", "origin", "HEAD", cwd=clone, env={"HOME": work})
    r["git_push_one_commit"] = timed(do_push, runs)


if __name__ == "__main__":
    main()
