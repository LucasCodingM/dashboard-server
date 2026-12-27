use askama::Template;
use crate::docker::Container;
use crate::utils;
use axum::{
    http::StatusCode,
    response::{Html, IntoResponse, Response},
};

#[derive(Template)]
#[template(path = "index.html")]
pub struct DashboardTemplate {
    pub hostname: String,
    pub uptime: String,
    pub is_authenticated: bool,
    pub tab: &'static str,
    pub range: &'static str,
    pub range_label: &'static str,
    pub disks: Vec<DiskInfo>,
    pub content: Content,
    pub path_video: String,
    pub path_film: String,
    pub path_download: String,
}

/// Seul l'onglet demandé est calculé et envoyé.
pub enum Content {
    Overview(Box<Overview>),
    Processes { count: usize, rows: Vec<ProcessInfo> },
    Storage(Vec<FilesystemInfo>),
    Network { chart: String, interfaces: Vec<InterfaceInfo> },
    Containers { summary: String, rows: Vec<Container> },
    /// Onglets dont le contenu vit hors de `#dashboard` (fichiers, téléchargements).
    Persistent,
}

pub struct Overview {
    pub cpu_usage: u32,
    pub cpu_description: String,
    pub cpu_temp: String,
    pub server_power: String,
    pub load_1: String,
    pub load_15: String,
    pub heatmap: String,
    pub memory: MemoryInfo,
    pub network: String,
    /// `None` si aucune sonde n'est lisible.
    pub temperatures: Option<String>,
    pub containers: Vec<Container>,
    pub containers_total: usize,
    pub containers_summary: String,
    pub services: Vec<ServiceInfo>,
}

pub struct MemoryInfo {
    pub total: String,
    pub used: String,
    pub cache: String,
    pub free: String,
    pub used_pct: u32,
    pub cache_pct: u32,
}

pub struct DiskInfo {
    pub name: String,
    pub usage: String,
    pub percentage: u32,
    pub nearly_full: bool,
}

pub struct ServiceInfo {
    pub name: &'static str,
    pub running: bool,
    /// Chemin appelé par l'interrupteur pour inverser l'état.
    pub toggle: &'static str,
}

pub struct ProcessInfo {
    pub name: String,
    pub pid: u32,
    pub cpu: f32,
    pub memory: u64,
    pub memory_pct: f64,
    pub run_time: u64,
}

pub struct FilesystemInfo {
    pub mount: String,
    pub device: String,
    pub kind: String,
    pub used: u64,
    pub available: u64,
    pub total: u64,
    pub percentage: u32,
}

pub struct InterfaceInfo {
    pub name: String,
    /// Vide pour les visiteurs non connectés.
    pub addresses: String,
    pub rx: f32,
    pub tx: f32,
    pub total_rx: u64,
    pub total_tx: u64,
    pub errors: u64,
}

impl IntoResponse for DashboardTemplate {
    fn into_response(self) -> Response {
        match self.render() {
            Ok(html) => Html(html).into_response(),
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to render template: {err}"),
            )
                .into_response(),
        }
    }
}