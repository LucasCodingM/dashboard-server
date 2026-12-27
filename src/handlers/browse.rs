use axum::{
    extract::Query,
    http::{StatusCode, HeaderMap},
    response::{IntoResponse, Html},
};
use serde::Deserialize;
use std::path::Path;

use crate::auth::check_auth;

#[derive(Deserialize)]
pub struct BrowseQuery {
    path: Option<String>,
}

pub async fn browse_handler(headers: HeaderMap, Query(q): Query<BrowseQuery>) -> impl IntoResponse {
    if !check_auth(&headers) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    let root = std::env::var("BROWSE_ROOT").unwrap_or_else(|_| "/stockage".to_string());
    let root = root.trim_end_matches('/');

    let raw_path = q.path.unwrap_or_else(|| root.to_string());
    let path = Path::new(&raw_path);

    let canonical = match path.canonicalize() {
        Ok(p) => p,
        Err(_) => return Html(r##"<div class="error">Chemin invalide ou inaccessible.</div>"##.to_string()).into_response(),
    };

    if !canonical.starts_with(root) {
        return Html(format!(
            r##"<div class="error">Accès refusé : hors de {}.</div>"##,
            root
        )).into_response();
    }

    let path_str = canonical.to_string_lossy().to_string();

    let mut dirs: Vec<String> = match std::fs::read_dir(&canonical) {
        Ok(rd) => rd
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| !name.starts_with('.'))
            .collect(),
        Err(_) => return Html(r##"<div class="error">Permission refusée.</div>"##.to_string()).into_response(),
    };
    dirs.sort();

    let parent = canonical.parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| root.to_string());

    let mut html = format!(
        r##"<div data-current-path="{}" hidden></div>"##,
        esc(&path_str)
    );

    if path_str != root {
        html.push_str(&format!(
            r##"<div class="fb-item" hx-get="/browse?path={}" hx-target="#browser-content" hx-swap="innerHTML">&uarr;&nbsp;..</div>"##,
            esc(&parent)
        ));
    }

    if dirs.is_empty() {
        html.push_str(r##"<div class="muted">Aucun sous-dossier</div>"##);
    }

    for dir in &dirs {
        let full_path = format!("{}/{}", path_str.trim_end_matches('/'), dir);
        html.push_str(&format!(
            r##"<div class="fb-item" hx-get="/browse?path={}" hx-target="#browser-content" hx-swap="innerHTML">&#128193;&nbsp;{}</div>"##,
            esc(&full_path), esc(dir)
        ));
    }

    Html(html).into_response()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}
