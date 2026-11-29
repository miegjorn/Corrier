# Corrièr — protocol gateway for the Occitan stack

**Corrièr** (Occitan: *courier/postman*) is the gateway between human messaging
platforms and Nervi, the Occitan stack's agent substrate. It is the only component
in the stack allowed to hold a chat-platform credential. No agent process — Guilhem
or any component agent — ever logs into Matrix, Slack, or any other backend
directly; each agent's only communication substrate is Nervi.

Design: [`Occitan/docs/superpowers/specs/2026-07-04-corrier-matrix-nervi-gateway-design.md`](https://github.com/miegjorn/Occitan/blob/main/docs/superpowers/specs/2026-07-04-corrier-matrix-nervi-gateway-design.md).

## Shape

Two stateless gateways, not one bridge:

- **Read gateway** — receives inbound events from a protocol adapter (Matrix first,
  via an Application Service), resolves room→subject routing against Farga, and
  publishes to Nervi. No LLM calls, no session state, no direct agent invocation.
- **Write gateway** — subscribes to Nervi outbound chat subjects, renders and
  delivers the reply back through the originating protocol adapter.

Protocol-specific logic lives entirely inside an adapter implementing a shared
core contract (canonical message in, canonical reply out, plus per-adapter identity
provisioning). Matrix is the first adapter; Slack, WhatsApp, MS Teams, and IRC are
intended to follow the same contract.

Neither gateway holds a per-room map, a child process, or a model credential.
Continuity lives in Farga, not in this repo.

## Status

Design approved 2026-07-04. Plan Tasks 1-8 (the Corrièr side) are implemented;
the cluster rollout is not done yet.

**Built**

| Crate | What it does |
|---|---|
| `corrier-core` | Canonical `ChatMessage`/`ChatReply`, the `Adapter` trait, Farga routing client (`resolve_routes`/`put_routes`), per-room Nervi subjects (`publish_inbound`/`consume_outbound`, ...), agent-to-agent subjects (`PerceivedMessage`, dispatch/lifecycle/tick). |
| `corrier-matrix` | Matrix adapter: AS registration YAML, virtual-user provisioning, inbound transaction parsing, reply rendering (markdown, mermaid via Kroki). |
| `corrier-read-gateway` | Axum service: `PUT /_matrix/app/v1/transactions/:txn_id` (checks `hs_token`), route lookup in Farga, publish to Nervi; `POST /provision` joins components into a room and writes its routes; `GET /health`. |
| `corrier-write-gateway` | Drains the outbound Nervi subject of each configured component and posts the rendered reply to Matrix. |

A Helm chart lives in `deploy/charts/corrier`. CI (`.github/workflows/build.yml`)
runs `cargo test --workspace` and pushes `ghcr.io/miegjorn/corrier:read-gateway-sha-<sha>`
and `write-gateway-sha-<sha>` on every push to `main`.

**Not done**

- No ArgoCD app deploys the chart yet, and CI does not bump an image tag.
  Charradissa is still the live Matrix path.
- Only Matrix exists as an adapter; Slack, WhatsApp, Teams and IRC are not started.
- End-to-end live verification (plan Task 12) has not been run.

## Configuration

Read gateway: `CORRIER_HS_TOKEN`, `CORRIER_AS_TOKEN`, `FARGA_URL`, `NATS_URL`,
`MATRIX_HOMESERVER`, `KROKI_URL`, `PORT` (default 8080).
Optional on the read gateway: `FARGA_AUTH_TOKEN` (bearer for Farga), and for auto-provisioning on invite
`CORRIER_ALLOWED_INVITERS` (comma-separated MXIDs or `@*:server`; empty = disabled) with `CORRIER_COMPONENTS`
(the components that may be provisioned).
Write gateway: `CORRIER_COMPONENTS` (comma-separated), `CORRIER_AS_TOKEN`,
`MATRIX_HOMESERVER`, `KROKI_URL`, `NATS_URL`.

Build note: `corrier-core` and the gateways use a Cargo path dependency on
`../../nervi/nervi-core`, so `nervi` must be cloned next to this repo.
