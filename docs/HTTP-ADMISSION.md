# HTTP admission

The main HTTP listener runs at most **32 handler threads** at once
(`MAX_HANDLERS` in `src/server/socket.rs`), including long-lived routes. This is
a transport bound, separate from model slots and agent scheduling. Live-update
streams have their own limit of **16**, so streams alone never use more than half
the handlers.

Admission happens before a thread is created; there is no request queue. At
capacity the listener makes one nonblocking write of a `503` with
`Retry-After: 1` and closes the socket. A peer that is not reading, a partial
write or a socket error can prevent the full response from arriving: the
guarantee is bounded rejection, not error delivery. Clients should back off on a
`503` or a closed connection, and must not automatically replay mutations whose
outcome is unknown.

Admitted requests have:

- a 10-second overall deadline for reading the header and body;
- 3-second limits on each individual read and write;
- a 64 KiB header limit;
- per-route body limits: 512 KiB for `/save`, `/dna/save` and
  `/knowledge/save`; 256 KiB for `/dms`, `/mcp` and DM messages; 32 KiB
  otherwise. Legacy paths (`/lenses/save`, `/chats`, `/chat/ID/messages`) get
  their new name's limit before being answered with a 308 redirect.

Reads check for shutdown between chunks, so a client trickling bytes cannot delay
cancellation. Live updates send a heartbeat every 15 seconds and stop on
shutdown. A finished handler frees its slot; a handler panic is reported when the
node shuts down.

The cap bounds HTTP handlers only, not total memory or every thread. Port relays,
preview transports, service supervision and application state cost resources
separately. Filling all 32 slots also rejects health checks and MCP requests;
there is no priority lane. The limit lives entirely in the HTTP adapter and adds
no persisted state.

Tests: `src/server/socket/tests.rs` covers the socket behaviour.
`tests/graceful_shutdown/http_admission.rs` runs an isolated process with live
streams and slow requests, overload, recovery, cancellation while bytes are still
arriving, a clean state save and no model work. Measurements are in
[performance](PERFORMANCE.md#web-http-and-chat-delivery).

## Clients of a remote server

The server stays loopback-only. Clients (`control tui`, `control mcp --chat`,
`control package`, `control accounts`, the Discord bridge) find it through one
resolver, `control_client::ServerAddress`: `--server` (TUI), then
`CONTROL_SERVER`, then the file `server-address` in the personal configuration
directory, then the local server's own address (`CONTROL_ADDR`, default
`127.0.0.1:8080`). The value is an origin only. Plain `http` is accepted for
loopback addresses only; any other host must be `https`. The operator client
follows no redirect, refuses plain HTTP for an `https` address and always
verifies certificates (`crates/client/src/tests.rs`). The operator credential
is still the `operator-session` file; on another machine point
`CONTROL_OPERATOR_FILE` at a private copy.

Open question, not changed: `admit` in `src/server/routes.rs` answers 403
unless `Host` is `127.0.0.1`, `localhost` or `[::1]` (optionally with a port)
and any `Origin` equals `http://` plus that `Host`. A TLS proxy in front of the
server therefore has to send `Host: 127.0.0.1:8080` and, for the form posts
(port decisions, folder approval, knowledge review, account clearing), either
drop `Origin` or rewrite it to `http://127.0.0.1:8080`. Rewriting `Origin`
removes the server's cross-site check for browsers that reach the proxy, so the
safer server change is an operator-configured public origin (for example
`https://desktop.example.ts.net`) accepted as an extra `Host`/`Origin` pair,
with the operator cookie then marked `Secure`. Live updates (`/events`) are
read over a raw loopback socket so they can be cancelled, and refuse an `https`
address; the TUI and the Discord bridge need a cancellable TLS event stream
before they work remotely.
