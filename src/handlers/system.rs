use axum::{
    extract::{Path, Query},
    http::{StatusCode, HeaderMap},
    response::IntoResponse,
};
use serde::Deserialize;
use std::net::TcpStream;
use std::process::Command;
use std::time::Duration;
use sysinfo::{Disks, ProcessesToUpdate, System};
use std::collections::{HashMap, HashSet};
use crate::{charts, docker, metrics, utils};
use crate::docker::Container;
use crate::metrics::{Bucket, Live, Metrics};
use crate::state::{SYS, METRICS, DISKS, POWER_CONSUMPTION, CONTAINERS, SERVICES, ServiceStatus};
use crate::templates::{Content, DashboardTemplate, DiskInfo, FilesystemInfo, InterfaceInfo, MemoryInfo, Overview, ProcessInfo, ServiceInfo};
use crate::auth::check_auth;

/// Seuil au-delà duquel un disque est signalé comme presque plein.
const DISK_ALERT_PCT: u32 = 90;
/// Lignes affichées dans la carte Conteneurs de la vue d'ensemble, comme sur la maquette.
const OVERVIEW_CONTAINERS: usize = 7;
/// Nombre de processus retenus pour chaque critère (CPU, mémoire).
const TOP_PROCESSES: usize = 30;

/// `systemctl` sur la machine hôte. Dans le conteneur, ni `sudo` ni `systemctl` n'existent :
/// on entre dans les espaces de noms du processus 1 (demande `pid: host` et `privileged`).
fn host_systemctl(args: &[&str]) -> Command {
    let in_docker = std::env::var("IS_DOCKER").is_ok_and(|value| value == "true");
    let mut command = if in_docker {
        let mut command = Command::new("nsenter");
        command.args(["-t", "1", "-m", "-u", "-i", "-n", "-p", "--"]);
        command
    } else {
        Command::new("sudo")
    };
    command.arg("systemctl").args(args);
    command
}

pub async fn shutdown_handler(headers: HeaderMap) -> impl IntoResponse {
    if !check_auth(&headers) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    match host_systemctl(&["poweroff"]).status() {
        Ok(status) if status.success() => "Server is shutting down...".into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "Failed to execute shutdown command").into_response(),
    }
}

pub async fn reboot_handler(headers: HeaderMap) -> impl IntoResponse {
    if !check_auth(&headers) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    match host_systemctl(&["reboot"]).status() {
        Ok(status) if status.success() => "Server is rebooting...".into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "Failed to execute reboot command").into_response(),
    }
}


pub fn start_docker_polling() {
    std::thread::spawn(|| loop {
        let containers = docker::list();
        let running = |name: &str| containers.iter().any(|c| c.name == name && c.running);
        let status = ServiceStatus {
            custom_web: running("custom-web"),
            declin_discord: running("declin-discord"),
            trading: check_trading_status(),
            samba: tcp_up("127.0.0.1:445"),
            minidlna: tcp_up("127.0.0.1:8200"),
        };
        *SERVICES.lock().unwrap() = status;
        *CONTAINERS.lock().unwrap() = containers;

        std::thread::sleep(Duration::from_secs(5));
    });
}

#[derive(Deserialize)]
pub struct DashboardQuery {
    tab: Option<String>,
    range: Option<String>,
}

