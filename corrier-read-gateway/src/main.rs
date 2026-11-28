//! Corrièr read gateway: registers as a Matrix Application Service. Synapse
//! pushes room events here as HTTP transactions -- replaces
//! `run_matrix_client_loop`'s `/sync` long-poll entirely. Stateless: the
//! routing decision (room_id -> subject list) is a pure function of Farga
//! lookup results, so any replica can handle any transaction with no
//! sticky-routing requirement (spec's Statelessness section).

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{post, put},
    Json, Router,
};
use corrier_core::{add_routes, publish_inbound, remove_route, resolve_routes, Adapter, RouteEntry};
use corrier_matrix::inbound::parse_transaction_events;
use corrier_matrix::provisioning::{decide, parse_member_events, AllowList, Decision};
use corrier_matrix::registration::VIRTUAL_USER_PREFIX;
use corrier_matrix::MatrixAdapter;
use std::sync::Arc;

struct GatewayState {
    hs_token: String,
    farga_url: String,
    nervi: nervi_core::NerviClient,
    adapter: MatrixAdapter,
    /// Who may auto-provision an agent by inviting its virtual user. Empty = nobody.
    allowed_inviters: AllowList,
    /// Components that may be auto-provisioned (same list as the write gateway's).
    components: Vec<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt::init();

    let hs_token = std::env::var("CORRIER_HS_TOKEN")
        .map_err(|_| anyhow::anyhow!("CORRIER_HS_TOKEN not set"))?;
    let farga_url = std::env::var("FARGA_URL")
        .unwrap_or_else(|_| "http://farga.occitan-system.svc.cluster.local:7500".into());
    let nats_url = std::env::var("NATS_URL")
        .unwrap_or_else(|_| "nats://nervi-nats.occitan-system.svc.cluster.local:4222".into());
    let homeserver = std::env::var("MATRIX_HOMESERVER")
        .unwrap_or_else(|_| "http://synapse.occitan-system.svc.cluster.local:8008".into());
    let as_token = std::env::var("CORRIER_AS_TOKEN")
        .map_err(|_| anyhow::anyhow!("CORRIER_AS_TOKEN not set"))?;
    let kroki_url = std::env::var("KROKI_URL")
        .unwrap_or_else(|_| "http://kroki.occitan-system.svc.cluster.local:8000".into());

    let nervi = nervi_core::NerviClient::connect(&nats_url).await?;
    let adapter = MatrixAdapter { homeserver, as_token, kroki_url };

    let allowed_inviters = AllowList::parse(&std::env::var("CORRIER_ALLOWED_INVITERS").unwrap_or_default());
    let components: Vec<String> = std::env::var("CORRIER_COMPONENTS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if allowed_inviters == AllowList::default() || components.is_empty() {
        tracing::info!("auto-provisioning disabled: set CORRIER_ALLOWED_INVITERS and CORRIER_COMPONENTS to enable");
    }

    let state = Arc::new(GatewayState { hs_token, farga_url, nervi, adapter, allowed_inviters, components });

