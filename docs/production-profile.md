# Production profile: what iris-interop-dev connects to, and how to harden it

For a reviewer deciding whether to run this server against an IRIS instance that holds real data,
patient data included. Every statement here was checked against the source of the release it ships
with. When the code changes, this page changes with it.

## The short version

With the default toolset (`interop`) and an explicit connection, the binary opens exactly one kind
of outbound connection: **HTTP(S) to the IRIS web server you configured**, on the Atelier REST API
(`/api/atelier/`). It sends nothing to any other host.

The data the tools read from IRIS goes back to the **MCP client** over stdio: query rows, class
source, message bodies, event-log text. The MCP client passes it to whatever model it is configured
with. That hop is the client's, not this server's, and it is the one that matters most for patient
data: anything a tool returns is in the model's context.

## Every outbound destination

| Destination | When | What is sent |
|---|---|---|
| The IRIS web server (`IRIS_SCHEME://IRIS_HOST:IRIS_WEB_PORT/IRIS_WEB_PREFIX/api/atelier/`) | Every tool that touches IRIS | The IRIS username and password (HTTP Basic), then a CSP session cookie; the SQL, ObjectScript, class source or names each tool call carries; a `User-Agent` (below) |
| `localhost` on ports 52773, 80, 8080, 41773, 51773, 8443 and 443 | At startup, **only** when no instance is configured (no `--host`, no `IRIS_HOST`, no `IRIS_CONTAINER`, no `.iris-agentic-dev.toml`, no VS Code `objectscript.conn`) | A request to `/api/atelier/` on each port, with `IRIS_USERNAME`/`IRIS_PASSWORD` (default `_SYSTEM`/`SYS`) |
| The local Docker daemon (its socket) | At startup, to resolve `IRIS_CONTAINER`, or in the blind scan when nothing is configured | Container listing and inspection only |
| `docker exec` into `IRIS_CONTAINER` | Only when `IRIS_CONTAINER` is set, as the fallback for a call whose HTTP request to IRIS could not be made | The ObjectScript of that call, run with `iris session` inside the container |
| `raw.githubusercontent.com` | Only when the server is started with `--subscribe owner/repo` | A GET of that repository's published skills |
| `api.github.com` | Only for the `install` command, resolving a dependency declared with a GitHub source | A GET of that repository's tags |
| `api.openai.com` or `api.anthropic.com` | Only `iris_generate`, `iris_generate_class` and `iris_generate_test`, which exist in the `baseline`, `nostub` and `merged` toolsets and **not** in `interop` or `routines`, and only with `IRIS_GENERATE_CLASS_MODEL` and an API key set | Your description, and for `iris_generate_test` the introspected members of the class under test |

There is no telemetry, no update check and no documentation search over the network:
`iris_doc_search` searches the class and method documentation in the connected instance's own
`%Dictionary`, so the search term goes only to IRIS.

To confirm the tool surface you are running, list it: an MCP client's tool list, or
`tools/list` over stdio. The toolset is `IRIS_TOOLSET` (default `interop`).

## What it writes on the IRIS instance

- **The documents and data you ask it to.** `iris_doc` put, `iris_compile`, `iris_execute`, the
  production and lookup tools, and the rest of the mutating calls.
- **A scratch class, `IrisDevTmp.*`,** for the tools that run ObjectScript (`iris_execute` and the
  read tools whose data has no SQL projection). The class is written, compiled, run and deleted in
  the same call. `IRIS_STRICT_READ_ONLY` refuses those tools.
- **One CSP session per identity** for the life of the process, logged out at exit.

## What it keeps on this machine

- **In memory:** results too large to return inline, for `iris_get_log`, for
  `IRIS_LOG_TTL_MINUTES` (default 60). Nothing of it is written to disk.
- **On disk:** only `IRIS_LOG_FILE`, if you set it: the server's operational trace. Error text that
  IRIS returns can quote data, so treat that file as you would the instance's own logs.

## Hardening settings

| Setting | Effect |
|---|---|
| A dedicated IRIS account | The server can do whatever its account can. Give it the roles the work needs and nothing more; this is the control that holds even if every other one is bypassed. |
| `IRIS_HOST` (or `--host`), `IRIS_WEB_PORT`, `IRIS_NAMESPACE` | Name the instance explicitly. This skips the localhost and Docker scans, so credentials go only to the instance you chose. |
| `IRIS_SCHEME=https` | TLS to the web server. Certificates are verified by default. `IRIS_INSECURE=true` or `IRIS_TLS_VERIFY=false` turns that off; do not set either against a remote instance. |
| `IRIS_SOFT_READ_ONLY=1` | Every mutating call is refused, whatever the instance looks like. Wins over `IRIS_ALLOW_PROD`. |
| `IRIS_STRICT_READ_ONLY=1` | As above, and also refuses the tools that write a scratch class. The level for an instance that must not be written at all. |
| `IRIS_ALLOW_PROD` | Leave unset. Without it, a connection whose System Mode is LIVE or whose namespace looks like production refuses mutating calls. |
| `IRIS_BLOCK_CODEGEN=1` | Refuses an `iris_doc` put of a class with `CodeMode = objectgenerator`, for when a later compile by another identity is what you protect. |
| `IRIS_TOOLSET=interop` (the default) | Keeps the LLM-calling and community-skill tools out of the tool list. |
| `IRIS_AGENT_LABEL` | Names this agent in the `User-Agent` of every request (below). |

## Telling the agent's traffic apart

Every request to IRIS carries
`User-Agent: iris-interop-dev/<version> (<mcp|cli>[; <IRIS_AGENT_LABEL>][; <client>/<version>])`.
`<client>` is the name and version the MCP client reported when it connected (for example Claude
Code). The label and the client name are reduced to printable ASCII without `;`, `(` and `)`, and
capped at 64 bytes. The Web Gateway log and `%request.CgiEnvs("HTTP_USER_AGENT")` show it.

**It is self-reported, not a security control.** Any program can send any User-Agent. Use it to
attribute honest traffic; for anything stronger, give the server its own IRIS account and audit that
account. The requests to GitHub carry only `iris-interop-dev/<version>`, never the label or the
client name.

## A pinned install

Download one release's binary and its `SHA256SUMS`, check the hash, and point the MCP client at
that file. Nothing is downloaded at run time. Each release also publishes a CycloneDX SBOM,
`iris-interop-dev-<version>.cdx.json`, listing every locked Rust dependency. See
[SECURITY.md](../SECURITY.md#verifying-a-release).
