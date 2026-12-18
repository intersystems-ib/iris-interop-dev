# Security policy

iris-interop-dev is an open-source MCP server that lets an AI coding assistant develop against an
InterSystems IRIS instance. It is a fork of
[iris-agentic-dev](https://github.com/intersystems-community/iris-agentic-dev), maintained
separately. There is no support contract, and nothing here is a service-level guarantee.

## Reporting a vulnerability

Report it privately through GitHub: on this repository's **Security** tab, choose **Report a
vulnerability**, or go straight to
<https://github.com/intersystems-ib/iris-interop-dev/security/advisories/new>.

Please do not open a public issue, pull request or discussion for a vulnerability.

Include the version (`iris-interop-dev --version`), the toolset you ran (`IRIS_TOOLSET`), what you
did, what happened and what you expected. A tool call and its response, with credentials removed,
is usually the fastest way to show it.

### In scope

Anything that lets a caller:

- get past a safety gate: the write gate on a connection that is not write-allowed,
  `IRIS_SOFT_READ_ONLY` or `IRIS_STRICT_READ_ONLY`, the refusals for a missing or decoy namespace,
  or a confirmation (elicitation) step;
- leak or mishandle a credential: the IRIS password, a CSP session cookie, a SQL Gateway or
  interoperability credential, or an API key;
- run code or reach data that the configured IRIS account could not reach on its own;
- take over or crash the server process through the MCP interface.

### Out of scope

- What a configured, authorised IRIS account can already do. This server acts with that account's
  privileges, so give it an account with only the privileges the work needs.
- The behaviour of the AI assistant or model provider you connect. See
  [docs/production-profile.md](docs/production-profile.md) for what leaves the machine and where it
  goes.
- Vulnerabilities in IRIS itself: report those to InterSystems through its usual channel.
- Vulnerabilities in the upstream project that this fork does not share: report those to
  [iris-agentic-dev](https://github.com/intersystems-community/iris-agentic-dev).

## Supported versions

Only the latest release receives security fixes. Releases are listed at
<https://github.com/intersystems-ib/iris-interop-dev/releases>.

## What to expect

- An acknowledgement within 5 business days.
- An assessment, shared with you, of whether and how the report is confirmed.
- A fix on a best-effort basis. This fork has no fixed timetable for fixes.
- Coordinated disclosure: please do not publish details until a fix is released or we have agreed a
  date together. Credit in the advisory if you want it.

## How you hear about a fix

A security fix is named as one in the release notes and is published as a GitHub security advisory
on this repository. To be told, watch the repository's releases and security advisories.

## Verifying a release

Every release publishes `SHA256SUMS` over its binaries and its CycloneDX SBOM
(`iris-interop-dev-<version>.cdx.json`, every locked Rust dependency). Check a download against it
before installing:

```bash
sha256sum --check --ignore-missing SHA256SUMS     # Linux
shasum -a 256 --check --ignore-missing SHA256SUMS # macOS
```
