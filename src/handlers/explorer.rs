//! Routes de l'explorateur de fichiers. Toutes exigent d'être connecté.

use std::convert::Infallible;
use std::path::PathBuf;
use std::process::Stdio;

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, Request},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio_stream::{StreamExt, wrappers::ReceiverStream};
use tokio_util::io::ReaderStream;
use tower_http::services::ServeFile;

use crate::auth::check_auth;
use crate::files::{self, FileError, PartialFile, Result, Space, refuse};

pub fn routes() -> Router {
    Router::new()
        .route("/list", get(list))
        .route("/search", get(search))
        .route("/usage", get(usage))
        .route("/raw", get(raw))
        .route("/zip", get(zip))
        .route("/text", get(read_text).post(write_text))
        .route("/create", post(create))
        .route("/rename", post(rename))
        .route("/transfer", post(transfer))
        .route("/upload", post(upload))
        .route("/trash", get(list_trash).post(trash))
        .route("/trash/restore", post(restore))
        .route("/trash/purge", post(purge))
        .route("/jobs", get(jobs))
        .route("/jobs/{id}/cancel", post(cancel_job))
        .route_layer(middleware::from_fn(require_auth))
}

async fn require_auth(headers: HeaderMap, request: Request, next: Next) -> Response {
    if !check_auth(&headers) {
        return (StatusCode::UNAUTHORIZED, "Connectez-vous pour accéder aux fichiers").into_response();
    }
    let mut response = next.run(request).await;
    response.headers_mut().entry(header::CACHE_CONTROL).or_insert(HeaderValue::from_static("no-store"));
    response
}

/// Les accès disque se font hors des fils d'exécution qui servent les requêtes.
async fn blocking<T: Send + 'static>(work: impl FnOnce(&Space) -> Result<T> + Send + 'static) -> Result<T> {
    match tokio::task::spawn_blocking(move || work(&Space::from_env()?)).await {
        Ok(result) => result,
        Err(e) => refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("Erreur interne : {e}")),
    }
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
    #[serde(default)]
    q: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    download: bool,
}

async fn list(Query(query): Query<PathQuery>) -> Result<impl IntoResponse> {
    blocking(move |space| files::list(space, &query.path)).await.map(Json)
}

/// Un résultat JSON par ligne, envoyé dès qu'il est trouvé.
async fn search(Query(query): Query<PathQuery>) -> Result<impl IntoResponse> {
    let PathQuery { path, q, hidden, .. } = query;
    let (space, directory) = blocking(move |space| Ok((space.clone(), space.directory(&path)?))).await?;
    let (sender, receiver) = tokio::sync::mpsc::channel::<std::result::Result<String, Infallible>>(64);
    tokio::task::spawn_blocking(move || {
        // Le canal se ferme quand le navigateur abandonne la recherche.
        files::search(&space, directory, &q, hidden, || sender.is_closed(), |entry| {
            if let Ok(line) = serde_json::to_string(&entry) {
                let _ = sender.blocking_send(Ok(line + "\n"));
            }
        });
    });
    let headers = [(header::CONTENT_TYPE, "application/x-ndjson")];
    Ok((headers, Body::from_stream(ReceiverStream::new(receiver))))
}

async fn usage(Query(query): Query<PathQuery>) -> Result<impl IntoResponse> {
    blocking(move |space| files::usage(space, &query.path)).await.map(Json)
}

async fn read_text(Query(query): Query<PathQuery>) -> Result<impl IntoResponse> {
    blocking(move |space| files::read_text(space, &query.path)).await.map(Json)
}

fn disposition(kind: &str, name: &str) -> HeaderValue {
    let name = utf8_percent_encode(name, NON_ALPHANUMERIC);
    HeaderValue::from_str(&format!("{kind}; filename*=UTF-8''{name}")).unwrap_or(HeaderValue::from_static("attachment"))
}

/// Sert un fichier, avec reprise (`Range`) pour avancer dans les vidéos.
async fn raw(Query(query): Query<PathQuery>, request: Request) -> Result<Response> {
    let path: PathBuf = blocking(move |space| space.resolve(&query.path)).await?;
    if !path.is_file() {
        return refuse(StatusCode::BAD_REQUEST, "Ce n'est pas un fichier");
    }
    let Ok(response) = ServeFile::new(&path).try_call(request).await.map_err(FileError::from) else {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, "Lecture impossible");
    };
    let mut response = response.map(Body::new);

    // Un fichier déposé ici ne doit pas pouvoir exécuter de script avec la session de l'administrateur :
    // seuls les médias s'affichent, le reste se télécharge.
    let mime = response.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let is_pdf = mime == "application/pdf";
    let is_media = ["image/", "video/", "audio/"].iter().any(|kind| mime.starts_with(kind));
    let inline = !query.download && (is_pdf || is_media);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_DISPOSITION, disposition(if inline { "inline" } else { "attachment" }, &name));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // Le lecteur PDF des navigateurs ne fonctionne pas dans un bac à sable.
    if !is_pdf {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox; default-src 'none'; img-src 'self'; media-src 'self'; style-src 'unsafe-inline'"),
        );
    }
    Ok(response)
}

