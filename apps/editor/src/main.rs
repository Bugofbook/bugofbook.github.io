mod workspace;

use axum::{
    Json, Router,
    extract::Request as HttpRequest,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::Html,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use workspace::Editor;

#[derive(Clone)]
struct Shared {
    editor: Arc<Mutex<Editor>>,
    token: String,
}

async fn local_requests(request: HttpRequest, next: Next) -> Response {
    let host = request
        .headers()
        .get("host")
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default();
    if !(host.starts_with("127.0.0.1:") || host.starts_with("localhost:")) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert("x-content-type-options", "nosniff".parse().unwrap());
    response
        .headers_mut()
        .insert("x-frame-options", "DENY".parse().unwrap());
    response
}

async fn index(State(state): State<Shared>) -> Html<String> {
    let token = state.token.clone();
    Html(include_str!("../ui/index.html").replace("__TOKEN__", &token))
}

async fn api(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(request): Json<workspace::Request>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let token = state.token.clone();
    if headers.get("x-editor-token").and_then(|v| v.to_str().ok()) != Some(&token) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({"error":"請從本機編輯器頁面操作"})),
        ));
    }
    tokio::task::spawn_blocking(move || state.editor.lock().unwrap().execute(request))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":e.to_string()})),
            )
        })?
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":format!("{e:#}")})),
            )
        })
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let option = |name: &str| {
        args.windows(2)
            .find(|pair| pair[0] == name)
            .map(|pair| pair[1].clone())
    };
    let repo = PathBuf::from(option("--repo").unwrap_or_else(|| ".".into())).canonicalize()?;
    let data = PathBuf::from(
        option("--data")
            .unwrap_or_else(|| repo.join(".editor-data").to_string_lossy().into_owned()),
    );
    let port: u16 = option("--port").unwrap_or_else(|| "4310".into()).parse()?;
    let editor = Editor::open(repo, data)?;
    let state = Shared {
        token: editor.token.clone(),
        editor: Arc::new(Mutex::new(editor)),
    };
    let app = Router::new()
        .route("/", get(index))
        .route("/api", post(api))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .layer(middleware::from_fn(local_requests))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("文章編輯器 http://127.0.0.1:{port}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    state.editor.lock().unwrap().stop_preview()?;
    Ok(())
}
