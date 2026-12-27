use axum::{
    extract::{Form, Path},
    http::{StatusCode, HeaderMap},
    response::{sse::{Event, Sse, KeepAlive}, IntoResponse, Html},
};
use serde::Deserialize;
use std::process::{Command, Stdio};
use std::io::{BufRead, BufReader};
use std::convert::Infallible;
use std::time::Duration;
use futures_util::stream::Stream;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

use crate::state::DOWNLOAD_STATE;
use crate::auth::check_auth;

#[derive(Deserialize)]
pub struct StopRequest {
    task_id: u32,
}


pub async fn download_handler(headers: HeaderMap, Form(fields): Form<Vec<(String, String)>>) -> impl IntoResponse {
    if !check_auth(&headers) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    let movie_path = std::env::var("MOVIE_PATH").unwrap_or_else(|_| "/stockage/videos/films".to_string());
    let video_path = std::env::var("VIDEO_PATH").unwrap_or_else(|_| "/stockage/videos".to_string());
    let download_path = std::env::var("DOWNLOAD_PATH").unwrap_or_else(|_| "/stockage/telechargements".to_string());

    // Liste de paires et non structure : `url` peut être répété, ce que serde_urlencoded refuse sinon.
    let field = |name: &str| fields.iter().find(|(key, _)| key == name).map(|(_, value)| value.trim());

    let target_dir = match field("category").unwrap_or_default() {
        "film" => movie_path,
        "video" => video_path,
        "custom" => field("custom_path")
            .filter(|p| !p.is_empty())
            .map_or(download_path, str::to_string),
        _ => download_path,
    };

    let urls: Vec<String> = fields.iter()
        .filter(|(key, _)| key == "url")
        .map(|(_, url)| url.trim().to_string())
        .filter(|u| !u.is_empty())
        .collect();

    if urls.is_empty() {
        return Html("<div class='error'>Aucune URL fournie.</div>").into_response();
    }

    let mut task_ids: Vec<u32> = Vec::new();

    for url in urls {
        let use_ytdlp = url.contains("youtube.com")
            || url.contains("youtu.be")
            || url.contains(".m3u8")
            || url.contains("m3u8");

        let task_id = {
            let mut state = DOWNLOAD_STATE.lock().unwrap();
            let id = state.add_task(url.clone(), target_dir.clone());
            state.tasks.last_mut().unwrap().logs.push(format!("Download starting : {}", url));
            id
        };
        task_ids.push(task_id);

        let target_dir_clone = target_dir.clone();
        std::thread::spawn(move || {
            let mut cmd = if use_ytdlp {
                let mut c = Command::new("yt-dlp");
                c.arg("--newline").arg("--no-colors");
                c.arg("--merge-output-format").arg("mp4");
                c.arg("-o").arg(format!("{}/%(title)s.%(ext)s", target_dir_clone));
                c.arg(&url);
                c
            } else {
                let mut c = Command::new("wget");
                c.arg("-P").arg(&target_dir_clone).arg(&url);
                c
            };

            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

            match cmd.spawn() {
                Ok(mut child) => {
                    let pid = child.id();
                    {
                        let mut state = DOWNLOAD_STATE.lock().unwrap();
                        if let Some(task) = state.tasks.iter_mut().find(|t| t.id == task_id) {
                            task.child_pid = Some(pid);
                            task.logs.push(format!("Processus lancé (PID: {})", pid));
                        }
                    }

                    let stdout = child.stdout.take();
                    let stderr = child.stderr.take();

                    fn handle_stream<R: std::io::Read + Send + 'static>(stream: Option<R>, task_id: u32) {
                        if let Some(s) = stream {
                            std::thread::spawn(move || {
                                let reader = BufReader::new(s);
                                for line in reader.lines() {
                                    if let Ok(l) = line {
                                        let mut state = DOWNLOAD_STATE.lock().unwrap();
                                        if let Some(task) = state.tasks.iter_mut().find(|t| t.id == task_id) {
                                            task.logs.push(l);
                                        }
                                    }
                                }
                            });
                        }
                    }

                    handle_stream(stdout, task_id);
                    handle_stream(stderr, task_id);

                    let status = child.wait();
                    {
                        let mut state = DOWNLOAD_STATE.lock().unwrap();
                        if let Some(task) = state.tasks.iter_mut().find(|t| t.id == task_id) {
                            task.is_running = false;
                            task.child_pid = None;
                            match status {
                                Ok(s) => task.logs.push(format!("Terminé avec le code : {}", s)),
                                Err(e) => task.logs.push(format!("Erreur : {}", e)),
                            }
                        }
                    }
                }
                Err(e) => {
                    let mut state = DOWNLOAD_STATE.lock().unwrap();
                    if let Some(task) = state.tasks.iter_mut().find(|t| t.id == task_id) {
                        task.is_running = false;
                        task.logs.push(format!("Erreur au lancement : {}", e));
                    }
                }
            }
        });
    }

    // Retourne une carte par task avec log vide — SSE remplira les logs côté client
    let cards: String = task_ids.iter().map(|&id| {
        let url = {
            let state = DOWNLOAD_STATE.lock().unwrap();
            state.tasks.iter().find(|t| t.id == id).map(|t| t.url.clone()).unwrap_or_default()
        };
        let url = url.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
        format!(r#"<div class="task-card">
            <div class="task-head">
                <span id="task-badge-{id}" class="task-badge">En cours</span>
                <span class="task-url" title="{url}">{url}</span>
                <button id="task-stop-{id}" hx-post="/download/stop" hx-vals='{{"task_id":{id}}}' hx-swap="none" class="button danger">Arrêter</button>
            </div>
            <div id="task-log-{id}" class="logs"></div>
        </div>
        <script>initTaskSSE({id});</script>"#)
    }).collect();

    Html(cards).into_response()
}

