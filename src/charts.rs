//! Graphiques SVG rendus côté serveur, aux cotes de la maquette Penpot.
//! Les horodatages (`data-ts`) sont mis au format local par dashboard.js.

use std::fmt::Write;

use crate::metrics::{Bucket, COLUMNS, Live, Metrics};
use crate::utils::decimal;

fn time_label(svg: &mut String, x: f32, y: f32, anchor: &str, ts: u64) {
    let _ = write!(svg, r#"<text x="{x}" y="{y}" text-anchor="{anchor}" data-ts="{ts}"></text>"#);
}

fn range_end(columns: &[Bucket]) -> u64 {
    match columns {
        [first, second, ..] => first.start + (second.start - first.start) * columns.len() as u64,
        _ => 0,
    }
}

pub fn heatmap(columns: &[Bucket], cores: &[f32]) -> String {
    const X0: f32 = 36.0;
    const Y0: f32 = 24.0;
    const PITCH_X: f32 = 17.0;
    let rows = cores.len().max(1);
    // 23 px par cœur pour 12 cœurs, comme sur la maquette.
    let pitch = (276.0 / rows as f32).clamp(13.0, 46.0);
    let cell = pitch - 2.0;

    let mut levels: [String; 7] = Default::default();
    for (c, column) in columns.iter().enumerate() {
        for row in 0..rows {
            if let Some(value) = column.core(row) {
                let level = ((value / 100.0 * 7.0) as usize).min(6);
                let (x, y) = (X0 + c as f32 * PITCH_X, Y0 + row as f32 * pitch);
                let _ = write!(levels[level], "M{x} {y:.1}h15v{cell:.1}h-15z");
            }
        }
    }

    let bottom = Y0 + rows as f32 * pitch - 2.0;
    let mut svg = format!(
        r#"<svg viewBox="0 0 1096 {:.0}" role="img" aria-label="Charge par cœur">"#,
        bottom + 28.0
    );
    for (i, path) in levels.iter().enumerate() {
        let _ = write!(svg, r#"<path class="heat-{i}" d="{path}"/>"#);
    }
    svg.push_str(r#"<text x="1096" y="14" text-anchor="end">%</text>"#);
    for (row, value) in cores.iter().enumerate() {
        let y = Y0 + row as f32 * pitch + cell / 2.0 + 4.0;
        let _ = write!(
            svg,
            r#"<text x="0" y="{y:.1}">C{row}</text><text class="strong" x="1096" y="{y:.1}" text-anchor="end">{value:.0}</text>"#
        );
    }
    let (start, end) = (columns.first().map_or(0, |c| c.start), range_end(columns));
    for i in 0..=4u64 {
        let (x, anchor) = match i {
            0 => (X0, "start"),
            4 => (X0 + COLUMNS as f32 * PITCH_X, "end"),
            _ => (X0 + i as f32 * 15.0 * PITCH_X, "middle"),
        };
        time_label(&mut svg, x, bottom + 22.0, anchor, start + (end - start) * i / 4);
    }
    svg + "</svg>"
}

/// Une courbe et son aire, interrompues là où il manque des mesures.
fn series(svg: &mut String, class: &str, x0: f32, width: f32, base: f32, ys: &[Option<f32>]) {
    let step = width / (ys.len().max(2) - 1) as f32;
    let (mut line, mut area) = (String::new(), String::new());
    let mut previous: Option<f32> = None;
    for (i, y) in ys.iter().enumerate() {
        let x = x0 + i as f32 * step;
        match (previous, y) {
            (None, Some(y)) => {
                let _ = write!(line, "M{x:.1} {y:.1}");
                let _ = write!(area, "M{x:.1} {base}V{y:.1}");
            }
            (Some(_), Some(y)) => {
                let _ = write!(line, "L{x:.1} {y:.1}");
                let _ = write!(area, "L{x:.1} {y:.1}");
            }
            (Some(_), None) => {
                let _ = write!(area, "V{base}z");
            }
            (None, None) => {}
        }
        if y.is_some() || previous.is_some() {
            previous = y.map(|_| x);
        }
    }
    if previous.is_some() {
        let _ = write!(area, "V{base}z");
    }
    let _ = write!(
        svg,
        r#"<path class="area {class}" d="{area}"/><path class="line {class}" d="{line}"/>"#
    );
    if let Some(Some(y)) = ys.last() {
        let _ = write!(svg, r#"<circle class="dot {class}" cx="{}" cy="{y:.1}" r="5"/>"#, x0 + width);
    }
}

fn grid_line(svg: &mut String, x0: f32, width: f32, y: f32, zero: bool, label: &str) {
    let _ = write!(
        svg,
        r#"<path class="{}" d="M{x0} {y}h{width}"/><text x="{}" y="{}" text-anchor="end">{label}</text>"#,
        if zero { "grid zero" } else { "grid" },
        x0 - 8.0,
        y + 4.0
    );
}

fn time_axis(svg: &mut String, columns: &[Bucket], x0: f32, width: f32, y: f32) {
    let (start, end) = (columns.first().map_or(0, |c| c.start), range_end(columns));
    time_label(svg, x0, y, "start", start);
    time_label(svg, x0 + width / 2.0, y, "middle", start + (end - start) / 2);
    time_label(svg, x0 + width, y, "end", end);
}

/// Plus petit pas « rond » (1, 2 ou 5 × 10ⁿ) supérieur ou égal à `value`, minimum 1.
fn nice_step(value: f32) -> f32 {
    let mut power = 1.0;
    loop {
        for factor in [1.0, 2.0, 5.0] {
            if factor * power >= value || power >= 1e9 {
                return factor * power;
            }
        }
        power *= 10.0;
    }
}

/// `width` : largeur totale ; `tick` : hauteur d'une graduation (520 et 40 sur la maquette).
pub fn network(columns: &[Bucket], live: &Live, width: f32, tick: f32) -> String {
    const X0: f32 = 36.0;
    let plot = width - 116.0;
    let zero = 30.0 + 2.0 * tick;
    let peak = |f: fn(&Bucket) -> Option<f32>| columns.iter().filter_map(f).fold(0.0, f32::max);
    // Deux graduations vers le haut (réception), une vers le bas (envoi).
    let step = nice_step((peak(Bucket::rx) / 2.0).max(peak(Bucket::tx)));
    let scale = tick / step;

    let mut svg = format!(
        r#"<svg viewBox="0 0 {width} {}" role="img" aria-label="Débit réseau"><text x="0" y="14">Mb/s</text>"#,
        zero + tick + 52.0
    );
    for (offset, value) in [(-2.0, 2.0), (-1.0, 1.0), (0.0, 0.0), (1.0, 1.0)] {
        grid_line(&mut svg, X0, plot, zero + offset * tick, value == 0.0, &format!("{:.0}", value * step));
    }
    let rx: Vec<_> = columns.iter().map(|c| c.rx().map(|v| zero - v * scale)).collect();
    let tx: Vec<_> = columns.iter().map(|c| c.tx().map(|v| zero + v * scale)).collect();
    series(&mut svg, "rx", X0, plot, zero, &rx);
    series(&mut svg, "tx", X0, plot, zero, &tx);
    let label_y = |ys: &[Option<f32>]| ys.last().copied().flatten().unwrap_or(zero) + 4.5;
    let _ = write!(
        svg,
        r#"<text class="strong value" x="{0}" y="{1:.1}">{2} Mb/s</text><text class="strong value" x="{0}" y="{3:.1}">{4} Mb/s</text>"#,
        X0 + plot + 12.0,
        label_y(&rx).min(zero - 3.0),
        decimal(live.rx as f64),
        label_y(&tx).max(zero + 14.0),
        decimal(live.tx as f64),
    );
    time_axis(&mut svg, columns, X0, plot, zero + tick + 48.0);
    svg + "</svg>"
}

pub fn temperatures(metrics: &Metrics, now: u64) -> String {
    let x = |celsius: f32| 84.0 + (celsius.clamp(20.0, 105.0) - 20.0) * 2.6;
    let sensors = &metrics.live.sensors;
    let bottom = 8.0 + 38.0 * sensors.len() as f32;
    let mut svg = format!(
        r#"<svg viewBox="0 0 344 {}" role="img" aria-label="Températures">"#,
        bottom + 30.0
    );
    for (celsius, label) in [(20.0, "20"), (60.0, "60"), (100.0, "100 °C")] {
        let _ = write!(
            svg,
            r#"<path class="grid" d="M{0} 6V{bottom}"/><text x="{0}" y="{1}" text-anchor="middle">{label}</text>"#,
            x(celsius),
            bottom + 26.0
        );
    }
    for (i, sensor) in sensors.iter().enumerate() {
        let y = 24.0 + 38.0 * i as f32;
        let _ = write!(svg, r#"<text class="value" x="0" y="{}">{}</text>"#, y + 4.5, sensor.name);
        if let Some((min, max)) = metrics.sensor_range(sensor.name, now) {
            let _ = write!(
                svg,
                r#"<rect class="range" x="{:.1}" y="{}" width="{:.1}" height="6" rx="3"/>"#,
                x(min) - 3.0,
                y - 3.0,
                x(max) - x(min) + 6.0
            );
        }
        if let Some(limit) = sensor.limit {
            let _ = write!(
                svg,
                r#"<rect class="limit" x="{:.1}" y="{}" width="2" height="16"/>"#,
                x(limit) - 1.0,
                y - 8.0
            );
        }
        let _ = write!(
            svg,
            r#"<circle class="dot now" cx="{:.1}" cy="{y}" r="7"/><text class="strong value" x="344" y="{}" text-anchor="end">{:.0} °C</text>"#,
            x(sensor.value),
            y + 4.5,
            sensor.value
        );
    }
    svg + "</svg>"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_round() {
        assert_eq!(nice_step(0.0), 1.0);
        assert_eq!(nice_step(150.0), 200.0);
        assert_eq!(nice_step(201.0), 500.0);
        assert!(nice_step(f32::INFINITY).is_finite());
    }

    #[test]
    fn series_breaks_on_gaps() {
        let mut svg = String::new();
        series(&mut svg, "rx", 0.0, 30.0, 10.0, &[Some(1.0), None, Some(2.0), Some(3.0)]);
        assert!(svg.contains(r#"class="line rx" d="M0.0 1.0M20.0 2.0L30.0 3.0""#), "{svg}");
        assert!(svg.contains(r#"d="M0.0 10V1.0V10zM20.0 10V2.0L30.0 3.0V10z""#), "{svg}");
        assert!(svg.contains("circle"));
    }
}
