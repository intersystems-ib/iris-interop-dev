# iris-interop-dev

Connect Claude Code and other AI coding assistants directly to a live InterSystems IRIS
instance. The AI can compile classes and routines, run ObjectScript, execute SQL, run `%UnitTest`
tests, read globals, drive Interoperability productions, and inspect class definitions — without
leaving the chat.

Works with IRIS installed natively on Windows or Linux, and with Docker. Supported versions:

| Instance | Status |
|---|---|
| IRIS 2023.1 or later | All profiles and tools |
| IRIS 2018.1 and Caché 2018.1 | Since 0.31.0, over HTTP, with the `routines` profile: see [Caché 2018.1 and IRIS 2018.1](#caché-20181-and-iris-20181) |

> **What this is.** `iris-interop-dev` is the **streamlined fork** of the community
> [`intersystems-community/iris-agentic-dev`](https://github.com/intersystems-community/iris-agentic-dev)
> MCP server, with **two locked profiles**: `interop` (the default) for Interoperability
> productions, and `routines` for legacy ObjectScript (routines and globals); `interop,routines`
> serves both on one server. It ships as a **single binary (no Python)**, and uses a **distinct MCP
> server name (`iris-interop-dev`)** so it can be installed alongside the original. **Tool names are
> identical**, so the [`intersystems-ib/iris-interop-skills`](https://github.com/intersystems-ib/iris-interop-skills)
> plugin works with either server. It is the binary baked into the *"De Prompt a Producción"*
> workshop VM, and the one the [`intersystems-ib/iris-legacy-kit`](https://github.com/intersystems-ib/iris-legacy-kit)
> plugin pins and starts with the `routines` profile.

---

## Quick start: Claude Code

**1. Install the binary** from the [latest release](https://github.com/intersystems-ib/iris-interop-dev/releases/latest):

```bash
# macOS — picks arm64 or Intel from `uname -m`, so the same line works on either
arch=$([ "$(uname -m)" = "arm64" ] && echo arm64 || echo x64)
curl -fsSL "https://github.com/intersystems-ib/iris-interop-dev/releases/latest/download/iris-interop-dev-macos-$arch" \
  -o /usr/local/bin/iris-interop-dev && chmod +x /usr/local/bin/iris-interop-dev
xattr -d com.apple.quarantine /usr/local/bin/iris-interop-dev 2>/dev/null
```

<!-- install:linux — this block is EXTRACTED AND EXECUTED, against a stubbed `uname` and `curl`, by
     crates/iris-agentic-dev-core/tests/a_wrong_arch_download_verifies_before_it_fails.rs. The
     marker is how that test finds it; move the marker if you move the block. -->

```bash
# Linux — picks x64 or arm64 from `uname -m`, and REFUSES an architecture with no published
# asset instead of downloading one built for a different machine. That is deliberate: the
# wrong-architecture binary downloads, hash-verifies, and only then dies at exec, which reads
# as a broken release rather than a missing build (#543, and #423 before it on macOS).
case "$(uname -m)" in
  x86_64|amd64)  asset=iris-interop-dev-linux-x64 ;;
  aarch64|arm64) asset=iris-interop-dev-linux-arm64 ;;
  *) echo "iris-interop-dev: no Linux release asset for $(uname -m) — published: x86_64/amd64, aarch64/arm64" >&2
     exit 1 ;;
esac
curl -fsSL "https://github.com/intersystems-ib/iris-interop-dev/releases/latest/download/$asset" \
  -o /usr/local/bin/iris-interop-dev && chmod +x /usr/local/bin/iris-interop-dev
```

On a distribution with an older glibc — Amazon Linux 2023, RHEL 8-9, Debian 12 — append `-musl` to
whichever asset the block above selected (`iris-interop-dev-linux-x64-musl`,
`iris-interop-dev-linux-arm64-musl`). Those are statically linked, so they have no glibc floor; the
two assets above are built on Ubuntu 24.04 and need GLIBC 2.39, which those distributions do not
have. The symptom is a download that hash-verifies and then fails at exec.

`scripts/select-release-asset.sh` in this repo answers the same question for any host, including
the refusal — `bash scripts/select-release-asset.sh` prints the asset name for the machine it runs
on, `--musl` asks for the static flavour, and `--list` prints every published asset.

**Windows**: download `iris-interop-dev-windows-x64.exe` from the
[releases page](https://github.com/intersystems-ib/iris-interop-dev/releases/latest), rename it to
`iris-interop-dev.exe`, and put it somewhere on disk (e.g. `C:\iris-interop-dev\iris-interop-dev.exe`).

**2. Register it as an MCP server.** The one-line form (works from any directory, user scope):

```bash
claude mcp add --scope user iris-interop-dev \
  --env IRIS_HOST=localhost --env IRIS_WEB_PORT=80 --env IRIS_WEB_PREFIX=irishealth \
  --env IRIS_USERNAME=_SYSTEM --env IRIS_PASSWORD=SYS --env IRIS_NAMESPACE=USER \
  -- /usr/local/bin/iris-interop-dev mcp
```

Or add it by hand to `~/.claude/settings.json`:

```json
{
  "mcpServers": {
    "iris-interop-dev": {
      "command": "iris-interop-dev",
      "args": ["mcp"],
      "env": {
        "IRIS_HOST": "localhost",
        "IRIS_WEB_PORT": "52773",
        "IRIS_USERNAME": "_SYSTEM",
        "IRIS_PASSWORD": "SYS",
        "IRIS_NAMESPACE": "USER"
      }
    }
  }
}
```

Restart Claude and **verify with the `check_config` tool** that it connects and the tools appear.

> **VS Code?** Three separate things get read as one here, so to be explicit about which is which:
>
> - **Claude Code's own VS Code extension works today, with no extra setup.** It is a front-end for
>   Claude Code and reads the same user-scope `~/.claude.json` registration shown above.
> - **Connection settings from VS Code are read natively by this binary.** `iris-interop-dev` parses
>   `.vscode/settings.json` — `objectscript.conn`, including named servers resolved through
>   `intersystems.servers` — from all **three** VS Code scopes, narrower winning: your user-scope
>   settings, the nearest `*.code-workspace` above you, and this folder's `.vscode/settings.json`.
>   That is what lets a folder which merely names a server (`"server": "workshop-iris"`) resolve
>   against the definition kept in the multi-root `.code-workspace` two levels up — and win over
>   whatever happens to answer on port 52773.
>
>   Two things stay under **your** control, not the editor's. `IRIS_PASSWORD` supplies the
>   password VS Code does not expose (it keeps secrets in an encrypted store this binary cannot
>   read), and **`IRIS_NAMESPACE` overrides the `ns` from settings** — so a deliberately
>   read-only default namespace stays in force and a write that forgets to name its namespace
>   still fails immediately. The full order, and the remaining limits, are at the top of
>   [`discovery.rs`](crates/iris-agentic-dev-core/src/iris/discovery.rs) (issue #187).
> - **What this fork does not carry is the Marketplace extension** that auto-registers the server,
>   and `skill install --agent copilot`. That path belongs to the upstream community tool — see
>   [`intersystems-community/iris-agentic-dev`](https://github.com/intersystems-community/iris-agentic-dev)
>   — and it is bound to the `iris-agentic-dev` binary, so it will not register this one.
>
> This fork ships as the `iris-interop-dev` binary; the workshop VM registers it for Claude Code.

---

## Other MCP clients (Cursor, Codex, …)

`iris-interop-dev mcp` is a plain stdio MCP server, so any client that can launch a command and
pass environment variables can drive it. Only the registration file differs — the binary, the
arguments and the environment are the same ones the Claude Code section uses above.

**Cursor** — `~/.cursor/mcp.json` for every project, or `.cursor/mcp.json` for one:

```json
{
  "mcpServers": {
    "iris-interop-dev": {
      "command": "/usr/local/bin/iris-interop-dev",
      "args": ["mcp"],
      "env": {
        "IRIS_HOST": "localhost",
        "IRIS_WEB_PORT": "52773",
        "IRIS_USERNAME": "_SYSTEM",
        "IRIS_PASSWORD": "SYS",
        "IRIS_NAMESPACE": "USER"
      }
    }
  }
}
```

**Codex CLI** — `~/.codex/config.toml`:

```toml
[mcp_servers.iris-interop-dev]
command = "/usr/local/bin/iris-interop-dev"
args = ["mcp"]
default_tools_approval_mode = "approve"

[mcp_servers.iris-interop-dev.env]
IRIS_HOST = "localhost"
IRIS_WEB_PORT = "52773"
IRIS_USERNAME = "_SYSTEM"
IRIS_PASSWORD = "SYS"
IRIS_NAMESPACE = "USER"
```

> Two things that cost real time when we ran the skills eval corpus under Codex:
> - **`default_tools_approval_mode = "approve"` is not optional** for non-interactive runs. Without
>   it, `codex exec` cancels *every* MCP tool call (`user cancelled MCP tool call`) — reproduced 5/5
>   on codex-cli 0.146.1. `auto`, `writes`, project trust settings and feature flags did not help.
> - It must sit **inside `[mcp_servers.<name>]` and before the `.env` subtable header**. TOML puts any
>   bare key written after that header into the env table instead, silently.

Whatever the client:

- **Verify with `check_config` first.** It reports `mcp_version`, `connected`, host/port/namespace and
  the active toolset from a cached snapshot — no IRIS round-trip — so it answers even when IRIS is
  down, which makes it the right first call to tell "MCP not registered" from "IRIS unreachable".
- **`IRIS_TOOLSET` selects the tool surface** (`--toolset` also works). This fork defaults to
  `interop` — the tools listed under [Tools](#tools-interop-profile). `baseline` exposes everything
  the binary carries. No count is written here on purpose: they have been wrong before, and
  `tools/list` on your own build is the only answer that cannot go stale.
- **A name this build does not recognise refuses to start** (#541), naming the valid profiles. It
  used to fall back to `baseline` — the *widest* surface — so a typo bought more tools than any
  correct value would have, silently. If startup fails with that message, check the spelling
  against the table below rather than the release you remember: `routines` did not exist before
  #531, and asking an older binary for it got you everything.
- **`IRIS_TOOLSET=routines` is for legacy ObjectScript** (#531): `.mac` routines with dot syntax,
  `$PIECE`-delimited records in globals, cross-reference globals, LOCK/TSTART. Use it when the code
  you are working on has no production — it drops the production, routing-rule, lookup, credential
  and HL7 tools, which otherwise invite an agent to look for interop structure that is not there,
  and it adds the globals tools (`iris_global`, `global_preview`, `global_kill`, #532) and two
  read-only tools the interop profile excluded on scope: `iris_search` (which routine references
  this global — a name search cannot answer that) and `iris_info` (the namespace's documents, jobs
  and web applications; `modified` is refused since 0.31.0, because Atelier needs database hashes
  for it). See [Tools (routines profile)](#tools-routines-profile). Execution, compilation, testing
  and introspection are the same in both profiles,
  and so are the write gate and the read-only modes. `check_config` reports the active profile in
  its `toolset` field.
- **`IRIS_TOOLSET=interop,routines` is for a namespace that has both** (#579): legacy routines and
  a production, on one server instead of two. It serves both profiles' tools, each once, with one
  difference from `routines`: globals are read-only. `iris_global` serves `get`, `list` and `walk`
  and refuses `set` with `ACTION_NOT_IN_TOOLSET`, and `global_preview` and `global_kill` are not
  served, because a production keeps its message bodies in globals and the reserved-name refusal
  does not cover a project's own message classes. Order does not matter, and `check_config`
  reports `interop,routines`. Only `interop` and `routines` combine: a list naming another profile,
  or a name this build does not know, refuses to start.
- **`IRIS_LOG_FILE=<path>` is how a session's traces survive it.** An MCP client keeps the server's
  stderr to itself, so without this there is nothing to read after a failed run.
- **A running client keeps the binary it started with.** After installing a new release, restart the
  client — `check_config`'s `mcp_version` tells you which build is actually answering.

---

## Connecting to IRIS

### Native IRIS on Windows or Linux (no Docker)

Add a `.iris-agentic-dev.toml` file to your project root (the config filename is unchanged from the
upstream codebase):

```toml
host = "localhost"
web_port = 80        # IIS default for IRIS 2024.1+; use 52773 for pre-2024.1
namespace = "USER"
username = "_SYSTEM"
password = "SYS"
```

A file that names `host` or `container` needs a password: `password` in the file, or `IRIS_PASSWORD`
in the environment (which keeps it out of a committed file). Without either, the server refuses to
start, `hook post-edit` blocks the edit and `check_config` reports `problem: missing_password`; it no
longer connects with `SYS` in silence (#584). A `docker_only` file needs none.

**Port reference**

| IRIS version | Web server | Default port |
|---|---|---|
| 2024.1+ on Windows | IIS | 80 |
| 2024.1+ on Linux | Apache | 80 |
| Pre-2024.1 (any OS) | Private Web Server (PWS) | 52773 |
| Caché 2018.1 | Private Web Server (PWS) | 57772 |

#### Windows IIS: `/api` web application required

This is the most common failure on Windows. IIS needs an explicit `/api` web application mapped to the
IRIS Web Gateway module. Without it, `/api/atelier` returns 404 — even when the Management Portal loads.

**To fix:**
1. Open **IIS Manager** → expand your server → **Sites** → **Default Web Site**
2. Right-click → **Add Application**. Alias: `api`, physical path: `C:\InterSystems\IRIS\CSP\bin` (adjust to your install path)
3. Add a wildcard script handler mapping: executable = `CSPms.dll`, no verb restriction
4. Verify `CSP.ini` contains an `[APP_PATH:/api]` section

**`localhost` vs `127.0.0.1`**: on some older Web Gateway builds, `localhost` causes a brief connection
error before each request. If you see delays, set `host = "127.0.0.1"`.

### Docker

Run `iris-interop-dev init` in your project directory — it detects running IRIS containers and writes
`.iris-agentic-dev.toml` automatically:

```bash
iris-interop-dev init
```

Or configure manually:

```toml
container = "myapp-iris"
namespace = "MYAPP"
```

Enterprise IRIS images (`intersystems/iris`, `intersystems/irishealth`) ship without a built-in web
server — run the ISC Web Gateway container alongside IRIS and point `web_port` at it.

### Caché 2018.1 and IRIS 2018.1

Since 0.31.0 the server works against Caché 2018.1 (Atelier API 4) and IRIS 2018.1 (Atelier API 2)
as a development instance, over HTTP. Configure them by `host` and `web_port`, **without
`container`**:

```toml
host = "cache-dev.example"
web_port = 57772     # Caché's private web server
namespace = "USER"
username = "dev"
                     # password from IRIS_PASSWORD, kept out of the file
```

```bash
IRIS_TOOLSET=routines iris-interop-dev mcp
```

- **HTTP only.** The docker transport runs `iris session`, which a Caché container does not have
  (its terminal is `csession`). An IRIS 2018.1 container's terminal usually asks for a user name:
  the server recognises the prompt and answers `DOCKER_LOGIN_REQUIRED` instead of sending code as
  credentials, and `iris_test` falls back to HTTP. Some 2018.1 container images disable `_SYSTEM`;
  use another user with `%All`.
- **One licence connection per server.** Each server keeps one CSP session, from its startup probe
  to its exit, and ends it with `IRISLogout=end&CacheLogout=end` (Caché ignores `IRISLogout`).
  Caché counts one licence unit for up to 25 connections of one user from one address, so up to 25
  servers or subagents of one user share one unit. Measured on Caché 2018.1.13: 20 parallel servers
  held 1 unit and left no session after exit; on a 1-user and on a 2-user key, 20 parallel servers
  of 20 calls each ran 400 of 400 calls. A 503 from the instance (out of licences, or the service
  is down) is `IRIS_UNAVAILABLE`, with the licence remedy in its hint.
- **What was tested.** The `routines` profile: 70 of 72 functional cases pass on Caché 2018.1.13
  and IRIS 2018.1.2 (documents, compile, execute, `&sql`, globals, search, macros, `%UnitTest`,
  debug, compare, source control). The two others are the same on current IRIS:
  `iris_debug` `source_map` refuses with `UNSUPPORTED_IRIS_VERSION`, because
  `%Studio.Debugger.MapToINT` is absent there as on IRIS 2026.1 and 2027.1 (`map_int` works), and
  `iris_source_control` `menu` answers `SCM_UNAVAILABLE` on a namespace with no source control.
  `%UnitTest.Manager` there refuses `/verbose`, so `iris_test` runs without it. The `interop`
  profile has not been tested on Ensemble 2018.1.

### Connection discovery order

`iris-interop-dev` resolves the IRIS connection in this order — first match wins:

1. CLI flags (`--host`, `--web-port`, `--scheme`)
2. `.iris-agentic-dev.toml` in the workspace root
3. Environment variables (`IRIS_HOST`, etc.)
4. Running Docker containers (scored by workspace name similarity)
5. Localhost port scan (52773, 41773, 51773, 8080)

### Several IRIS instances in one server

One server can reach several IRIS instances, for example the interoperability instance and the
legacy application it integrates with. Give the file `mode = "operate"` and one
`[instance.<name>]` block per instance, the spelling upstream iris-agentic-dev uses, so one file
serves both servers:

```toml
mode = "operate"

[instance.lab]
host = "127.0.0.1"
web_port = 52773
namespace = "LABINT"
source_control = "server"   # optional: client, server or none, for this instance only

[instance.his]
host = "his-dev.example.local"
web_port = 57772
namespace = "HIS"
```

- Every tool that reaches IRIS takes `server=<name>`, and the tool list names the instances. With
  more than one instance, a call without `server` is refused (`SERVER_REQUIRED`), and so is a name
  the file does not define (`SERVER_NOT_FOUND`). Neither is sent to a default instance.
- Each instance has its own connection, write gate (a LIVE instance refuses writes while a
  development one beside it accepts them), source-control mode, check-out state and credentials.
- `check_config` without `server` reports every instance under `instances`; with `server` it
  reports that one.
- Credentials stay out of the file: `IRIS_USERNAME_<NAME>` and `IRIS_PASSWORD_<NAME>` (the name
  upper-cased, other characters as `_`: instance `his-1` reads `IRIS_PASSWORD_HIS_1`), then the
  shared `IRIS_USERNAME` and `IRIS_PASSWORD`.
- Instances are reached over HTTP only: a block needs `host`, and `container` or `docker_only` are
  refused, because the docker fallback reads one `IRIS_CONTAINER` for the whole server. For the
  same reason `IRIS_CONTAINER` is ignored while instances are configured.
- The instances are read at startup: restart the server after editing the file.
- `compile`, `hook` and `sync` work on one instance: `--server <name>` (or `IRIS_SERVER`) chooses
  it, and is required when there are several. A bad block (no host, a container, a source-control
  value that is not a mode, blocks without `mode = "operate"`) refuses the start, as a bad file
  always has.

### Environment variables

| Variable | Default | Description |
|----------|---------|-------------|
| `IRIS_HOST` | `localhost` | IRIS web gateway hostname |
| `IRIS_WEB_PORT` | `52773` | Web gateway port |
| `IRIS_SCHEME` | `http` | `http` or `https` |
| `IRIS_WEB_PREFIX` | _(empty)_ | URL path prefix for non-root gateway installs (e.g. `irishealth`) |
| `IRIS_USERNAME` | `_SYSTEM` | IRIS username |
| `IRIS_PASSWORD` | `SYS` | IRIS password. The default applies only when the environment chooses the instance (`IRIS_HOST`, or the localhost and Docker scans). A `.iris-agentic-dev.toml` that names `host` or `container`, or a `--host` flag, needs a password from the file, `--password` or this variable, and is refused without one (#584) |
| `IRIS_NAMESPACE` | `USER` | Default namespace |
| `IRIS_CONTAINER` | _(empty)_ | Docker container name — required for Docker-dependent tools |
| `IRIS_TOOLSET` | `interop` | Tool surface: `interop` (the locked profile), `routines` (legacy routines and globals, #531), `interop,routines` (both on one server, globals read-only, #579), `baseline` (full upstream surface), `nostub` or `merged`. An unrecognised name, or a list naming anything but `interop` and `routines`, refuses to start (#541). Same as `--toolset` |
| `IRIS_LOG_FILE` | _(empty)_ | Mirror server traces to this file — the only trace that outlives an MCP session |
| `IRIS_DISCOVERY_TIMEOUT_MS` | `2000` | How long startup waits for IRIS discovery before serving. Missing this window is not fatal — the connection is adopted whenever the probe finishes — so raise it only if you would rather `initialize` block than serve unconnected |
| `IRIS_ALLOW_PROD` | _(unset)_ | Allow MUTATING calls on a connection that is not write-allowed (Live system mode, or a production-looking namespace). Reads are never blocked, so this is only needed to write. Set to `1` deliberately |
| `IRIS_SOFT_READ_ONLY` | _(unset)_ | Ask for read-only: every MUTATING call is refused regardless of what the instance looks like. **Beats `IRIS_ALLOW_PROD`** — an explicit request is not a heuristic, so it cannot be overridden by one. The tools that answer by writing a temporary class still work (see `IRIS_STRICT_READ_ONLY`). Set to `1` |
| `IRIS_STRICT_READ_ONLY` | _(unset)_ | As above, and additionally refuses the tools that answer by PUT/compile/delete of a scratch class in `IrisDevTmp` — `iris_table_info`, `iris_production_diff`, `iris_message_body`, the `hl7_schema_*` pair and the rest of `GENERATOR_WRITE_TOOLS`. They are read-only in intent but the data they read has no SQL projection to reach it through, so strict is the level for an instance that must not be written at all. Those tools are also absent from the advertised list. Wins over `IRIS_SOFT_READ_ONLY` if both are set. Set to `1` |
| `IRIS_BLOCK_CODEGEN` | _(unset)_ | Refuse an `iris_doc` put whose class declares `CodeMode = objectgenerator`. Off by default: a generator grants no capability `iris_execute` does not already have on a write-allowed connection, and on a Live one `IRIS_ALLOW_PROD` already governs the write. Turn it on where a *later* compile, by *another* identity, is the thing you are protecting. The methods are named in `compile_time_methods` on every put either way |
| `IRIS_AGENT_LABEL` | _(unset)_ | A name for this agent, added to the `User-Agent` of every request to IRIS (`iris-interop-dev/<version> (mcp; <label>; <client>/<version>)`) so the Web Gateway log and `%request` can tell agents apart. ASCII only, capped at 64 bytes. Self-reported, not a security control (#504; see [docs/production-profile.md](docs/production-profile.md)) |
| `IRIS_DISCOVERY_RETRY_SECS` | `15` | Minimum gap between lazy re-probes when a session has no connection. A session started before IRIS was ready heals on a later tool call instead of answering `IRIS_UNREACHABLE` for its lifetime |
| `IRIS_INTEROP_SCM` | `client` | Source-control mode: `client` (the files are the truth; uploads overwrite), `server` (the namespace is the truth, kept by a source-control class such as CCR; `iris_doc` put is checked against the version this session read) or `none` (no source control; the namespace is the truth, checked the same way). `files` and `ccr` are read as `client` and `server`. A `.claude/iis-scm` file holding the mode does the same in a folder Claude Code does not trust yet, and `source_control` in `.iris-agentic-dev.toml` (or an instance block) outranks both. The iris-interop-skills hooks read the same switch. See [Working under source control in the namespace](#working-under-source-control-in-the-namespace) |
| `IRIS_SERVER` | _(unset)_ | With several `[instance.<name>]` blocks: the instance `compile`, `hook` and `sync` use. Same as `--server`. The MCP server takes `server=` on each call instead, so it refuses to start while this is set |
| `IRIS_USERNAME_<NAME>`, `IRIS_PASSWORD_<NAME>` | _(unset)_ | Credentials for instance `<name>` of a multi-instance file, before the shared `IRIS_USERNAME` / `IRIS_PASSWORD` |
| `OBJECTSCRIPT_WORKSPACE` | `$PWD` | Workspace root for `.iris-agentic-dev.toml` lookup |
| `OBJECTSCRIPT_SKILLMCP_NAMESPACE` | _(connection namespace)_ | Namespace holding the `^SKILLS` / `^KBCHUNKS` registry (baseline toolset). Defaults to the connection namespace (`IRIS_NAMESPACE` / `--namespace`); set it only to centralise the registry in one namespace |

---

## The interop skills

This server is the runtime for the **[`intersystems-ib/iris-interop-skills`](https://github.com/intersystems-ib/iris-interop-skills)**
Claude Code plugin — 20 skills that steer Claude when building IRIS For Health Interoperability
productions (messages, BS/BP/BO, BPL, DTL, HL7 schemas, SOAP/REST/FHIR/DICOM, alerting, security,
lifecycle), plus governance hooks, subagents and a post-build conformance review. Install it with:

```text
/plugin marketplace add intersystems-ib/iris-interop-skills
/plugin install iris-interop-skills@iris-interop-skills
```

## The legacy kit

For legacy ObjectScript, the **[`intersystems-ib/iris-legacy-kit`](https://github.com/intersystems-ib/iris-legacy-kit)**
Claude Code plugin pins this binary and starts it with the `routines` profile (or
`interop,routines`). It adds an edit loop over the repository's source files (upload and compile
on each edit, static checks with ascot, legacy smells such as naked references or `LOCK` without
a timeout), skills for routine and global idioms, characterization tests before a change, a
global map, and a bootstrap for Docker or an existing development instance. Install it per project:

```bash
claude plugin marketplace add intersystems-ib/iris-legacy-kit --scope project
claude plugin install iris-legacy@iris-legacy-kit --scope project
```

## Working under source control in the namespace

Where source control lives in IRIS rather than in git on the client, the namespace is the truth
and a local file is at best a copy. That covers server-side source-control hooks (a
`%Studio.SourceControl` subclass set for the namespace) and CCR, InterSystems' change control,
whose hooks (`%Studio.SourceControl.ISC`) export each saved item and queue it for a CCR. Every
write this server makes goes through Atelier, which runs the namespace's hooks (`OnBeforeSave`,
`OnAfterSave`), so the hooks see each save. A save a hook refuses is reported as refused, with the
hook's reason, by `iris_doc` and by `hook post-edit`. IRIS signals that refusal with HTTP 200 and
the reason in `result.status`, so a check of the HTTP code alone would miss it.

### What `IRIS_INTEROP_SCM=ccr` changes

- **`iris_doc` put no longer overwrites blindly.** It names the version this session last read or
  wrote (`If-None-Match`) instead of sending `?ignoreConflict=1`. When IRIS holds another version,
  because someone saved it in the meantime, the put is refused with `DOC_CONFLICT` and IRIS keeps
  that version. A document this session never read is refused the same way when it exists, and
  created when it does not. The way out is always `iris_doc get` → apply the change to that
  version → put. Compiling does not move the version, so `put` → `iris_compile` → `put` goes
  through.
- **`check_config` reports `scm_mode`**, plus `scm_mode_warning` for a setting that is not a mode
  (it falls back to `files`, which keeps the checks it already had).
- The iris-interop-skills hooks switch from "files first" to "read before put" on the same setting.

Set it where both halves see it: `{"env": {"IRIS_INTEROP_SCM": "ccr"}}` in the project's
`.claude/settings.json` reaches the hooks and the MCP server Claude Code starts, once the folder is
trusted. A `.claude/iis-scm` file containing `ccr` also works before then. The `env` block of an
MCP server in `.mcp.json` reaches only the server, never the hooks.

### Working under CCR

1. **Connect as the developer's own IRIS user**, not a shared account: check-outs, the
   uncommitted queue and the CCR record are attributed to it. Point at the **BASE** namespace and
   pass `namespace=` on every call.
2. **The edit loop:** `iris_source_control action=checkout` → `iris_doc get` → edit →
   `iris_doc put` → `iris_compile` → `iris_doc get` again (the hook may have added
   `Parameter SrcVer`). Release what you did not change with
   `iris_source_control action=execute action_id=%UndoCheckout`.
3. **What the CCR menu allows through `iris_source_control`**, measured on a connected BASE by the
   iris-interop-skills `ccr-workflow` skill:

   | Menu item | Through `iris_source_control` |
   |---|---|
   | `%CheckOut`, `%UndoCheckout`, `%AddToSourceControl`, `%GetLatest` | Works (`checkout` / `execute`), answering the yes/no dialog |
   | `%CheckIn`, `CommitChanges`, `CCRControls`, `Diff`, `TakeOwnership` | A page in the CCR UI: use the UI |
   | `%Disconnect`, `%Reconnect` | Run at once: never by an agent |

4. **Connected BASE:** without a valid Perforce ticket for the IRIS user, a check-out comes back as
   a CCR login page. Log in through the source-control menu first. `IRIS_SCM_ALLOW_CHECKIN` stays
   off.
5. **Not done by this server:** bundle, upload, CCR state transitions and peer review stay with
   the people in the CCR UI.

### A local copy kept in step (the legacy kit)

The [legacy kit](#the-legacy-kit) edits files, so with IRIS as the truth it keeps a local copy in
step with the namespace through three commands. Each one records, in a sync store (a JSON file),
the IRIS version each copy came from:

- `iris-interop-dev sync --sync-store P --dir src [--match GLOB] [--exclude GLOB] [--check]`
  writes a copy of each source document that has none, and refreshes a copy whose IRIS version
  moved. A copy that differs from IRIS (edits that never reached it) gets IRIS's version, and its
  text goes to `iris-dev-conflicts/yours/` beside the store (the folder is named after the store's
  file: `iris-dev-sync[.<instance>].json` → `iris-dev-conflicts/`, `iris-legacy-sync.json` →
  `iris-legacy-conflicts/`). It deletes nothing, and leaves out `%` documents,
  generated ones and the InterSystems libraries an interop or health namespace maps in (`Ens*`,
  `HS.*`, …; `--include-libraries` keeps them).
- `hook pre-edit --sync-store P` (a `PreToolUse` hook) makes an edit start from IRIS's version: a
  copy IRIS changed is refreshed, and the edit is blocked once so it is redone on the new text.
  Local edits that never reached IRIS are set aside the same way as on a sync.
- `hook post-edit --sync-store P --truth iris|files` saves checked against the recorded version.
  With `--truth iris`, when IRIS changed in the meantime the file gets IRIS's version and the edit
  goes to `iris-dev-conflicts/yours/`, to be re-applied: nobody's change is lost, and nothing
  unmerged can be saved over a colleague's. The file also gets back what a hook changed on save.
  With `--truth files` (git on the client, on a shared instance), the first upload of a file
  overwrites and each later one is checked: a conflict keeps the edit in the file and puts IRIS's
  version in `iris-dev-conflicts/`. Saving again is the decision to overwrite it.

---

## Tools (interop profile)

Most tools work over the Atelier REST API against any IRIS instance; Docker-only tools accept an
`IRIS_CONTAINER` but also run over HTTP/Atelier against native/remote IRIS.

**Code & data** — `iris_doc` (read/write/delete documents), `iris_compile` (compile, errors with line
numbers), `iris_execute` (run ObjectScript), `iris_query` (SQL → JSON rows), `iris_test` (run
`%UnitTest`, structured pass/fail), `iris_get_log` (fetch a truncated result by `log_id`),
`iris_execute_method` (invoke a ClassMethod by name), `iris_coverage` (line coverage of a `%UnitTest`
run, via `%Monitor.System.LineByLine`), `stream_inspect` (read a stream body by id — size plus the
first `max_chars` as exact bytes; an id that does not exist is reported as such rather than as an
empty stream, and a CR-separated HL7 body keeps its segments),
`compare_namespace` / `compare_document` (diff two namespaces on the connected instance, or one
document across them — `in_sync` is never claimed by a comparison that examined nothing),
`iris_source_control` (drive the instance's own `%Studio.SourceControl` hooks — status, the action
menu, checkout, and the SCM actions themselves; `status` and `menu` stay available on a read-only
connection, while check-in, get-latest and disconnect go through the write gate).

**Introspection** — `docs_introspect` (methods/properties/XData/superclasses), `iris_symbols` (search
classes/methods), `iris_table_info` (real projected table + columns), `check_config` (active connection
state), `find_subclass_implementations` (who overrides a method), `iris_debug` (map a .INT offset back
to source, error logs), `iris_symbols_local` (parse a `.cls` on disk — no IRIS round trip),
`iris_macro` (expand a macro / read an include), `iris_doc_search` (full-text search of the class
documentation on this instance).

**Interoperability** — `iris_production` (start/stop/update/status/recover/autostart),
`iris_production_item` (item get/set settings), `iris_interop_query` (logs, queues, message
archive/trace), `iris_message_body` (read a message body — string/stream containers and any
`EnsLib.EDI.Document`: HL7 v2, X12, ASTM, EDIFACT, EDI XML — with a PHI gate),
`iris_business_rule_info` (list/describe routing rules), `iris_production_diff` (running config vs
committed source), `extract_message_map_routing` (message-map targets of a business process),
`iris_lookup_manage` / `iris_lookup_transfer` (lookup tables), `iris_credential_list` /
`iris_credential_manage` (SSL/credentials), `hl7_schema_list` / `hl7_schema_inspect` (the HL7 v2
schemas this instance actually carries, and their segments/fields — both refuse with
`HL7_NOT_AVAILABLE` on a stock IRIS that has none).

**External data** — `iris_gateway_query` (read through a configured SQL Gateway connection to a
foreign database), `iris_gateway_manage` (`probe` whether a JDBC gateway can run here at all, `list`
the connections defined on the instance, `test` one end to end — and get back WHICH failure mode it
is, each with its own remedy, instead of one opaque "connection failed"; `create` and `delete` a
JDBC connection, write-gated, with the stored password never returned by any action).

---

## Tools (routines profile)

`IRIS_TOOLSET=routines` serves the **Code & data** and **Introspection** tools above, except
`stream_inspect` and `find_subclass_implementations`, and none of the Interoperability or External
data tools. It adds:

**Globals** — `iris_global` (`get` one node, `list` one level of subscripts, `walk` a bounded
subtree, `set` one node's value), `global_preview` (list exactly which nodes a delete would remove,
and issue a token for them) and `global_kill` (delete only the subtree a preview token names, after
checking it has not changed since). Under `interop,routines`, `iris_global` is read-only and the
other two are not served.

**Search and discovery** — `iris_search` (full-text search with a required document scope, e.g.
`["APP*.mac"]`: which routine references this global or label; with `regex: true` the server reads
the documents and matches each line itself), `iris_info` (the namespace's documents, the instance's
version and configuration, active jobs, web applications).

`tools/list` on your own build is the authoritative list.

---

## Troubleshooting

| Symptom | Likely cause | Fix |
|---------|-------------|-----|
| 404 on `/api/atelier` (Windows) | IIS missing `/api` web application | See Windows IIS setup above |
| `check_config` works but compile/search fail | Atelier web app `Recurse=0` | Management Portal → Security → Web Apps → `/api/atelier` → enable **Recurse** |
| `iris_execute` returns empty output | HTTP CodeMode only returns what your code `write`s | Use `write <expr>,!`, or wrap side effects as a `[SqlProc]` and read via `iris_query` |
| `DOCKER_REQUIRED` on native IRIS | `IRIS_CONTAINER` set unnecessarily | Retry without `IRIS_CONTAINER` — the interop tools run over HTTP |
| 403 on write operations | Insufficient permissions | Use a user with `%DB_USER` or `%All` role |
| Connection delays on Windows | `localhost` DNS issue | Use `host = "127.0.0.1"` in `.iris-agentic-dev.toml` |
| `IRIS_UNAVAILABLE` (HTTP 503) | Out of licence units, or the web application is down | Check the licence use in the Management Portal; on a user-counted key, older clients that never ended their sessions hold units until the `/api/atelier` session timeout |
| `DOCKER_LOGIN_REQUIRED` | The container's terminal asks for a user name (IRIS 2018.1, most Caché instances) | Configure the instance over HTTP, without `container` |

Verbose HTTP logging: `iris-interop-dev mcp --verbose 2>debug.log`.

---

## Commands

```bash
iris-interop-dev mcp                     # Start the MCP server
iris-interop-dev compile MyApp.Foo.cls   # Compile from the terminal
iris-interop-dev hook post-edit          # Claude Code PostToolUse hook: upload, compile, report
iris-interop-dev hook pre-edit --sync-store P   # PreToolUse hook: edit from IRIS's version
iris-interop-dev sync --sync-store P     # Bring local copies in step with the namespace
iris-interop-dev init                    # Generate .iris-agentic-dev.toml from running containers
iris-interop-dev --version               # Print version
```

---

## Security

To report a vulnerability, use **Report a vulnerability** on this repository's Security tab, never a
public issue: see [SECURITY.md](SECURITY.md). Before running the server against an instance with real
data, read [docs/production-profile.md](docs/production-profile.md): every place the binary connects
to, what it writes on the instance, and the settings that harden it.

## Contributing

Issues and pull requests welcome — file bugs at the
[Issues tab](https://github.com/intersystems-ib/iris-interop-dev/issues).

**Read [`CLAUDE.md`](CLAUDE.md) first.** It documents the one defect class this codebase produces more
than any other — a failure answered with a fact that looks like an answer — the constructs that cause
it, the repair that works, and how to run the gate without getting a false green from it.

This is an interop-focused fork of the community
[`intersystems-community/iris-agentic-dev`](https://github.com/intersystems-community/iris-agentic-dev);
upstream fixes to the shared codebase flow from there. The repositories in `intersystems-ib` are
community utilities and examples — **not** covered by official InterSystems support.
