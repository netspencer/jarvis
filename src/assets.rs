use axum::body::Body;
use axum::extract::Path;
use axum::http::{header, HeaderValue, Response, StatusCode};
use axum::response::IntoResponse;
use rust_embed::Embed;

#[derive(Embed)]
#[folder = "web/dist"]
struct WebAssets;

pub async fn serve_index() -> impl IntoResponse {
    serve_asset_path("index.html")
}

pub async fn serve_static_asset(Path(path): Path<String>) -> impl IntoResponse {
    let trimmed = path.trim_start_matches('/');
    let full = format!("assets/{trimmed}");
    serve_asset_path(&full)
}

fn serve_asset_path(path: &str) -> Response<Body> {
    match WebAssets::get(path) {
        Some(content) => {
            let mime = mime_guess::from_path(path).first_or_octet_stream();
            let mut builder = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, mime.as_ref());
            if path == "index.html" || path.starts_with("assets/jarvis-tv.") {
                builder =
                    builder.header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            } else {
                builder = builder.header(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=31536000, immutable"),
                );
            }
            builder
                .body(Body::from(content.data.into_owned()))
                .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
