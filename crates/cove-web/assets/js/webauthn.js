// Passkeys and security keys (WebAuthn, E04.9). Pages work without it; with it, the buttons marked
//   <button data-webauthn="create|get" data-options-url="…" data-finish-url="…">
// run a ceremony: POST the options request, call navigator.credentials, POST the answer, and follow the
// "redirect" of the reply. Optional attributes:
//   data-kind          sent as "kind" with the options request (registration: passkey or security_key);
//   data-form          a selector; the fields named in data-fields (space separated) of that element are
//                      sent with both requests (the name of a new credential, the redirect_to of a sign-in);
//   data-status        a selector for the element that shows an error (its text is set, "hidden" removed);
//   data-codes-target  a selector for the element that shows recovery codes the server made;
//   data-error-failed, data-error-refused, data-error-limited  the (translated) messages.
// Buttons start hidden and are shown only when the browser supports WebAuthn; an element with
// data-webauthn-fallback (the "needs JavaScript" hint) is removed then.
// Binary values travel as base64url, the CSRF token in the header x-csrf-token.

function decode(text) {
  const base64 = text.replace(/-/g, "+").replace(/_/g, "/");
  const padded = base64 + "=".repeat((4 - (base64.length % 4)) % 4);
  const raw = atob(padded);
  const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
  return bytes.buffer;
}

function encode(buffer) {
  let raw = "";
  for (const byte of new Uint8Array(buffer)) raw += String.fromCharCode(byte);
  return btoa(raw).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function descriptors(list) {
  return (list || []).map((item) => ({ ...item, id: decode(item.id) }));
}

function creationOptions(options) {
  return {
    ...options,
    challenge: decode(options.challenge),
    user: { ...options.user, id: decode(options.user.id) },
    excludeCredentials: descriptors(options.excludeCredentials),
  };
}

function requestOptions(options) {
  return {
    ...options,
    challenge: decode(options.challenge),
    allowCredentials: descriptors(options.allowCredentials),
  };
}

function creationAnswer(credential) {
  return {
    id: credential.id,
    type: credential.type,
    response: {
      clientDataJSON: encode(credential.response.clientDataJSON),
      attestationObject: encode(credential.response.attestationObject),
    },
  };
}

function requestAnswer(credential) {
  const response = credential.response;
  return {
    id: credential.id,
    type: credential.type,
    response: {
      clientDataJSON: encode(response.clientDataJSON),
      authenticatorData: encode(response.authenticatorData),
      signature: encode(response.signature),
      userHandle: response.userHandle ? encode(response.userHandle) : null,
    },
  };
}

function csrfToken() {
  const meta = document.querySelector('meta[name="csrf-token"]');
  if (meta) return meta.content;
  const input = document.querySelector('input[name="_csrf"]');
  return input ? input.value : "";
}

async function post(url, body) {
  return fetch(url, {
    method: "POST",
    credentials: "same-origin",
    headers: { "content-type": "application/json", "x-csrf-token": csrfToken() },
    body: JSON.stringify(body),
  });
}

function fields(button) {
  const out = {};
  const form = button.dataset.form ? document.querySelector(button.dataset.form) : null;
  if (!form) return out;
  for (const name of (button.dataset.fields || "").split(/\s+/).filter(Boolean)) {
    const input = form.querySelector(`[name="${name}"]`);
    if (input) out[name] = input.value;
  }
  return out;
}

function fail(button, kind) {
  const status = button.dataset.status ? document.querySelector(button.dataset.status) : null;
  const message =
    (kind === "limited" && button.dataset.errorLimited) ||
    (kind === "refused" && button.dataset.errorRefused) ||
    button.dataset.errorFailed ||
    "";
  if (status) {
    status.textContent = message;
    status.hidden = false;
  }
}

function showCodes(button, codes) {
  const target = button.dataset.codesTarget ? document.querySelector(button.dataset.codesTarget) : null;
  const list = target && target.querySelector("[data-codes-list]");
  if (!target || !list) return false;
  list.replaceChildren(
    ...codes.map((code) => {
      const item = document.createElement("li");
      const element = document.createElement("code");
      element.textContent = code;
      item.append(element);
      return item;
    }),
  );
  target.hidden = false;
  return true;
}

async function run(button) {
  const create = button.dataset.webauthn === "create";
  const extra = fields(button);
  const status = button.dataset.status ? document.querySelector(button.dataset.status) : null;
  if (status) status.hidden = true;
  button.disabled = true;
  try {
    const request = { ...extra };
    if (button.dataset.kind) request.kind = button.dataset.kind;
    const started = await post(button.dataset.optionsUrl, request);
    if (!started.ok) return fail(button, started.status === 429 ? "limited" : "failed");
    const { token, options } = await started.json();
    let answer;
    try {
      if (create) {
        answer = creationAnswer(await navigator.credentials.create({ publicKey: creationOptions(options) }));
      } else {
        answer = requestAnswer(await navigator.credentials.get({ publicKey: requestOptions(options) }));
      }
    } catch {
      return fail(button, "failed");
    }
    const finished = await post(button.dataset.finishUrl, { ...extra, token, response: answer });
    if (!finished.ok) return fail(button, finished.status === 429 ? "limited" : "refused");
    const result = await finished.json();
    if (result.recovery_codes && result.recovery_codes.length && showCodes(button, result.recovery_codes)) return;
    location.assign(result.redirect || "/");
  } catch {
    fail(button, "failed");
  } finally {
    button.disabled = false;
  }
}

export function initWebauthn(root) {
  const buttons = root.querySelectorAll("[data-webauthn]");
  if (buttons.length === 0) return;
  if (!window.PublicKeyCredential || !navigator.credentials) return;
  for (const button of buttons) {
    button.hidden = false;
    button.addEventListener("click", (event) => {
      event.preventDefault();
      run(button);
    });
  }
  for (const hint of root.querySelectorAll("[data-webauthn-fallback]")) hint.remove();
}
