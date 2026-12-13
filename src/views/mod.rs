use axum::{
    extract::State,
    http::{self, Request, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::get,
    Extension, Router,
};
use axum_prometheus::PrometheusMetricLayer;
use sqlx::PgPool;
use std::time::Duration;
use subtle::ConstantTimeEq;

use tower_http::catch_panic::CatchPanicLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::{self, TraceLayer};
use tracing::Level;

use crate::{config::CONFIG, db::get_postgres_pool};

pub mod donate_notifications;
pub mod languages;
pub mod pagination;
pub mod users;

pub type Database = Extension<PgPool>;

async fn auth(
    State(api_key): State<&'static str>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    let auth_header = req
        .headers()
        .get(http::header::AUTHORIZATION)
        .and_then(|header| header.to_str().ok());

    let auth_header = if let Some(auth_header) = auth_header {
        auth_header
    } else {
        return Err(StatusCode::UNAUTHORIZED);
    };

    let provided_key = auth_header
        .strip_prefix("Bearer ")
        .unwrap_or(auth_header)
        .as_bytes();
    let expected_key = api_key.as_bytes();

    if provided_key.len() != expected_key.len() || provided_key.ct_eq(expected_key).unwrap_u8() != 1
    {
        return Err(StatusCode::UNAUTHORIZED);
    }

    Ok(next.run(req).await)
}

async fn health_check() -> StatusCode {
    StatusCode::OK
}

async fn ready_check(db: Database) -> StatusCode {
    let check = tokio::time::timeout(
        Duration::from_secs(2),
        sqlx::query("SELECT 1").execute(&db.0),
    )
    .await;

    match check {
        Ok(Ok(_)) => StatusCode::OK,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

pub async fn get_router() -> Router {
    build_router(get_postgres_pool().await, &CONFIG.api_key)
}

fn build_router(client: PgPool, api_key: &'static str) -> Router {
    let ready_client = client.clone();

    let (prometheus_layer, metric_handle) = PrometheusMetricLayer::pair();

    let app_router = Router::new()
        .nest("/users/", users::get_router())
        .nest("/languages/", languages::get_router())
        .nest("/donate_notifications/", donate_notifications::get_router())
        .layer(middleware::from_fn_with_state(api_key, auth))
        .layer(Extension(client))
        .layer(prometheus_layer);

    let metric_router = Router::new()
        .route("/metrics", get(|| async move { metric_handle.render() }))
        .layer(middleware::from_fn_with_state(api_key, auth));

    let health_router = Router::new()
        .route("/health", get(health_check))
        .route("/ready", get(ready_check))
        .layer(Extension(ready_client));

    // Health/readiness probes are intentionally not traced (log noise).
    let traced_router = Router::new()
        .merge(app_router)
        .merge(metric_router)
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(5),
        ))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(trace::DefaultMakeSpan::new().level(Level::INFO))
                .on_response(trace::DefaultOnResponse::new().level(Level::INFO)),
        );

    Router::new()
        .merge(traced_router)
        .merge(health_router)
        .layer(CatchPanicLayer::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use sqlx::postgres::PgPoolOptions;
    use tower::ServiceExt;

    #[tokio::test]
    async fn metrics_exports_http_request_counter() {
        // This is the only test that builds the router and installs the recorder.
        let pool = PgPoolOptions::new()
            .connect_lazy("postgres://test:test@localhost:1/test")
            .unwrap();
        let app = build_router(pool, "test-key");
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/languages/en")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        // Auth rejects the instrumented request before any Postgres I/O.
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .header(http::header::AUTHORIZATION, "Bearer test-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
        let metrics = std::str::from_utf8(&body).unwrap();
        assert!(
            metrics
                .lines()
                .any(|line| line.starts_with("axum_http_requests_total{")
                    && line.contains("endpoint=\"/languages/{code}\"")
                    && line.contains("method=\"GET\"")
                    && line.contains("status=\"401\"")
                    && line.ends_with("} 1")),
            "missing HTTP request counter in:\n{metrics}"
        );
    }
}
