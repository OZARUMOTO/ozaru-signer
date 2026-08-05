use axum::{response::Html, response::IntoResponse, routing::get, Router};

pub fn routes() -> Router {
    Router::new()
        .route("/", get(dashboard_page))
        .route("/api/providers", get(list_providers))
}

async fn dashboard_page() -> impl IntoResponse {
    Html(include_str!("../../web/dashboard.html"))
}

async fn list_providers() -> impl IntoResponse {
    // Providers are hardcoded in the dashboard JS
    axum::Json(serde_json::json!({
        "note": "Provider list is in the frontend. Visit / for the dashboard."
    }))
}
