const UNITS: [&str; 5] = ["o", "Ko", "Mo", "Go", "To"];

/// Au plus une décimale, à la française : `29,6`, `64`, `412`.
pub fn decimal(value: f64) -> String {
    let text = if value < 99.95 { format!("{value:.1}") } else { format!("{value:.0}") };
    text.trim_end_matches(".0").replace('.', ",")
}

fn scale(bytes: u64, base: f64) -> (String, &'static str) {
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= base && unit < UNITS.len() - 1 {
        value /= base;
        unit += 1;
    }
    (decimal(value), UNITS[unit])
}

/// Mémoire vive, en multiples de 1024.
pub fn memory(bytes: u64) -> String {
    let (value, unit) = scale(bytes, 1024.0);
    format!("{value} {unit}")
}

/// Disques et trafic, en multiples de 1000 comme les capacités annoncées par les fabricants.
pub fn size(bytes: u64) -> String {
    let (value, unit) = scale(bytes, 1000.0);
    format!("{value} {unit}")
}

/// « 7,3 sur 8 To », ou « 412 Go sur 1 To » si les unités diffèrent.
pub fn disk_ratio(used: u64, total: u64) -> String {
    let (used, used_unit) = scale(used, 1000.0);
    let (total, total_unit) = scale(total, 1000.0);
    if used_unit == total_unit {
        format!("{used} sur {total} {total_unit}")
    } else {
        format!("{used} {used_unit} sur {total} {total_unit}")
    }
}

pub fn percentage(part: u64, total: u64) -> u32 {
    if total == 0 { 0 } else { (part as f64 / total as f64 * 100.0) as u32 }
}

pub fn duration(secs: u64) -> String {
    match secs {
        0..3600 => format!("{} min", secs / 60),
        3600..86400 => format!("{} h", secs / 3600),
        _ => format!("{} j", secs / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes() {
        assert_eq!(memory(64 << 30), "64 Go");
        assert_eq!(memory(640 << 20), "640 Mo");
        assert_eq!(disk_ratio(7_300_000_000_000, 8_000_000_000_000), "7,3 sur 8 To");
        assert_eq!(disk_ratio(412_000_000_000, 1_000_000_000_000), "412 Go sur 1 To");
    }

    #[test]
    fn formats_durations() {
        assert_eq!(duration(300), "5 min");
        assert_eq!(duration(7200), "2 h");
        assert_eq!(duration(42 * 86400 + 5), "42 j");
    }
}
