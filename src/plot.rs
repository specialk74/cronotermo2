//! Generatore SVG minimale che riproduce il grafico matplotlib del Python:
//! una linea per serie, tick orari, griglia maggiore/minore, etichette Y su entrambi i lati,
//! ultimo valore sul bordo destro e annotazioni di massimo e minimo.

use std::fmt::Write;

use chrono::{Duration, NaiveDateTime, Timelike};

/// Colori di default di matplotlib ("tab10").
const PALETTE: [&str; 10] = [
    "#1f77b4", "#ff7f0e", "#2ca02c", "#d62728", "#9467bd", "#8c564b", "#e377c2", "#7f7f7f", "#bcbd22", "#17becf",
];

pub struct Series {
    pub label: String,
    pub points: Vec<(NaiveDateTime, Option<f64>)>,
}

pub struct Chart {
    pub title: String,
    pub series: Vec<Series>,
    /// Ultimo valore / massimo / minimo.
    pub annotate: bool,
}

/// Bordo bianco attorno alle annotazioni, per leggerle sopra le linee.
const HALO: &str = r#"stroke="white" stroke-width="3" paint-order="stroke""#;

const ML: f64 = 70.0; // margini
const MR: f64 = 70.0;
const MT: f64 = 50.0;
const MB: f64 = 60.0;

