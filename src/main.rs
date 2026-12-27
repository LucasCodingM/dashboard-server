mod access;
mod charts;
mod docker;
mod files;
mod metrics;
mod utils;
mod state;
mod templates;
mod auth;
mod handlers;

use std::net::SocketAddr;

use axum::{
    middleware,
    routing::{get, post},
    Router,
};
use tokio::net::TcpListener;
use tower_http::services::ServeDir;
use crate::{handlers::{authentification, browse, download, explorer, system}, state::POWER_CONSUMPTION};


fn monitor_consumption() {
    // Thread de monitoring de la consommation électrique (RAPL)
    std::thread::spawn(|| {
        let path = "/sys/class/powercap/intel-rapl/intel-rapl:0/energy_uj";
        let mut error_logged = false;
        loop {
            match std::fs::read_to_string(path) {
                Ok(content1) => {
                    if let Ok(e1) = content1.trim().parse::<u64>() {
                        std::thread::sleep(std::time::Duration::from_secs(1));
                        if let Ok(content2) = std::fs::read_to_string(path) {
                            if let Ok(e2) = content2.trim().parse::<u64>() {
                                // Le compteur est revenu à zéro : mesure inutilisable
                                let Some(diff) = e2.checked_sub(e1) else { continue };
                                let pkg_watts = diff as f32 / 1_000_000.0;
                                
                                // Formule: Ptotale = (Ppowerstat + Cfixes) * Kalim
                                // Cfixes = 20W (Disques + CM/RAM/Fans), Kalim = 1.12 (PSU 80+ Gold)
                                let total_watts = (pkg_watts + 20.0) * 1.12;
                                *POWER_CONSUMPTION.lock().unwrap() = total_watts;
                            }
                        }
                    }
                },
                Err(e) => {
                    if !error_logged {
                        eprintln!("Puissance indisponible, lecture RAPL impossible ({path}) : {e}");
                        error_logged = true;
                    }
                    std::thread::sleep(std::time::Duration::from_secs(60));
                }
            }
        }
    });
}

#[tokio::main]
async fn main() {
    dotenv::dotenv().ok();

    monitor_consumption();
    metrics::start();
    system::start_docker_polling();

    let app = Router::new()
        .route("/", get(system::dashboard_handler))
        .route("/service/{name}/{action}", post(system::service_handler))
        .route("/login", post(authentification::login_handler))
        .route("/logout", post(authentification::logout_handler))
        .route("/shutdown", post(system::shutdown_handler))
        .route("/reboot", post(system::reboot_handler))
        .route("/download", post(download::download_handler))
        .route("/download/stop", post(download::stop_download_handler))
        .route("/download/clear", post(download::clear_completed_handler))
        .route("/download/logs/{id}/stream", get(download::task_log_sse))
        .route("/browse", get(browse::browse_handler))
        .nest("/files", explorer::routes())
        // Serves files from the "static" directory at the "/static" URL path
        .nest_service("/static", ServeDir::new("static"))
        // En dernier, pour couvrir toutes les routes ci-dessus.
        .layer(middleware::from_fn_with_state(access::from_env(), access::restrict));

    let listener = TcpListener::bind("0.0.0.0:3000").await.unwrap();
    println!("Server running on http://localhost:3000");
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap();
}