pub async fn dashboard_handler(Query(query): Query<DashboardQuery>, headers: HeaderMap) -> impl IntoResponse {
    let (range, range_secs, range_label) = match query.range.as_deref() {
        Some("24h") => ("24h", 86_400, "dernières 24 heures"),
        Some("7j") => ("7j", 7 * 86_400, "7 derniers jours"),
        Some("30j") => ("30j", 30 * 86_400, "30 derniers jours"),
        _ => ("1h", 3_600, "dernière heure"),
    };
    let is_authenticated = check_auth(&headers);

    let mut disks = DISKS.lock().unwrap();
    disks.refresh(true);

    let now = metrics::now();
    let (tab, content) = match query.tab.as_deref() {
        Some("processus") => {
            let (count, rows) = get_processes();
            ("processus", Content::Processes { count, rows })
        }
        Some("stockage") => ("stockage", Content::Storage(get_filesystems(&disks))),
        Some("reseau") => {
            let metrics = METRICS.lock().unwrap();
            let columns = metrics.columns(range_secs, now);
            ("reseau", Content::Network {
                chart: charts::network(&columns, &metrics.live, 1336.0, 80.0),
                interfaces: get_interfaces(&metrics.live, is_authenticated),
            })
        }
        Some("conteneurs") => {
            let rows = CONTAINERS.lock().unwrap().clone();
            ("conteneurs", Content::Containers { summary: summarize(&rows), rows })
        }
        Some("fichiers") => ("fichiers", Content::Persistent),
        Some("telechargements") => ("telechargements", Content::Persistent),
        _ => {
            let metrics = METRICS.lock().unwrap();
            let columns = metrics.columns(range_secs, now);
            ("ensemble", Content::Overview(Box::new(get_overview(&metrics, &columns, now))))
        }
    };

    let path = |key: &str, default: &str| std::env::var(key).unwrap_or_else(|_| default.to_string());
    DashboardTemplate {
        hostname: System::host_name()
            .and_then(|name| name.split('.').next().map(str::to_string))
            .unwrap_or_else(|| "serveur".to_string()),
        uptime: format_uptime(System::uptime()),
        is_authenticated,
        tab,
        range,
        range_label,
        disks: get_disks_info(&disks),
        content,
        path_video: path("VIDEO_PATH", "/stockage/videos"),
        path_film: path("MOVIE_PATH", "/stockage/videos/films"),
        path_download: path("DOWNLOAD_PATH", "/stockage/telechargements"),
    }
}

fn get_overview(metrics: &Metrics, columns: &[Bucket], now: u64) -> Overview {
    let live = &metrics.live;
    let power = *POWER_CONSUMPTION.lock().unwrap();
    let load = System::load_average();
    let mut containers = CONTAINERS.lock().unwrap().clone();
    let (containers_total, containers_summary) = (containers.len(), summarize(&containers));
    containers.sort_by_key(|c| std::cmp::Reverse(c.memory));
    containers.truncate(OVERVIEW_CONTAINERS);

    Overview {
        cpu_usage: live.cpu_usage.round() as u32,
        cpu_description: describe_cpu(live),
        cpu_temp: live.sensors.iter()
            .find(|s| s.name == "CPU")
            .map_or("–".to_string(), |s| format!("{:.0} °C", s.value)),
        // Reste à 0 tant que RAPL n'est pas lisible.
        server_power: if power > 0.0 { format!("{power:.0} W") } else { "–".to_string() },
        load_1: format!("{:.2}", load.one).replace('.', ","),
        load_15: format!("{:.2}", load.fifteen).replace('.', ","),
        heatmap: charts::heatmap(columns, &live.cores),
        memory: get_memory_info(live),
        network: charts::network(columns, live, 520.0, 40.0),
        temperatures: (!live.sensors.is_empty()).then(|| charts::temperatures(metrics, now)),
        containers,
        containers_total,
        containers_summary,
        services: get_services(*SERVICES.lock().unwrap()),
    }
}

fn get_services(status: ServiceStatus) -> Vec<ServiceInfo> {
    [
        ("Custom Web", status.custom_web, "custom-web/start", "custom-web/stop"),
        ("Declin Discord", status.declin_discord, "declin-discord/start", "declin-discord/stop"),
        ("Trading Discord", status.trading, "declin-discord/trading-enable", "declin-discord/trading-disable"),
        ("Samba", status.samba, "samba/start", "samba/stop"),
        ("MiniDLNA", status.minidlna, "minidlna/start", "minidlna/stop"),
    ]
    .into_iter()
    .map(|(name, running, start, stop)| ServiceInfo { name, running, toggle: if running { stop } else { start } })
    .collect()
}

fn summarize(containers: &[Container]) -> String {
    let running = containers.iter().filter(|c| c.running).count();
    let stopped = containers.len() - running;
    let plural = |n: usize| if n > 1 { "s" } else { "" };
    format!("{running} actif{}, {stopped} arrêté{}", plural(running), plural(stopped))
}

/// Les plus gourmands en CPU et en mémoire, pour que le tri par l'une ou l'autre colonne soit juste.
fn get_processes() -> (usize, Vec<ProcessInfo>) {
    let mut sys = SYS.lock().unwrap();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let total = METRICS.lock().unwrap().live.memory_total.max(1);
    // Sous Linux, sysinfo liste aussi les threads.
    let mut rows: Vec<ProcessInfo> = sys.processes().values()
        .filter(|p| p.thread_kind().is_none())
        .map(|p| ProcessInfo {
            name: p.name().to_string_lossy().into_owned(),
            pid: p.pid().as_u32(),
            cpu: p.cpu_usage(),
            memory: p.memory(),
            memory_pct: p.memory() as f64 / total as f64 * 100.0,
            run_time: p.run_time(),
        })
        .collect();
    let count = rows.len();
    rows.sort_by_key(|p| std::cmp::Reverse(p.memory));
    let split = rows.len().min(TOP_PROCESSES);
    let mut others = rows.split_off(split);
    others.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
    rows.extend(others.into_iter().take(TOP_PROCESSES));
    rows.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
    (count, rows)
}

