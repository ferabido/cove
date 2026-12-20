#!/usr/bin/env python3
"""Drives an unmodified Woodpecker server against ferabido-cove (E12.5). Called by woodpecker-e2e.sh.

Steps, each asserted: sign in to Woodpecker through ferabido-cove's OAuth2 provider (a scripted browser on the
real pages), activate the repository (Woodpecker creates the webhook), push a commit with git, wait for the
pipeline that the webhook started, and read the commit status Woodpecker reported back.

Environment: COVE_URL, COVE_LOGIN, COVE_PASSWORD, COVE_TOKEN, WP_URL, REPO (owner/name), CLONE_DIR.
Only the standard library is used. Exit code 0 only when everything held.
"""
import http.cookiejar
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

COVE = os.environ["COVE_URL"].rstrip("/")
WP = os.environ["WP_URL"].rstrip("/")
LOGIN = os.environ["COVE_LOGIN"]
PASSWORD = os.environ["COVE_PASSWORD"]
TOKEN = os.environ["COVE_TOKEN"]
REPO = os.environ["REPO"]
CLONE_DIR = os.environ["CLONE_DIR"]


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


class Browser:
    """A cookie jar and no automatic redirects: every hop is looked at."""

    def __init__(self):
        self.opener = urllib.request.build_opener(
            urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()), NoRedirect
        )

    def request(self, method, url, form=None, headers=None):
        data = urllib.parse.urlencode(form).encode() if form is not None else None
        request = urllib.request.Request(url, data=data, method=method, headers=headers or {})
        if data is not None:
            request.add_header("content-type", "application/x-www-form-urlencoded")
        try:
            response = self.opener.open(request, timeout=30)
        except urllib.error.HTTPError as error:
            response = error
        return response.status if hasattr(response, "status") else response.code, response.headers, response.read().decode()


def step(text):
    print(f"== {text}", flush=True)


def check(condition, message):
    if not condition:
        print(f"FAILED: {message}", file=sys.stderr)
        sys.exit(1)


def cove_api(method, path, payload=None):
    request = urllib.request.Request(
        f"{COVE}/api/v1{path}",
        data=json.dumps(payload).encode() if payload is not None else None,
        method=method,
        headers={"authorization": f"token {TOKEN}", "content-type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        body = response.read().decode()
        return json.loads(body) if body else None


def wp_api(method, path, bearer, payload=None, raw=False):
    request = urllib.request.Request(
        f"{WP}/api{path}",
        data=json.dumps(payload).encode() if payload is not None else None,
        method=method,
        headers={"authorization": f"Bearer {bearer}", "content-type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        body = response.read().decode()
        return body if raw else (json.loads(body) if body else None)


def csrf_of(html):
    match = re.search(r'name="_csrf" value="([^"]+)"', html)
    check(match, "the page has a CSRF field")
    return match.group(1)


# ---- Sign in to ferabido-cove, then to Woodpecker through it ---------------------------------------------------
step("sign in to Woodpecker with ferabido-cove as the OAuth2 provider")
cove_browser, wp_browser = Browser(), Browser()
status, _, page = cove_browser.request("GET", f"{COVE}/user/login")
check(status == 200, "the sign-in page")
status, _, _ = cove_browser.request(
    "POST",
    f"{COVE}/user/login",
    {"_csrf": csrf_of(page), "redirect_to": "/", "login": LOGIN, "password": PASSWORD},
)
check(status == 303, "signing in to ferabido-cove redirects")

status, headers, _ = wp_browser.request("GET", f"{WP}/login")
check(status in (302, 303, 307), f"Woodpecker's /login redirects to the forge, got {status}")
authorize = headers["location"]
check(authorize.startswith(f"{COVE}/login/oauth/authorize?"), f"the redirect leads to ferabido-cove: {authorize}")
status, headers, _ = cove_browser.request("GET", authorize)
check(status == 303 and headers["location"].startswith("/user/consent?request="), "authorize leads to consent")
consent_path = headers["location"]
status, _, page = cove_browser.request("GET", COVE + consent_path)
check(status == 200 and "Woodpecker" in page, "the consent page names the application")
request_id = urllib.parse.parse_qs(urllib.parse.urlparse(consent_path).query)["request"][0]
status, headers, _ = cove_browser.request(
    "POST",
    f"{COVE}/user/consent",
    {"_csrf": csrf_of(page), "request": request_id, "decision": "approve"},
)
check(status == 303, "approving redirects back to Woodpecker")
back = headers["location"]
check(back.startswith(f"{WP}/authorize?") and "code=" in back, f"the redirect carries the code: {back}")
status, headers, _ = wp_browser.request("GET", back)
check(status in (302, 303), f"Woodpecker accepts the code and redirects, got {status}")
check(
    any(cookie.name == "user_sess" for cookie in wp_browser.opener.handlers[1].cookiejar),
    "Woodpecker sets its session cookie",
)
status, _, session_token = wp_browser.request("GET", f"{WP}/api/user/token")
check(status == 200 and session_token.strip(), "Woodpecker gives the user's API token")
bearer = session_token.strip()
me = wp_api("GET", "/user", bearer)
check(me["login"] == LOGIN, f"Woodpecker knows the user: {me}")

# ---- Activate the repository -------------------------------------------------------------------------------
step("activate the repository (Woodpecker creates the webhook)")
repos = wp_api("GET", "/user/repos?all=true", bearer)
found = [r for r in repos if r["full_name"] == REPO]
check(found, f"Woodpecker lists {REPO}: {[r['full_name'] for r in repos]}")
remote_id = found[0]["forge_remote_id"]
repo = wp_api("POST", f"/repos?forge_remote_id={remote_id}", bearer)
check(repo["full_name"] == REPO, "the repository is activated")
hooks = cove_api("GET", f"/repos/{REPO}/hooks")
check(len(hooks) == 1 and hooks[0]["config"]["url"].startswith(f"{WP}/api/hook"), f"ferabido-cove has the hook: {hooks}")

# ---- Push, and wait for the pipeline -----------------------------------------------------------------------
step("push a commit; the webhook starts a pipeline")
env = dict(os.environ, GIT_TERMINAL_PROMPT="0")
git = lambda *args: subprocess.run(["git", "-C", CLONE_DIR, *args], check=True, env=env, capture_output=True, text=True)
with open(os.path.join(CLONE_DIR, "change.txt"), "a") as handle:
    handle.write("a change\n")
git("add", "-A")
git("commit", "-q", "-m", "A change that starts a pipeline")
sha = git("rev-parse", "HEAD").stdout.strip()
git("push", "-q", "origin", "HEAD:main")

pipeline = None
deadline = time.time() + 240
while time.time() < deadline:
    pipelines = wp_api("GET", f"/repos/{repo['id']}/pipelines", bearer) or []
    pipeline = next((p for p in pipelines if p["commit"] == sha), None)
    if pipeline and pipeline["status"] not in ("pending", "running", "blocked"):
        break
    time.sleep(2)
check(pipeline, f"a pipeline for {sha} started (the webhook arrived)")
check(pipeline["status"] == "success", f"the pipeline succeeded: {pipeline['status']}")

# ---- The status that came back -----------------------------------------------------------------------------
step("the commit status Woodpecker reported to ferabido-cove")
combined = cove_api("GET", f"/repos/{REPO}/commits/{sha}/status")
contexts = [s["context"] for s in combined["statuses"]]
check(combined["state"] == "success", f"the combined state is success: {combined}")
check(any(c.startswith("ci/woodpecker") for c in contexts), f"a Woodpecker context: {contexts}")
print("Woodpecker end-to-end passed", flush=True)
