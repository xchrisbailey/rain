# 0003: Authoritative Server, Thin Clients, and Tailscale Pairing

Rain uses an authoritative `rain-server` paired with thin `rain-client` consumers over HTTP REST, WebSocket events, Streamable HTTP MCP, and Tailscale QR device pairing.

## Context

Multiple clients (macOS app, CLI, MCP agents, another Mac, and future iPhone) need concurrent read/write access to one vault without building a fragile CRDT or cloud sync engine. Single-Mac local launch still needs to feel zero-setup and instant.

## Decision

- `rain-server` is the single authoritative writer for a vault: it holds `.rain/vault.lock`, runs atomic writes (`tmp` + `sync_all` + `rename`), updates `.rain/index.db`, watches external edits via macOS FSEvents, and fans out live `VaultEvent` messages over WebSocket `/v1/events`.
- Every page carries a monotonic `base_rev` (`PageRevision`). Stale writes return `409 Conflict` with the latest revision and page rather than silently clobbering either side.
- `rain-app` defaults to local mode: it connects to an already-running local `rain serve` or embeds `RainServer` in-process on `127.0.0.1`.
- Local loopback auth uses `.rain/local.token` (`0600`). Remote devices over Tailscale pair using a single-use 128-bit pairing code (120 s TTL) encoded as `rain://pair?url=http://<host>:<port>&code=<code>`. Claimed tokens are stored only as SHA-256 hashes in `.rain/devices.json`, compared in constant time, and revocable immediately.
- `rain-server` exposes a Streamable HTTP `/mcp` endpoint; `rain-cli` exposes `rain mcp` (stdio bridge) and `--json` commands so AI agents can read and write whether `Rain.app` is open or closed.

## Consequences

- No CRDT or third-party cloud sync layer is needed in v1.
- Concurrent edits from humans, AI agents, remote devices, and external editors are handled safely and visibly.
- Future iOS apps can reuse `rain-client` directly over Tailscale.