impl Chart {
    pub fn to_svg(&self, width: f64, height: f64) -> String {
        let mut s = String::new();
        let _ = write!(
            s,
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" width="100%" font-family="DejaVu Sans, Helvetica, Arial, sans-serif" font-size="13">"#
        );
        let _ = write!(s, r#"<rect width="{width}" height="{height}" fill="white"/>"#);
        let _ = write!(
            s,
            r#"<text x="{}" y="30" text-anchor="middle" font-size="18">{}</text>"#,
            width / 2.0,
            esc(&self.title)
        );

        let all: Vec<(NaiveDateTime, f64)> = self
            .series
            .iter()
            .flat_map(|se| se.points.iter().filter_map(|(t, v)| v.map(|v| (*t, v))))
            .collect();
        if all.is_empty() {
            let _ = write!(
                s,
                r##"<text x="{}" y="{}" text-anchor="middle" fill="#888">Nessun dato</text></svg>"##,
                width / 2.0,
                height / 2.0
            );
            return s;
        }

        // Asse X: da inizio ora del primo campione a fine ora dell'ultimo.
        let tmin = all.iter().map(|p| p.0).min().unwrap();
        let tmax = all.iter().map(|p| p.0).max().unwrap();
        let x0 = floor_hour(tmin);
        let mut x1 = floor_hour(tmax);
        if x1 < tmax || x1 == x0 {
            x1 += Duration::hours(1);
        }
        // Asse Y: margine per le annotazioni di max/min (±0.3 nel Python).
        let vmin = all.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let vmax = all.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        let pad: f64 = if self.annotate { 0.6_f64 } else { 0.0 };
        let pad = pad.max((vmax - vmin) * 0.05).max(0.5);
        let (step, ylo, yhi) = nice_range(vmin - pad, vmax + pad);

        let pw = width - ML - MR;
        let ph = height - MT - MB;
        let span = (x1 - x0).num_seconds() as f64;
        let px = |t: NaiveDateTime| ML + (t - x0).num_seconds() as f64 / span * pw;
        let py = |v: f64| MT + (yhi - v) / (yhi - ylo) * ph;

        // Griglia minore Y (5 per intervallo) e X (4 per ora, cioè ogni 15 minuti).
        let mut grid = String::new();
        let minor = step / 5.0;
        let mut v = ylo;
        while v <= yhi + 1e-9 {
            let y = py(v);
            let _ = write!(grid, "M{ML} {y:.1}H{:.1}", ML + pw);
            v += minor;
        }
        let mut t = x0;
        while t <= x1 {
            let x = px(t);
            let _ = write!(grid, "M{x:.1} {MT}V{:.1}", MT + ph);
            t += Duration::minutes(15);
        }
        let _ = write!(s, r##"<path d="{grid}" stroke="#b0b0b0" stroke-opacity="0.2" stroke-width="1"/>"##);

        // Griglia maggiore + etichette.
        let mut grid = String::new();
        let n = ((yhi - ylo) / step).round() as i64;
        let decimals = (0..6).find(|d| ((step * 10f64.powi(*d as i32)).fract()).abs() < 1e-6).unwrap_or(2);
        for i in 0..=n {
            let v = ylo + i as f64 * step;
            let y = py(v);
            let _ = write!(grid, "M{ML} {y:.1}H{:.1}", ML + pw);
            let label = format!("{v:.decimals$}");
            let _ = write!(s, r#"<text x="{}" y="{:.1}" text-anchor="end" dy="4">{label}</text>"#, ML - 8.0, y);
            let _ = write!(s, r#"<text x="{}" y="{:.1}" dy="4">{label}</text>"#, ML + pw + 8.0, y);
        }
        let hours = (x1 - x0).num_hours();
        let every = if hours > 48 { 6 } else if hours > 24 { 2 } else { 1 };
        let mut t = x0;
        while t <= x1 {
            let x = px(t);
            let _ = write!(grid, "M{x:.1} {MT}V{:.1}", MT + ph);
            if t.hour().is_multiple_of(every) {
                let ty = MT + ph + 18.0;
                let _ = write!(
                    s,
                    r#"<text x="{x:.1}" y="{ty:.1}" text-anchor="end" transform="rotate(-30 {x:.1} {ty:.1})">{:02}</text>"#,
                    t.hour()
                );
            }
            t += Duration::hours(1);
        }
        let _ = write!(s, r##"<path d="{grid}" stroke="#b0b0b0" stroke-width="1"/>"##);
        let _ = write!(
            s,
            r##"<rect x="{ML}" y="{MT}" width="{pw}" height="{ph}" fill="none" stroke="#000" stroke-width="1"/>"##
        );

        // Serie.
        let mut ann = String::new();
        for (i, se) in self.series.iter().enumerate() {
            let color = PALETTE[i % PALETTE.len()];
            let mut d = String::new();
            let mut pen_down = false;
            for (t, v) in &se.points {
                match v {
                    Some(v) => {
                        let _ = write!(d, "{}{:.1} {:.1}", if pen_down { "L" } else { "M" }, px(*t), py(*v));
                        pen_down = true;
                    }
                    None => pen_down = false,
                }
            }
            let _ = write!(
                s,
                r#"<path d="{d}" fill="none" stroke="{color}" stroke-width="1.5" stroke-linejoin="round"/>"#
            );

            let valid: Vec<(NaiveDateTime, f64)> = se.points.iter().filter_map(|(t, v)| v.map(|v| (*t, v))).collect();
            if !self.annotate || valid.is_empty() {
                continue;
            }
            let last = valid.last().unwrap().1;
            let _ = write!(ann, r#"<text x="{:.1}" y="{:.1}" dy="4" fill="{color}" {HALO}>{last:.2}</text>"#, ML + pw - 45.0, py(last));
            // Primo massimo / primo minimo, come np.argmax / np.argmin.
            let (tmx, vmx) = valid.iter().fold(valid[0], |a, b| if b.1 > a.1 { *b } else { a });
            let (tmn, vmn) = valid.iter().fold(valid[0], |a, b| if b.1 < a.1 { *b } else { a });
            let _ = write!(
                ann,
                r#"<text x="{:.1}" y="{:.1}" text-anchor="end" dy="10" fill="{color}" {HALO}>{vmx:.2}</text>"#,
                px(tmx),
                py(vmx + 0.3)
            );
            let _ = write!(
                ann,
                r#"<text x="{:.1}" y="{:.1}" text-anchor="end" dy="10" fill="{color}" {HALO}>{vmn:.2}</text>"#,
                px(tmn),
                py(vmn - 0.3)
            );
        }
        s.push_str(&ann);

        // Legenda in alto a sinistra.
        let lh = 20.0;
        let lw = 20.0 + 8.5 * self.series.iter().map(|se| se.label.chars().count()).max().unwrap_or(0) as f64 + 40.0;
        let _ = write!(
            s,
            r##"<rect x="{}" y="{}" width="{lw}" height="{}" fill="white" fill-opacity="0.8" stroke="#ccc" rx="3"/>"##,
            ML + 10.0,
            MT + 10.0,
            lh * self.series.len() as f64 + 10.0
        );
        for (i, se) in self.series.iter().enumerate() {
            let y = MT + 25.0 + i as f64 * lh;
            let color = PALETTE[i % PALETTE.len()];
            let _ = write!(
                s,
                r#"<path d="M{} {y}h28" stroke="{color}" stroke-width="2"/><text x="{}" y="{y}" dy="4">{}</text>"#,
                ML + 18.0,
                ML + 54.0,
                esc(&se.label)
            );
        }

        s.push_str("</svg>");
        s
    }
}

fn floor_hour(t: NaiveDateTime) -> NaiveDateTime {
    t.date().and_hms_opt(t.hour(), 0, 0).unwrap()
}

/// Passo "tondo" (1, 2, 2.5, 5 × 10^k) per circa 8 intervalli.
fn nice_range(lo: f64, hi: f64) -> (f64, f64, f64) {
    let raw = (hi - lo).max(1e-6) / 8.0;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw)
        .unwrap();
    ((step), (lo / step).floor() * step, (hi / step).ceil() * step)
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice() {
        let (step, lo, hi) = nice_range(1.3, 22.7);
        assert_eq!(step, 5.0);
        assert_eq!((lo, hi), (0.0, 25.0));
    }

    #[test]
    fn renders_with_gaps_and_empty() {
        let t = NaiveDateTime::parse_from_str("2026-12-03 10:00:00", "%Y-%m-%d %H:%M:%S").unwrap();
        let c = Chart {
            title: "T".into(),
            series: vec![Series {
                label: "A<b>".into(),
                points: vec![(t, Some(1.0)), (t + Duration::minutes(1), None), (t + Duration::minutes(2), Some(2.0))],
            }],
            annotate: true,
        };
        let svg = c.to_svg(800.0, 400.0);
        assert!(svg.contains("A&lt;b&gt;"));
        // il valore mancante spezza la linea: due tratti, cioè due "M" nel path della serie
        let line = svg.split("<path d=\"").find(|p| p.contains("stroke-width=\"1.5\"")).unwrap();
        assert_eq!(line.split('"').next().unwrap().matches('M').count(), 2);
        let empty = Chart { title: "E".into(), series: vec![], annotate: true }.to_svg(800.0, 400.0);
        assert!(empty.contains("Nessun dato"));
    }
}
