# Hosted cairn (k8s + Traefik)

One pod serves MCP over HTTP to several people. Each person (tenant) gets their own
SQLite file at `/data/tenants/<tenant>/graph.db`. A bearer token picks the tenant.
Give each device its own token so you can revoke one without the others.

## What the server can see

- **In transit:** Traefik terminates TLS. Inside the cluster, Traefik reaches the pod over plain HTTP.
- **At rest:** the graph files are plain SQLite on the volume. Encrypt the volume or the node disk (LUKS, an encrypted StorageClass).
- **Trust:** whoever runs the server or has volume access can read every tenant's memory. Only host people who trust you with that. `docs/multi-machine.html` describes the end-to-end encrypted alternative.

## Deploy

```sh
docker build -f deploy/Dockerfile -t ghcr.io/<you>/cairn:latest . && docker push ghcr.io/<you>/cairn:latest

# One line per device: tenant:token. Tenant is [a-z0-9-]{1,32}; tokens are 32+ chars.
{
  echo "thomas:$(openssl rand -hex 32)"
  echo "camille-phone:$(openssl rand -hex 32)"   # example
} > tokens
kubectl create namespace cairn
kubectl -n cairn create secret generic cairn-tokens --from-file=tokens=tokens
shred -u tokens   # keep the tokens in your password manager instead

# Edit the image, Host() and certResolver in k8s/cairn.yaml first.
kubectl apply -f deploy/k8s/cairn.yaml
```

Several tokens can name the same tenant. For example, two lines for `camille` give her
laptop and her phone the same memory. Each device keeps its own token, so you can revoke one alone.
To change tokens, update the Secret and restart the pod: `kubectl -n cairn rollout restart deploy/cairn`.

The first start downloads the embedding model (~130 MB) to `/data/hf`.
Until it finishes, search uses keywords only.

Do not put tinyauth forward-auth in front of `/mcp`. MCP clients can't follow a login
redirect, and cairn already checks the bearer token. The IngressRoute exposes only
`/mcp` and `/healthz`.

## OAuth sign-in (optional)

Instead of (or next to) static tokens, cairn can act as an OAuth resource server for an
existing OpenID provider such as tinyauth, Authelia or Keycloak. Clients that support MCP
OAuth (Claude connectors, Gemini CLI) then sign the person in at the provider; no token
to copy around. cairn checks each access token with the provider's userinfo endpoint
(cached 5 minutes) and maps the identity to a tenant through an allowlist.

```sh
CAIRN_OAUTH_ISSUER=https://auth.example.com     # the provider (its /.well-known/openid-configuration)
CAIRN_PUBLIC_URL=https://cairn.example.com      # where /mcp is served
CAIRN_OAUTH_USERS=camille,thomas=me             # identity[=tenant]; identity = preferred_username, email or sub
CAIRN_OAUTH_CLIENT_ID=...                       # optional: refuse JWTs minted for another client
```

- Register an OIDC client for cairn at the provider with the client's redirect URI
  (claude.ai: `https://claude.ai/api/mcp/auth_callback`) and give the client ID and secret
  to the MCP client (claude.ai: connector → Advanced settings).
- Route `/.well-known/oauth-protected-resource` (and `/.well-known/oauth-protected-resource/mcp`)
  to cairn as well: a 401 from `/mcp` points clients there.
- With OAuth on, `CAIRN_TOKENS_FILE` is optional; when present, both kinds of token work.
- The allowlist is read at start: after changing it, restart the pod. Revoking someone at the
  provider takes effect within 5 minutes (the userinfo cache).

## Connect clients

Use `URL=https://cairn.example.com/mcp`, with the token for the device.

| Client | How |
|---|---|
| claude.ai, Claude Desktop, Claude mobile | Settings → Connectors → Add custom connector → URL, Authentication "No sign in", Request headers: `Authorization: Bearer <TOKEN>`. Add it once on claude.ai and it appears in the apps too. Static headers are in beta (Pro, Max, Team). Claude reaches the server from Anthropic's cloud, so the URL must be public. |
| Claude Code | `claude mcp add --transport http cairn $URL --header "Authorization: Bearer $TOKEN"` |
| Gemini CLI / Antigravity CLI | in `~/.gemini/settings.json`: `"mcpServers": {"cairn": {"httpUrl": "<URL>", "headers": {"Authorization": "Bearer <TOKEN>"}}}` |
| Codex CLI | in `~/.codex/config.toml`: `[mcp_servers.cairn]` with `url = "<URL>"` and `bearer_token_env_var = "CAIRN_TOKEN"` |
| Gemini app (web, mobile) | Custom apps sign in with OAuth only, and need a personal account set to US and English. Needs the OAuth setup above; untested. |

A Claude connector uses one header for the whole account. Each person gets their own token, and that token works on every Claude device they use.

## Not done yet

- Backups: snapshot the PVC (Velero, or `sqlite3 graph.db ".backup ..."` in a CronJob).
- Server-sent events (GET `/mcp`). cairn never pushes, so POST-only is enough for the tools it serves.