fn is_real_filesystem(kind: &str) -> bool {
    !["squashfs", "tmpfs", "overlay", "devtmpfs", "efivarfs"].contains(&kind)
}

fn get_filesystems(disks: &Disks) -> Vec<FilesystemInfo> {
    // Dans le conteneur (pid: host), les vrais points de montage sont ceux du processus 1.
    let host_mounts = std::fs::read_to_string("/proc/1/mounts").unwrap_or_default();
    let host_mount = |device: &str| host_mounts.lines()
        .filter_map(|line| line.split_once(' '))
        .find(|(name, _)| *name == device)
        .and_then(|(_, rest)| rest.split(' ').next())
        .map(str::to_string);

    let mut seen = HashSet::new();
    let mut result: Vec<FilesystemInfo> = disks.iter()
        .filter(|d| is_real_filesystem(&d.file_system().to_string_lossy()))
        .filter(|d| seen.insert(d.name().to_os_string()))
        .map(|d| {
            let device = d.name().to_string_lossy().into_owned();
            let used = d.total_space().saturating_sub(d.available_space());
            FilesystemInfo {
                mount: host_mount(&device).unwrap_or_else(|| d.mount_point().display().to_string()),
                device,
                kind: d.file_system().to_string_lossy().into_owned(),
                used,
                available: d.available_space(),
                total: d.total_space(),
                percentage: utils::percentage(used, d.total_space()),
            }
        })
        .collect();
    result.sort_by(|a, b| a.mount.cmp(&b.mount));
    result
}

fn get_interfaces(live: &Live, is_authenticated: bool) -> Vec<InterfaceInfo> {
    live.interfaces.iter().map(|i| InterfaceInfo {
        name: i.name.clone(),
        addresses: if is_authenticated { i.addresses.join(", ") } else { String::new() },
        rx: i.rx,
        tx: i.tx,
        total_rx: i.total_rx,
        total_tx: i.total_tx,
        errors: i.errors,
    }).collect()
}

fn format_uptime(secs: u64) -> String {
    match secs / 86_400 {
        0 => utils::duration(secs),
        1 => "1 jour".to_string(),
        days => format!("{days} jours"),
    }
}

fn describe_cpu(live: &Live) -> String {
    let cores = System::physical_core_count().unwrap_or(live.cores.len());
    let mut text = format!("{}, {} cœurs", live.cpu_model, cores);
    if live.cpu_frequency_mhz > 0 {
        text += &format!(" à {} GHz", utils::decimal(live.cpu_frequency_mhz as f64 / 1000.0));
    }
    text
}

fn get_memory_info(live: &Live) -> MemoryInfo {
    let total = live.memory_total;
    let free = live.memory_free.min(total.saturating_sub(live.memory_used));
    let cache = total.saturating_sub(live.memory_used + free);
    MemoryInfo {
        total: utils::memory(total),
        used: utils::memory(live.memory_used),
        cache: utils::memory(cache),
        free: utils::memory(free),
        used_pct: utils::percentage(live.memory_used, total),
        cache_pct: utils::percentage(cache, total),
    }
}

