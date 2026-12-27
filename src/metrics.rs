//! Collecte en tâche de fond et historique en mémoire (perdu au redémarrage).

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sysinfo::{Components, Networks, System};

use crate::state::METRICS;

/// 30 jours d'échantillons à la minute.
const MAX_MINUTES: usize = 30 * 24 * 60;
/// Nombre de colonnes affichées par les graphiques, quelle que soit la période.
pub const COLUMNS: usize = 60;

#[derive(Clone, Default)]
pub struct Sensor {
    pub name: &'static str,
    pub value: f32,
    pub limit: Option<f32>,
}

#[derive(Clone, Default)]
pub struct Interface {
    pub name: String,
    pub addresses: Vec<String>,
    /// Débits en Mb/s.
    pub rx: f32,
    pub tx: f32,
    pub total_rx: u64,
    pub total_tx: u64,
    pub errors: u64,
}

/// Dernières valeurs mesurées.
#[derive(Clone, Default)]
pub struct Live {
    pub cpu_usage: f32,
    pub cores: Vec<f32>,
    pub cpu_model: String,
    pub cpu_frequency_mhz: u64,
    pub memory_total: u64,
    pub memory_used: u64,
    pub memory_free: u64,
    /// Débits en Mb/s.
    pub rx: f32,
    pub tx: f32,
    pub sensors: Vec<Sensor>,
    pub interfaces: Vec<Interface>,
}

/// Sommes des mesures d'une période ; diviser par `count` donne la moyenne.
#[derive(Clone, Default)]
pub struct Bucket {
    pub start: u64,
    count: u32,
    cores: Vec<f32>,
    rx: f32,
    tx: f32,
    /// (capteur, min, max)
    temps: Vec<(&'static str, f32, f32)>,
}

impl Bucket {
    fn merge(&mut self, other: &Bucket) {
        if self.cores.len() < other.cores.len() {
            self.cores.resize(other.cores.len(), 0.0);
        }
        for (a, b) in self.cores.iter_mut().zip(&other.cores) {
            *a += b;
        }
        self.count += other.count;
        self.rx += other.rx;
        self.tx += other.tx;
        for &(name, min, max) in &other.temps {
            match self.temps.iter_mut().find(|t| t.0 == name) {
                Some(t) => {
                    t.1 = t.1.min(min);
                    t.2 = t.2.max(max);
                }
                None => self.temps.push((name, min, max)),
            }
        }
    }

    fn mean(&self, sum: f32) -> Option<f32> {
        (self.count > 0).then(|| sum / self.count as f32)
    }
    pub fn core(&self, index: usize) -> Option<f32> {
        self.cores.get(index).and_then(|&sum| self.mean(sum))
    }
    pub fn rx(&self) -> Option<f32> {
        self.mean(self.rx)
    }
    pub fn tx(&self) -> Option<f32> {
        self.mean(self.tx)
    }
}

#[derive(Default)]
pub struct Metrics {
    pub live: Live,
    minutes: VecDeque<Bucket>,
}

impl Metrics {
    fn record(&mut self, now: u64) {
        let live = &self.live;
        let sample = Bucket {
            start: now - now % 60,
            count: 1,
            cores: live.cores.clone(),
            rx: live.rx,
            tx: live.tx,
            temps: live.sensors.iter().map(|s| (s.name, s.value, s.value)).collect(),
        };
        match self.minutes.back_mut() {
            Some(last) if last.start == sample.start => last.merge(&sample),
            _ => self.minutes.push_back(sample),
        }
        if self.minutes.len() > MAX_MINUTES {
            self.minutes.pop_front();
        }
    }

    /// Découpe la période en `COLUMNS` tranches, vides là où rien n'a été mesuré.
    /// Les tranches sont alignées sur l'horloge pour ne pas bouger à chaque minute.
    pub fn columns(&self, range_secs: u64, now: u64) -> Vec<Bucket> {
        let width = range_secs / COLUMNS as u64;
        let start = (now / width + 1) * width - range_secs;
        let mut columns: Vec<Bucket> = (0..COLUMNS as u64)
            .map(|i| Bucket { start: start + i * width, ..Default::default() })
            .collect();
        for minute in self.minutes.iter().rev().take_while(|m| m.start >= start) {
            if let Some(column) = columns.get_mut(((minute.start - start) / width) as usize) {
                column.merge(minute);
            }
        }
        columns
    }

