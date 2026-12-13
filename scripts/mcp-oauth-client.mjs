// A headless MCP client for scripts/mcp-oauth-check.sh (E03.18).
//
// Runs the authorization flow of the MCP specification (revision 2025-11-25) with the TypeScript SDK's own
// OAuth client code, the same code the MCP inspector and many clients use: discovery of the protected
// resource and of the authorization server, dynamic client registration, PKCE, the resource indicator, the
// token exchange. The only part that is not the SDK's is the browser: `redirectToAuthorization` signs in
// and consents through the instance's real HTML pages with plain HTTP requests, as a person would.
// Then it lists the tools and calls one with the token it got, and shows that the token is refused as soon
// as the grant is revoked.
//
// Environment: COVE_URL (base URL), COVE_LOGIN, COVE_PASSWORD. Exit code 0 only when everything held.
import assert from "node:assert/strict";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { auth } from "@modelcontextprotocol/sdk/client/auth.js";

const base = new URL(process.env.COVE_URL).origin;
const login = process.env.COVE_LOGIN;
const password = process.env.COVE_PASSWORD;
const serverUrl = `${base}/mcp`;
const scope = "read:user read:repository";
const redirectUrl = "http://127.0.0.1:8123/callback"; // nothing listens there: the "browser" never goes

// ---- A browser with a cookie jar ---------------------------------------------------------------------
const jar = new Map();

async function browse(method, path, form) {
  const headers = { cookie: [...jar].map(([k, v]) => `${k}=${v}`).join("; ") };
  let body;
  if (form) {
    headers["content-type"] = "application/x-www-form-urlencoded";
    body = new URLSearchParams(form).toString();
  }
  const response = await fetch(new URL(path, base), { method, headers, body, redirect: "manual" });
  for (const line of response.headers.getSetCookie()) {
    const [pair] = line.split(";");
    const at = pair.indexOf("=");
    jar.set(pair.slice(0, at), pair.slice(at + 1));
  }
  return { status: response.status, location: response.headers.get("location"), text: await response.text() };
}

function csrfOf(html) {
  const match = html.match(/name="_csrf" value="([^"]+)"/);
  assert.ok(match, "the page has a CSRF field");
  return match[1];
}

async function signIn() {
  const page = await browse("GET", "/user/login");
  assert.equal(page.status, 200);
  const done = await browse("POST", "/user/login", {
    _csrf: csrfOf(page.text),
    redirect_to: "/",
    login,
    password,
  });
  assert.equal(done.status, 303, "sign-in redirects");
}

// ---- The OAuth client provider -----------------------------------------------------------------------
class HeadlessProvider {
  constructor() {
    this.saved = {};
    this.authorizationCode = undefined;
    this.stateValue = undefined;
  }
  get redirectUrl() {
    return redirectUrl;
  }
  get clientMetadata() {
    return {
      client_name: "mcp-oauth-check",
      redirect_uris: [redirectUrl],
      grant_types: ["authorization_code", "refresh_token"],
      response_types: ["code"],
      token_endpoint_auth_method: "none",
      scope,
    };
  }
  state() {
    this.stateValue = `check-${Math.random().toString(36).slice(2)}`;
    return this.stateValue;
  }
  clientInformation() {
    return this.saved.client;
  }
  saveClientInformation(info) {
    this.saved.client = info;
  }
  tokens() {
    return this.saved.tokens;
  }
  saveTokens(tokens) {
    this.saved.tokens = tokens;
  }
  saveCodeVerifier(verifier) {
    this.saved.verifier = verifier;
  }
  codeVerifier() {
    return this.saved.verifier;
  }
  async redirectToAuthorization(url) {
    // The authorization request must carry what the specification demands of a client.
    assert.equal(url.origin, base);
    assert.equal(url.searchParams.get("response_type"), "code");
    assert.equal(url.searchParams.get("code_challenge_method"), "S256");
    assert.equal(url.searchParams.get("resource"), serverUrl, "the resource indicator names /mcp");
    await signIn();
    const authorize = await browse("GET", url.pathname + url.search);
    assert.equal(authorize.status, 303, "authorize leads to the consent page");
    assert.match(authorize.location, /^\/user\/consent\?request=/);
    const consent = await browse("GET", authorize.location);
    assert.equal(consent.status, 200);
    assert.ok(consent.text.includes("mcp-oauth-check"), "the consent page names the client");
    const request = new URL(authorize.location, base).searchParams.get("request");
    const decided = await browse("POST", "/user/consent", {
      _csrf: csrfOf(consent.text),
      request,
      decision: "approve",
    });
    assert.equal(decided.status, 303, "approval redirects to the client");
    const back = new URL(decided.location);
    assert.equal(`${back.origin}${back.pathname}`, redirectUrl);
    assert.equal(back.searchParams.get("state"), this.stateValue, "the state comes back");
    assert.equal(back.searchParams.get("iss"), base, "the issuer comes back (RFC 9207)");
    this.authorizationCode = back.searchParams.get("code");
    assert.ok(this.authorizationCode, "a code");
  }
}

// ---- The flow ----------------------------------------------------------------------------------------
const provider = new HeadlessProvider();

// Without a token the endpoint's resource metadata still leads the way.
const resource = await (await fetch(`${base}/.well-known/oauth-protected-resource`)).json();
assert.equal(resource.resource, serverUrl);
assert.deepEqual(resource.authorization_servers, [base]);
const metadata = await (await fetch(`${base}/.well-known/oauth-authorization-server`)).json();
assert.ok(metadata.registration_endpoint, "dynamic client registration is offered");
assert.deepEqual(metadata.code_challenge_methods_supported, ["S256"]);

assert.equal(await auth(provider, { serverUrl, scope }), "REDIRECT");
assert.match(provider.saved.client.client_id, /^cove_app_/, "the client registered itself");
assert.equal(await auth(provider, { serverUrl, scope, authorizationCode: provider.authorizationCode }), "AUTHORIZED");
assert.equal(provider.saved.tokens.token_type.toLowerCase(), "bearer");
assert.ok(provider.saved.tokens.refresh_token, "a refresh token");
console.log("authorized: client", provider.saved.client.client_id);

const client = new Client({ name: "mcp-oauth-check", version: "1.0.0" }, { capabilities: {} });
await client.connect(new StreamableHTTPClientTransport(new URL(serverUrl), { authProvider: provider }));
const { tools } = await client.listTools();
assert.ok(tools.some((tool) => tool.name === "whoami"), "whoami is listed");
console.log(`${tools.length} tools listed`);
const who = await client.callTool({ name: "whoami", arguments: {} });
assert.ok(!who.isError, JSON.stringify(who));
assert.ok(JSON.stringify(who).includes(login), "whoami names the signed-in user");
console.log("whoami ok");
await client.close();

// The token works only as long as the grant: revoking it at the token endpoint ends it at once.
const revoked = await fetch(`${base}/login/oauth/revoke`, {
  method: "POST",
  headers: { "content-type": "application/x-www-form-urlencoded" },
  body: new URLSearchParams({
    client_id: provider.saved.client.client_id,
    token: provider.saved.tokens.access_token,
  }),
});
assert.equal(revoked.status, 200);
const after = await fetch(serverUrl, {
  method: "POST",
  headers: {
    "content-type": "application/json",
    accept: "application/json, text/event-stream",
    authorization: `Bearer ${provider.saved.tokens.access_token}`,
  },
  body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "ping" }),
});
assert.equal(after.status, 401, "the revoked token is refused");
assert.match(after.headers.get("www-authenticate"), /resource_metadata=/);
console.log("MCP OAuth check passed");