fn get_disks_info(disks: &Disks) -> Vec<DiskInfo> {
    let mut disk_map: HashMap<String, (u64, u64)> = HashMap::new();
    let mut processed_partitions: HashSet<String> = HashSet::new();

    for disk in disks {
        let name = disk.name().to_string_lossy();

        // Éviter de compter deux fois la même partition si elle est montée à plusieurs endroits
        if processed_partitions.contains(name.as_ref()) {
            continue;
        }

        // Filtrer les périphériques virtuels (loop, ram, cd-rom)
        if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("sr") {
            continue;
        }

        // Filtrer les systèmes de fichiers virtuels
        let fs = disk.file_system().to_string_lossy();
        if fs == "squashfs" || fs == "tmpfs" || fs == "overlay" || fs == "devtmpfs" {
            continue;
        }

        processed_partitions.insert(name.to_string());

        if fs == "zfs" {
            let pool_name = name.split('/').next().unwrap_or(&name).to_string();
            let total = disk.total_space();
            let available = disk.available_space();
            let used = total.saturating_sub(available); // Espace consommé par ce dataset précis

            let used_for_display = std::cmp::min(used, total);

            let entry = disk_map.entry(pool_name).or_insert((0, 0));
            
            // 1. L'espace TOTAL du pool est le MAX rapporté (hors quotas)
            // On prend le max car les datasets avec quotas afficheront une taille inférieure.
            entry.0 = std::cmp::max(entry.0, total);
            
            // 2. L'espace UTILISÉ est la SOMME de tous les datasets du pool
            entry.1 += used_for_display; 
            
            continue;
        }

        // Regrouper par nom de disque physique (ex: sda1 -> sda, nvme0n1p1 -> nvme0n1)
        let mut base_name = name.to_string();
        if base_name.starts_with("nvme") || base_name.starts_with("mmcblk") {
             if let Some(idx) = base_name.rfind('p') {
                 if base_name[idx+1..].chars().all(|c| c.is_ascii_digit()) {
                     base_name = base_name[..idx].to_string();
                 }
             }
        } else {
            let trimmed = base_name.trim_end_matches(|c: char| c.is_ascii_digit());
            if !trimmed.is_empty() {
                base_name = trimmed.to_string();
            }
        }

        let total = disk.total_space();
        let available = disk.available_space();
        let used = total - available;

        let entry = disk_map.entry(base_name).or_insert((0, 0));
        entry.0 += total;
        entry.1 += used;
    }

    let mut result: Vec<DiskInfo> = disk_map.into_iter().map(|(name, (total, used))| {
        let percentage = utils::percentage(used, total);
        DiskInfo {
            name: name.trim_start_matches("/dev/").to_string(),
            usage: utils::disk_ratio(used, total),
            percentage,
            nearly_full: percentage >= DISK_ALERT_PCT,
        }
    }).collect();

    result.sort_by(|a, b| a.name.cmp(&b.name));
    result
}

fn tcp_up(addr: &str) -> bool {
    TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_millis(300)).is_ok()
}

fn check_trading_status() -> bool {
    Command::new("docker")
        .args(["inspect", "declin-discord", "--format", "{{range .Config.Env}}{{println .}}{{end}}"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l == "ENABLE_TRADING=true"))
        .unwrap_or(false)
}

pub async fn service_handler(Path((service, action)): Path<(String, String)>, headers: HeaderMap) -> impl IntoResponse {
    if !check_auth(&headers) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    if service == "declin-discord" {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/root".to_string());
        let compose_dir = std::env::var("DECLIN_DISCORD_PATH")
            .unwrap_or_else(|_| format!("{}/izeria/declin-discord", home));
        let args: &[&str] = match action.as_str() {
            "start"          => &["compose", "-f", "docker-compose.yml", "up", "-d", "--build"],
            "stop"           => &["compose", "-f", "docker-compose.yml", "down"],
            "trading-enable" => &["compose", "-f", "docker-compose.yml", "-f", "docker-compose.trading.yml", "up", "-d", "--force-recreate"],
            "trading-disable"=> &["compose", "-f", "docker-compose.yml", "up", "-d", "--force-recreate"],
            _ => return (StatusCode::BAD_REQUEST, "Invalid action").into_response(),
        };
        return match Command::new("docker").args(args).current_dir(&compose_dir).status() {
            Ok(status) if status.success() => StatusCode::OK.into_response(),
            Ok(status) => (StatusCode::INTERNAL_SERVER_ERROR, format!("docker exited with {status}")).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to run docker: {e}")).into_response(),
        };
    }

    if service == "custom-web" {
        let action = match action.as_str() {
            "start" => "start",
            "stop" => "stop",
            _ => return (StatusCode::BAD_REQUEST, "Invalid action").into_response(),
        };
        return match docker::control_project("custom-web", action) {
            Ok(()) => StatusCode::OK.into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
        };
    }

    let service_name = match service.as_str() {
        "samba" => "smbd",
        "minidlna" => "minidlna",
        _ => return (StatusCode::BAD_REQUEST, "Unknown service").into_response(),
    };

    let cmd = match action.as_str() {
        "start" => "start",
        "stop" => "stop",
        _ => return (StatusCode::BAD_REQUEST, "Invalid action").into_response(),
    };

    match host_systemctl(&[cmd, service_name]).status() {
        Ok(status) if status.success() => StatusCode::OK.into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "Command failed").into_response(),
    }
}
