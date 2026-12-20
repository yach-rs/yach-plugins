# opencode-magic-context

Single-binary Yach plugin. Talks the plugin protocol over stdio and the private Magic Context RPC over loopback HTTP + authenticated WebSocket. No AFT shipped.

## ID model

- **Chat ID** — Yach-assigned `session` from `attachSession`; opaque to this crate. Wire field `session`, Rust field `session`.
- **Native ID** — `acpSessionId` from `attachSession` (wire field), `acp_session_id` (Rust field); optional until Yach has it. A chat can lack a native ID entirely.
- Service calls that target a specific session use the native ID; health checks and capability probes do not.
- One native ID may back many chats; one chat binds exactly one native ID when available.

## Owner gate (`recognition.rs`)

`Recognizer::observe(Evidence::Fresh { server, .. })` recognises ownership only when:

- the server has a successful handshake (`handshaken` set),
- the server is not marked incompatible,
- no plugin acting work is in flight for this native on this endpoint (`work` map for this endpoint).
- there is no existing owner, or the existing owner is the same server.

Every server that answers `owner: true` to the `session-owner` RPC becomes a candidate and shares a single notification sink across all chats on that native ID. Once an owner-query cycle completes without transport/auth failures:
- If exactly one candidate exists and its sink is handshaken and compatible, `Hub::reconcile_candidates` recognises it immediately (`Evidence::Unambiguous`).
- If multiple candidates exist, `Hub::reconcile_candidates` reads `sidebar-snapshot` from each handshaken compatible candidate so the sidebar renders immediately from the shared `context.db`; if every candidate answers cleanly and **exactly one** reports live in-process `tailHygiene`, that server is recognised as the acting owner (`Evidence::Unambiguous`).
- Otherwise acting commands stay gated until `Fresh` evidence arrives from a compatible, handshaken, current-epoch sink with no plugin acting work in flight on that endpoint for that native.

Conflict occurs when independent `Fresh` evidence arrives from a different endpoint while an owner is already recognised; the current owner and the new server are both added to `conflict` and the recognizer waits until every conflicting participant has been removed (via `ServerLost` removal of every conflicting participant from the conflict set, or discard of the native state entirely) before recognising a new one. `Incompatible` or `HandshakeFailed` on the current owner produces `Decision::Lost`; loss can also arise from health failures, discovery removing the server, or definitive owner-query answers.

## Stream, dispatch and publisher invariants

- The handler runs in a single event loop and writes to the loop-provided output; background threads do not write to stdout.
- `StreamId` carries an `epoch`; `Hub::current_stream` drops events from superseded sinks. `sink::spawn_sink` takes the epoch at call time.
- `Publisher` is change-aware: it only emits `space`/`commands`/`claims` lines when the contribution differs from the last sent value for that session. `forget` resets the cache.
- The publisher supports a per-session hold window (`HOLD_WINDOW = 60s`): publishes during the hold are queued as `pending` and released as a single flush when `end_hold` is called or the window expires. One picker is tracked per session; reopening the same command for the same session replaces the picker without a separate instance ID, so a delayed choice for a previous opening is not distinguishable when generation, native and endpoint still match.
- Only `sidebar-snapshot` and acting command dispatch carry tickets; discovery, owner queries and probes do not.

## Snapshot single-flight

Snapshots are single-flight per native ID only, keyed in `Hub::snapshots`. A new request during an in-flight one sets `follow_up = true` and schedules one retry after the current completion; completions from an obsolete job ID are ignored. Snapshots for different natives run in parallel. Discovery applies only cycles newer than `last_applied_discovery`, not unconditional last-arrival.

## Transport-failure snapshot preservation

Only a transport `Unavailable` answer silently preserves prior snapshot rows (and any existing error, if any) on a snapshot read that already has a cached snapshot; other failures set an error.