/// `?path=/dossier&name=a&name=b` : archive ces éléments, envoyée au fil de sa création.
async fn zip(Query(query): Query<Vec<(String, String)>>) -> Result<Response> {
    let values = |key: &str| query.iter().filter(|(k, _)| k == key).map(|(_, v)| v.clone()).collect::<Vec<_>>();
    let path = values("path").pop().unwrap_or_default();
    let names = values("name");
    if names.is_empty() {
        return refuse(StatusCode::BAD_REQUEST, "Rien à télécharger");
    }
    let archive = match &names[..] {
        [one] => format!("{one}.zip"),
        _ => "fichiers.zip".to_string(),
    };
    let checked = names.clone();
    let directory = blocking(move |space| {
        let directory = space.directory(&path)?;
        for name in &checked {
            let item = space.resolve(&format!("{}/{name}", space.relative(&directory)))?;
            if name.contains('/') || !item.exists() {
                return refuse(StatusCode::BAD_REQUEST, "Nom invalide");
            }
        }
        Ok(directory)
    })
    .await?;

    // -0 : sans compression (photos et vidéos le sont déjà) ; -y : garde les liens sans les suivre ;
    // -nw : noms pris à la lettre, sans jokers.
    let mut child = tokio::process::Command::new("zip")
        .args(["-0", "-r", "-y", "-q", "-nw", "-"])
        .args(names.iter().map(|name| format!("./{name}")))
        .args(["-x", "*/.corbeille/*"])
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let Some(output) = child.stdout.take() else {
        return refuse(StatusCode::INTERNAL_SERVER_ERROR, "Archive impossible");
    };
    // `child` vit avec le flux : si le téléchargement est abandonné, zip est arrêté.
    let stream = ReaderStream::with_capacity(output, 64 * 1024).map(move |chunk| {
        let _ = &child;
        chunk
    });
    let headers = [
        (header::CONTENT_TYPE, HeaderValue::from_static("application/zip")),
        (header::CONTENT_DISPOSITION, disposition("attachment", &archive)),
    ];
    Ok((headers, Body::from_stream(stream)).into_response())
}

async fn upload(Query(query): Query<PathQuery>, headers: HeaderMap, body: Body) -> Result<impl IntoResponse> {
    // Ce type impose une vérification préalable du navigateur : un autre site ne peut pas envoyer de fichier.
    if headers.get(header::CONTENT_TYPE).is_none_or(|t| t != "application/octet-stream") {
        return refuse(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Type de contenu inattendu");
    }
    let (partial, file, name) = blocking(move |space| {
        let (directory, name) = files::upload_target(space, &query.path, &query.name)?;
        let (partial, file) = PartialFile::create(&directory)?;
        Ok((partial, file, name))
    })
    .await?;
    let mut file = tokio::fs::File::from_std(file);
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else { return refuse(StatusCode::BAD_REQUEST, "Envoi interrompu") };
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    blocking(move |space| Ok(space.relative(&partial.finish(&name)?))).await
}

#[derive(Deserialize)]
struct SaveRequest {
    path: String,
    content: String,
    modified: u64,
}

async fn write_text(Json(r): Json<SaveRequest>) -> Result<impl IntoResponse> {
    blocking(move |space| files::write_text(space, &r.path, &r.content, r.modified)).await.map(Json)
}

#[derive(Deserialize)]
struct CreateRequest {
    path: String,
    name: String,
    dir: bool,
}

async fn create(Json(r): Json<CreateRequest>) -> Result<()> {
    blocking(move |space| files::create(space, &r.path, &r.name, r.dir)).await
}

#[derive(Deserialize)]
struct RenameRequest {
    path: String,
    name: String,
}

async fn rename(Json(r): Json<RenameRequest>) -> Result<()> {
    blocking(move |space| files::rename(space, &r.path, &r.name)).await
}

#[derive(Deserialize)]
struct TransferRequest {
    paths: Vec<String>,
    destination: String,
    cut: bool,
}

async fn transfer(Json(r): Json<TransferRequest>) -> Result<impl IntoResponse> {
    blocking(move |space| files::transfer(space, &r.paths, &r.destination, r.cut)).await.map(Json)
}

/// Chemins, ou identifiants pour les éléments de la corbeille.
#[derive(Deserialize)]
struct Items {
    items: Vec<String>,
}

async fn trash(Json(r): Json<Items>) -> Result<()> {
    blocking(move |space| files::trash(space, &r.items)).await
}

async fn list_trash() -> Result<impl IntoResponse> {
    blocking(|space| Ok(files::list_trash(space))).await.map(Json)
}

async fn restore(Json(r): Json<Items>) -> Result<()> {
    blocking(move |space| files::restore(space, &r.items)).await
}

async fn purge(Json(r): Json<Items>) -> Result<()> {
    blocking(move |space| files::purge(space, &r.items)).await
}

async fn jobs() -> impl IntoResponse {
    Json(files::jobs())
}

async fn cancel_job(Path(id): Path<u32>) {
    files::cancel_job(id);
}