    /// Plage (min, max) d'un capteur sur les dernières 24 h.
    pub fn sensor_range(&self, name: &str, now: u64) -> Option<(f32, f32)> {
        let start = now.saturating_sub(24 * 3600);
        self.minutes
            .iter()
            .rev()
            .take_while(|m| m.start >= start)
            .flat_map(|m| m.temps.iter().filter(|t| t.0 == name))
            .fold(None, |range, t| match range {
                None => Some((t.1, t.2)),
                Some((min, max)) => Some((f32::min(min, t.1), f32::max(max, t.2))),
            })
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Regroupe les sondes matérielles par composant ; `None` pour les sondes ignorées.
fn sensor_group(label: &str) -> Option<&'static str> {
    let label = label.to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|k| label.contains(k));
    if has(&["nvme"]) {
        Some("NVMe")
    } else if has(&["drivetemp"]) {
        Some("Disques")
    } else if has(&["cpu", "core", "package", "tctl"]) {
        Some("CPU")
    } else if has(&["acpitz"]) {
        Some("Boîtier")
    } else {
        None
    }
}

/// Garde la sonde la plus chaude de chaque groupe.
fn read_sensors(components: &Components) -> Vec<Sensor> {
    const ORDER: [&str; 4] = ["CPU", "NVMe", "Disques", "Boîtier"];
    ORDER
        .iter()
        .filter_map(|&name| {
            components
                .iter()
                .filter(|c| sensor_group(c.label()) == Some(name))
                .filter_map(|c| Some(Sensor { name, value: c.temperature()?, limit: c.critical() }))
                .filter(|s| s.value.is_finite() && s.value > 0.0)
                .max_by(|a, b| a.value.total_cmp(&b.value))
        })
        .collect()
}

/// Interfaces physiques seulement : ponts et tunnels compteraient le trafic deux fois.
fn is_physical_interface(name: &str) -> bool {
    ["en", "eth", "wl"].iter().any(|prefix| name.starts_with(prefix))
}

/// Les ponts Docker et leurs extrémités `veth` n'apportent rien au détail par interface.
fn is_listed_interface(name: &str) -> bool {
    !(name == "lo" || name.starts_with("veth") || name.starts_with("br-"))
}

fn monitor_system() {
    let mut sys = System::new();
    sys.refresh_cpu_all();
    let mut networks = Networks::new_with_refreshed_list();
    let mut components = Components::new_with_refreshed_list();
    let mut last = Instant::now();

    for tick in 0u64.. {
        std::thread::sleep(Duration::from_secs(1));
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        networks.refresh(true);
        let elapsed = last.elapsed().as_secs_f32();
        last = Instant::now();
        if tick % 5 == 0 {
            sys.refresh_cpu_frequency();
            components.refresh(true);
        }

        let megabits = |bytes: u64| bytes as f32 * 8.0 / 1_000_000.0 / elapsed;
        let mut interfaces: Vec<Interface> = networks
            .iter()
            .filter(|(name, _)| is_listed_interface(name))
            .map(|(name, n)| Interface {
                name: name.clone(),
                addresses: n.ip_networks().iter().map(|ip| ip.addr.to_string()).collect(),
                rx: megabits(n.received()),
                tx: megabits(n.transmitted()),
                total_rx: n.total_received(),
                total_tx: n.total_transmitted(),
                errors: n.total_errors_on_received() + n.total_errors_on_transmitted(),
            })
            .collect();
        interfaces.sort_by(|a, b| a.name.cmp(&b.name));
        let physical = || interfaces.iter().filter(|i| is_physical_interface(&i.name));

        let mut metrics = METRICS.lock().unwrap();
        metrics.live = Live {
            cpu_usage: sys.global_cpu_usage(),
            cores: sys.cpus().iter().map(|c| c.cpu_usage()).collect(),
            cpu_model: sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default(),
            cpu_frequency_mhz: sys.cpus().iter().map(|c| c.frequency()).max().unwrap_or(0),
            memory_total: sys.total_memory(),
            memory_used: sys.used_memory(),
            memory_free: sys.free_memory(),
            rx: physical().map(|i| i.rx).sum(),
            tx: physical().map(|i| i.tx).sum(),
            sensors: read_sensors(&components),
            interfaces,
        };
        metrics.record(now());
    }
}

pub fn start() {
    std::thread::spawn(monitor_system);
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Une minute mesurée par élément, la dernière se terminant à `now`.
    pub fn metrics_from(samples: Vec<Live>, now: u64) -> Metrics {
        let mut metrics = Metrics::default();
        let count = samples.len() as u64;
        for (i, live) in samples.into_iter().enumerate() {
            metrics.live = live;
            metrics.record(now - (count - 1 - i as u64) * 60);
        }
        metrics
    }

    #[test]
    fn columns_average_and_leave_gaps() {
        let now = 1_000_000 * 60;
        let live = |v| Live { cores: vec![v], rx: v, ..Default::default() };
        let mut metrics = metrics_from(vec![live(10.0), live(20.0)], now);
        metrics.live = live(40.0);
        metrics.record(now + 5);

        let columns = metrics.columns(3600, now + 5);
        assert_eq!(columns.len(), COLUMNS);
        assert_eq!(columns[59].core(0), Some(30.0));
        assert_eq!(columns[58].rx(), Some(10.0));
        assert_eq!(columns[57].core(0), None);
    }

    #[test]
    fn sensor_range_covers_24h_only() {
        let now = 1_000_000 * 60;
        let live = |v| Live {
            sensors: vec![Sensor { name: "CPU", value: v, limit: None }],
            ..Default::default()
        };
        let mut metrics = Metrics::default();
        for (age, value) in [(25 * 3600, 99.0), (3600, 40.0), (0, 55.0)] {
            metrics.live = live(value);
            metrics.record(now - age);
        }
        assert_eq!(metrics.sensor_range("CPU", now), Some((40.0, 55.0)));
        assert_eq!(metrics.sensor_range("NVMe", now), None);
    }

    #[test]
    fn groups_linux_sensor_labels() {
        assert_eq!(sensor_group("coretemp Package id 0"), Some("CPU"));
        assert_eq!(sensor_group("nvme Composite CoreDisk"), Some("NVMe"));
        assert_eq!(sensor_group("iwlwifi_1 temp1"), None);
    }
}
