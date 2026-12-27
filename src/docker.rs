//! Lecture et pilotage des conteneurs via la CLI Docker.

use std::collections::HashMap;
use std::process::Command;

#[derive(Clone, Default)]
pub struct Container {
    pub name: String,
    pub image: String,
    pub running: bool,
    /// `Some(false)` : le test de santé échoue ; `None` : pas de test, ou pas encore de résultat.
    pub healthy: Option<bool>,
    pub uptime: String,
    /// 100 % = un cœur entier.
    pub cpu: f32,
    pub memory: u64,
    pub rx: u64,
    pub tx: u64,
}

fn docker(args: &[&str]) -> String {
    Command::new("docker")
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Tailles affichées par Docker : `1.9GiB`, `640MiB`, `12.3kB`.
fn parse_size(text: &str) -> u64 {
    let text = text.trim();
    let split = text.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(text.len());
    let (value, unit) = text.split_at(split);
    let factor: f64 = match unit {
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        "KiB" => 1024.0,
        "MiB" => 1024f64.powi(2),
        "GiB" => 1024f64.powi(3),
        "TiB" => 1024f64.powi(4),
        _ => 1.0,
    };
    (value.trim().parse::<f64>().unwrap_or(0.0) * factor) as u64
}

/// `Up 8 days (healthy)` → `8 j`.
fn parse_uptime(status: &str) -> String {
    let Some(rest) = status.strip_prefix("Up ") else { return "–".to_string() };
    let duration = rest.split(" (").next().unwrap_or(rest);
    let words: Vec<&str> = duration.split(' ').collect();
    let (count, unit) = match words[..] {
        ["About", _, unit] => ("1", unit),
        ["Less", ..] => return "< 1 s".to_string(),
        [count, unit] => (count, unit),
        _ => return duration.to_string(),
    };
    let unit = match unit.trim_end_matches('s') {
        "second" => "s",
        "minute" => "min",
        "hour" => "h",
        "day" => "j",
        "week" => "sem.",
        "month" => "mois",
        "year" => "ans",
        other => other,
    };
    format!("{count} {unit}")
}

fn parse_health(status: &str) -> Option<bool> {
    if status.contains("(healthy)") {
        Some(true)
    } else if status.contains("(unhealthy)") {
        Some(false)
    } else {
        None
    }
}

pub fn list() -> Vec<Container> {
    let stats = docker(&["stats", "--no-stream", "--format", "{{.Name}}|{{.CPUPerc}}|{{.MemUsage}}|{{.NetIO}}"]);
    let stats: HashMap<&str, [&str; 3]> = stats
        .lines()
        .filter_map(|line| match line.split('|').collect::<Vec<_>>()[..] {
            [name, cpu, memory, net] => Some((name, [cpu, memory, net])),
            _ => None,
        })
        .collect();

    let mut containers: Vec<Container> = docker(&["ps", "-a", "--format", "{{.Names}}|{{.State}}|{{.Status}}|{{.Image}}"])
        .lines()
        .filter_map(|line| {
            let [name, state, status, image] = line.split('|').collect::<Vec<_>>()[..] else { return None };
            let [cpu, memory, net] = stats.get(name).copied().unwrap_or_default();
            let (rx, tx) = net.split_once('/').unwrap_or_default();
            Some(Container {
                name: name.to_string(),
                image: image.to_string(),
                running: state == "running",
                healthy: parse_health(status),
                uptime: parse_uptime(status),
                cpu: cpu.trim_end_matches('%').parse().unwrap_or(0.0),
                memory: parse_size(memory.split('/').next().unwrap_or_default()),
                rx: parse_size(rx),
                tx: parse_size(tx),
            })
        })
        .collect();
    containers.sort_by(|a, b| a.name.cmp(&b.name));
    containers
}

/// Démarre ou arrête (`action`) les conteneurs existants d'un projet Compose.
/// Passe par le label du projet : inutile de connaître le dossier d'où il a été déployé.
pub fn control_project(project: &str, action: &str) -> Result<(), String> {
    let filter = format!("label=com.docker.compose.project={project}");
    let ids = docker(&["ps", "-aq", "--filter", &filter]);
    if ids.trim().is_empty() {
        return Err(format!("Aucun conteneur pour le projet {project}"));
    }
    match Command::new("docker").arg(action).args(ids.split_whitespace()).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("docker {action} : {status}")),
        Err(e) => Err(format!("docker {action} : {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_docker_output() {
        assert_eq!(parse_size("1.5GiB "), 1_610_612_736);
        assert_eq!(parse_size(" 12.3kB"), 12_300);
        assert_eq!(parse_size("--"), 0);
        assert_eq!(parse_uptime("Up 8 days (healthy)"), "8 j");
        assert_eq!(parse_uptime("Up About an hour"), "1 h");
        assert_eq!(parse_uptime("Exited (137) 5 months ago"), "–");
        assert_eq!(parse_health("Up 2 hours (unhealthy)"), Some(false));
        assert_eq!(parse_health("Up 2 hours"), None);
    }
}