    let app = Router::new()
        .route("/_matrix/app/v1/transactions/:txn_id", put(handle_transaction))
        .route("/provision", post(handle_provision))
        .route("/health", axum::routing::get(|| async { "ok" }))
        .with_state(state);

    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let addr = format!("0.0.0.0:{}", port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!("corrier-read-gateway listening on {}", addr);
    axum::serve(listener, app).await?;
    Ok(())
}

#[derive(serde::Deserialize)]
struct ProvisionRequest {
    room_id: String,
    components: Vec<String>,
}

/// Add one or more components to a room's routing: joins each component's
/// virtual user into the room (so the AS actually starts receiving events
/// for it -- Synapse only pushes transactions for rooms an AS-namespaced
/// user is a member of) and merges the resulting routes into the room's list in Farga (existing
/// components are kept).
/// Replaces bootstrap_matrix.rs's invite+join job (Task 9), generalized from
/// "9 static rooms set up once" to "any room, any component, at any time" --
/// this is the mechanism that resolves the read gateway's own bootstrapping
/// requirement: it cannot receive events from a room until something has
/// called this at least once for it.
async fn handle_provision(
    State(state): State<Arc<GatewayState>>,
    Json(req): Json<ProvisionRequest>,
) -> StatusCode {
    match provision(&state, &req.room_id, &req.components).await {
        Ok(()) => StatusCode::OK,
        Err(e) => {
            tracing::warn!("provision: {} failed: {}", req.room_id, e);
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

/// Join each component's virtual user into `room_id`, then merge its route into Farga.
/// Shared by `/provision` and invite-driven auto-provisioning. Idempotent.
async fn provision(state: &GatewayState, room_id: &str, components: &[String]) -> anyhow::Result<()> {
    for component in components {
        state.adapter.join_conversation(component, room_id).await?;
    }
    let routes: Vec<RouteEntry> = components
        .iter()
        .map(|c| RouteEntry { component: c.clone(), inbound_subject: corrier_core::inbound_subject(c, room_id) })
        .collect();
    add_routes(&state.farga_url, room_id, &routes).await
}

/// Act on invite/leave/ban events for agent virtual users. Returns `Err` if any action failed,
/// so the caller can answer non-2xx and let Synapse retry the transaction. Logs one audit line
/// per decision.
async fn handle_member_events(state: &GatewayState, body: &serde_json::Value) -> Result<(), ()> {
    let mut failed = false;
    for ev in parse_member_events(body) {
        match decide(&ev, &state.allowed_inviters, &state.components) {
            Decision::Provision { component, room_id } => {
                match provision(state, &room_id, std::slice::from_ref(&component)).await {
                    Ok(()) => tracing::info!(
                        "audit: provisioned {} into {} (invited by {})", component, room_id, ev.sender
                    ),
                    Err(e) => {
                        tracing::warn!("audit: provision of {} into {} FAILED: {}", component, room_id, e);
                        failed = true;
                    }
                }
            }
            Decision::Deprovision { component, room_id } => {
                match remove_route(&state.farga_url, &room_id, &component).await {
                    Ok(()) => tracing::info!(
                        "audit: removed route {} from {} ({} by {})", component, room_id, ev.membership, ev.sender
                    ),
                    Err(e) => {
                        tracing::warn!("audit: route removal of {} from {} FAILED: {}", component, room_id, e);
                        failed = true;
                    }
                }
            }
            Decision::Ignore { reason } => {
                // Only worth an audit line when it concerns an agent virtual user.
                if corrier_matrix::provisioning::component_of_virtual_user(&ev.state_key).is_some() {
                    tracing::info!(
                        "audit: ignored {} of {} in {} by {}: {}",
                        ev.membership, ev.state_key, ev.room_id, ev.sender, reason
                    );
                }
            }
        }
    }
    if failed { Err(()) } else { Ok(()) }
}

fn verify_hs_token(headers: &HeaderMap, configured: &str) -> bool {
    headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim_start_matches("Bearer ").trim())
        == Some(configured)
}

async fn handle_transaction(
    State(state): State<Arc<GatewayState>>,
    Path(_txn_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> (StatusCode, Json<serde_json::Value>) {
    if !verify_hs_token(&headers, &state.hs_token) {
        tracing::warn!("corrier-read-gateway: transaction with invalid hs_token rejected");
        return (StatusCode::FORBIDDEN, Json(serde_json::json!({})));
    }

    // Membership changes first: if provisioning fails we answer 500 *before* publishing any
    // message, so Synapse's retry of the whole transaction cannot duplicate messages.
    if handle_member_events(&state, &body).await.is_err() {
        return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({})));
    }

    let messages = parse_transaction_events(&body, VIRTUAL_USER_PREFIX);
    for msg in messages {
        let routes = match resolve_routes(&state.farga_url, &msg.conversation_id).await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("routing lookup failed for {}: {} (message dropped)", msg.conversation_id, e);
                continue;
            }
        };
        if routes.is_empty() {
            tracing::debug!("no routes for room {} -- no agent listening here", msg.conversation_id);
            continue;
        }
        for route in routes {
            if let Err(e) = publish_inbound(&state.nervi, &route.component, &msg).await {
                tracing::warn!("publish_inbound to {} failed: {}", route.component, e);
            }
        }
    }

    // Synapse requires a 200 with an empty JSON object to consider the
    // transaction delivered; anything else is retried.
    (StatusCode::OK, Json(serde_json::json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn verify_hs_token_accepts_matching_bearer() {
        let mut headers = HeaderMap::new();
        headers.insert("Authorization", HeaderValue::from_static("Bearer correct-token"));
        assert!(verify_hs_token(&headers, "correct-token"));
    }

    #[test]
    fn verify_hs_token_rejects_wrong_token() {
        let mut headers = HeaderMap::new();
        headers.insert("Authorization", HeaderValue::from_static("Bearer wrong-token"));
        assert!(!verify_hs_token(&headers, "correct-token"));
    }

    #[test]
    fn verify_hs_token_rejects_missing_header() {
        let headers = HeaderMap::new();
        assert!(!verify_hs_token(&headers, "correct-token"));
    }
}
