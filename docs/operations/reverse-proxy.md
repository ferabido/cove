# HTTPS and reverse proxies

## Built-in HTTPS

```toml
[http]
tls_cert_file = "/etc/ferabido-cove/fullchain.pem"
tls_key_file  = "/etc/ferabido-cove/privkey.pem"
redirect_listen = "0.0.0.0:80"   # optional: answers 308 to https
```

rustls in the process; HTTP/2 and HTTP/1.1 through ALPN. The files are re-read when they change (checked every
`http.tls_reload_secs`, default 300 s), so a renewal needs no restart. A key without certificate, or the other
way round, stops the start. **Automatic certificates (ACME) are not built in**: no pure-Rust ACME client
passes the project's dependency policy. Use certbot, lego or acme.sh, or a proxy that does ACME (Caddy).
Set `base_url` to the https address.

## Behind a proxy

Set `http.trusted_proxies` to the proxy's address; only then `X-Forwarded-For`/`Forwarded` is believed
(client address for rate limits, https detection). Keep `base_url` equal to the public address. Pushes can be
large: lift the proxy's body limit and timeouts for `/<owner>/<repo>.git/`.

Caddy:

```
git.example.org {
    reverse_proxy 127.0.0.1:3000
}
```

nginx:

```nginx
server {
    listen 443 ssl http2;
    server_name git.example.org;
    client_max_body_size 0;
    proxy_request_buffering off;
    location / {
        proxy_pass http://127.0.0.1:3000;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 3600s;
        proxy_buffering off;          # MCP streams
    }
}
```

Traefik (file provider):

```yaml
http:
  routers:
    cove: { rule: "Host(`git.example.org`)", service: cove, tls: { certResolver: letsencrypt } }
  services:
    cove: { loadBalancer: { servers: [{ url: "http://127.0.0.1:3000" }] } }
```

SSH is not HTTP: forward TCP 22 to `ssh.listen` and set `ssh.advertised_port = 22`.

## Under a sub-path

`base_url = "https://example.org/forge"` serves every route below `/forge` (and `/healthz`, `/readyz` at the
root too). The proxy forwards `/forge/...` unchanged. Links the web interface renders by hand are built from
the root, so a sub-path is supported for MCP and git; prefer a host name for the web interface.
