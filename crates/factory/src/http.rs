use crate::metrics::FactoryMetrics;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use axum::{Json, Router};
use factory_adapters::SqliteLedger;
use factory_core::{SelfTestReport, WorkId};
use factory_stations::LineEvent;
use factory_traits::Redactor;
use futures_util::stream::Stream;
use serde::Serialize;
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::broadcast;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

#[derive(Clone)]
pub struct ApiState {
    pub ledger: SqliteLedger,
    pub metrics: FactoryMetrics,
    pub redactor: Arc<dyn Redactor>,
    pub selftest: SelfTestReport,
    pub max_runs_per_day: u32,
    pub events_tx: broadcast::Sender<LineEvent>,
}

#[derive(Serialize)]
struct RedactedWorkItemView {
    id: String,
    repo: String,
    stage: String,
    data_class: String,
    goal: String,
    updated_at: String,
}

#[derive(Serialize)]
struct HealthView {
    status: &'static str,
    sandbox_selftest_ok: bool,
    runs_last_24h: u32,
    max_runs_per_day: u32,
    checks: Vec<factory_core::SelfTestCheck>,
}

/// Strictly READ-ONLY HTTP router per SPEC.md L521.
/// Approvals and mutations happen ONLY via GitHub or local CLI commands over SQLite/local IPC.
pub fn build_readonly_router(state: ApiState) -> Router {
    Router::new()
        .route("/metrics", get(get_metrics))
        .route("/api/v1/health", get(get_health))
        .route("/api/v1/items", get(get_items))
        .route("/api/v1/items/{id}", get(get_item))
        .route("/api/v1/inbox", get(get_inbox))
        .route("/api/v1/events", get(get_events))
        .with_state(state)
}

async fn get_metrics(State(state): State<ApiState>) -> String {
    state.metrics.render_prometheus()
}

async fn get_health(State(state): State<ApiState>) -> Json<HealthView> {
    let runs_24h = state.ledger.runs_last_24h().await.unwrap_or(0);
    Json(HealthView {
        status: if state.selftest.all_passed {
            "ok"
        } else {
            "degraded"
        },
        sandbox_selftest_ok: state.selftest.all_passed,
        runs_last_24h: runs_24h,
        max_runs_per_day: state.max_runs_per_day,
        checks: state.selftest.checks.clone(),
    })
}

async fn get_items(
    State(state): State<ApiState>,
) -> Result<Json<Vec<RedactedWorkItemView>>, StatusCode> {
    let items = state
        .ledger
        .list_work_items(100)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let views = items
        .into_iter()
        .map(|rec| RedactedWorkItemView {
            id: rec.item.id.0,
            repo: rec.item.target_repo.full_name(),
            stage: rec.stage.as_label().to_owned(),
            data_class: format!("{:?}", rec.item.data_class),
            goal: state.redactor.redact(&rec.item.goal).redacted,
            updated_at: rec.updated_at.to_rfc3339(),
        })
        .collect();
    Ok(Json(views))
}

async fn get_item(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<RedactedWorkItemView>, StatusCode> {
    let rec = state
        .ledger
        .get_work_item(&WorkId::new(id))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    Ok(Json(RedactedWorkItemView {
        id: rec.item.id.0,
        repo: rec.item.target_repo.full_name(),
        stage: rec.stage.as_label().to_owned(),
        data_class: format!("{:?}", rec.item.data_class),
        goal: state.redactor.redact(&rec.item.goal).redacted,
        updated_at: rec.updated_at.to_rfc3339(),
    }))
}

async fn get_inbox(
    State(state): State<ApiState>,
) -> Result<Json<Vec<factory_core::OperatorInboxItem>>, StatusCode> {
    let mut items = state
        .ledger
        .list_inbox()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    for item in &mut items {
        item.summary = state.redactor.redact(&item.summary).redacted;
    }
    Ok(Json(items))
}

async fn get_events(
    State(state): State<ApiState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.events_tx.subscribe();
    let redactor = Arc::clone(&state.redactor);
    let stream = BroadcastStream::new(rx).filter_map(move |msg| {
        let mut ev = msg.ok()?;
        ev.message = redactor.redact(&ev.message).redacted;
        let json = serde_json::to_string(&ev).ok()?;
        Some(Ok(Event::default().event("line").data(json)))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use factory_policy::DeterministicRedactor;
    use tower::ServiceExt;

    #[tokio::test]
    async fn inv_0050_readonly_http_api_serves_health_metrics_and_rejects_mutations() {
        let ledger = SqliteLedger::connect_in_memory().await.unwrap();
        let metrics = FactoryMetrics::new();
        let (events_tx, _) = broadcast::channel(16);
        let state = ApiState {
            ledger,
            metrics,
            redactor: Arc::new(DeterministicRedactor::new()),
            selftest: SelfTestReport {
                all_passed: true,
                checks: vec![],
            },
            max_runs_per_day: 50,
            events_tx,
        };

        let app = build_readonly_router(state);

        // 1. GET /api/v1/health -> 200 OK
        let resp1 = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp1.status(), StatusCode::OK);
        let body1 = to_bytes(resp1.into_body(), 64 * 1024).await.unwrap();
        let body1_str = String::from_utf8_lossy(&body1);
        assert!(body1_str.contains("\"status\":\"ok\""), "body: {body1_str}");

        // 2. GET /metrics -> 200 OK with Prometheus exposition
        let resp2 = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp2.status(), StatusCode::OK);
        let body2 = to_bytes(resp2.into_body(), 64 * 1024).await.unwrap();
        let body2_str = String::from_utf8_lossy(&body2);
        assert!(
            body2_str.contains("factory_keepawake_held"),
            "metrics: {body2_str}"
        );

        // 3. POST /api/v1/items -> 405 Method Not Allowed (strictly read-only!)
        let resp3 = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/items")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp3.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
}