// SSE : pousse les lignes de log au fur et à mesure pour un task donné
pub async fn task_log_sse(headers: HeaderMap, Path(task_id): Path<u32>) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, StatusCode> {
    if !check_auth(&headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let (tx, rx) = tokio::sync::mpsc::channel::<Event>(256);

    tokio::spawn(async move {
        let mut offset = 0usize;
        loop {
            let (new_lines, is_done) = {
                let state = DOWNLOAD_STATE.lock().unwrap();
                match state.tasks.iter().find(|t| t.id == task_id) {
                    Some(task) => {
                        let start = offset.min(task.logs.len());
                        let new: Vec<String> = task.logs[start..].to_vec();
                        let done = !task.is_running;
                        offset = start + new.len();
                        (new, done)
                    }
                    None => (vec![], true),
                }
            };

            for line in new_lines {
                if tx.send(Event::default().event("log").data(line)).await.is_err() {
                    return;
                }
            }

            if is_done {
                // Assure que toutes les lignes ont été envoyées avant de signaler la fin
                tokio::time::sleep(Duration::from_millis(50)).await;
                let remaining = {
                    let state = DOWNLOAD_STATE.lock().unwrap();
                    state.tasks.iter().find(|t| t.id == task_id)
                        .map(|t| t.logs[offset.min(t.logs.len())..].to_vec())
                        .unwrap_or_default()
                };
                for line in remaining {
                    if tx.send(Event::default().event("log").data(line)).await.is_err() {
                        return;
                    }
                }
                let exit_msg = {
                    let state = DOWNLOAD_STATE.lock().unwrap();
                    state.tasks.iter().find(|t| t.id == task_id)
                        .map(|t| t.logs.last().cloned().unwrap_or_default())
                        .unwrap_or_default()
                };
                let _ = tx.send(Event::default().event("done").data(exit_msg)).await;
                return;
            }

            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });

    let stream = ReceiverStream::new(rx).map(Ok::<Event, Infallible>);
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

pub async fn stop_download_handler(headers: HeaderMap, Form(payload): Form<StopRequest>) -> impl IntoResponse {
    if !check_auth(&headers) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    let mut state = DOWNLOAD_STATE.lock().unwrap();
    if let Some(task) = state.tasks.iter_mut().find(|t| t.id == payload.task_id) {
        if let Some(pid) = task.child_pid {
            let _ = Command::new("kill").arg(pid.to_string()).output();
            if let Some(target_dir) = &task.target_dir.clone() {
                if let Ok(entries) = std::fs::read_dir(target_dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if let Some(ext) = path.extension() {
                            if ext == "part" || ext == "ytdl" {
                                if std::fs::remove_file(&path).is_ok() {
                                    task.logs.push(format!("Fichier résiduel supprimé : {:?}", path.file_name().unwrap()));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    "".into_response()
}

pub async fn clear_completed_handler(headers: HeaderMap) -> impl IntoResponse {
    if !check_auth(&headers) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    let mut state = DOWNLOAD_STATE.lock().unwrap();
    state.tasks.retain(|t| t.is_running);
    "".into_response()
}
