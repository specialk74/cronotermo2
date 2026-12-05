//! Stato dei dispositivi per la pagina `/plot`: un LED verde se il dispositivo ha mandato
//! dati di recente, rosso altrimenti. L'ultimo dato è l'ora di modifica del suo file
//! giornaliero (di oggi o di ieri, a cavallo della mezzanotte): vale anche subito dopo un
//! riavvio del server.

use std::path::Path;

use chrono::{DateTime, Duration, Local};

use crate::plot::esc;
use crate::storage;

pub struct DeviceStatus {
    pub name: String,
    /// ultimo dato ricevuto
    pub last: Option<DateTime<Local>>,
}

impl DeviceStatus {
    pub fn online(&self, now: DateTime<Local>, window: Duration) -> bool {
        self.last.is_some_and(|t| now - t <= window)
    }
}

pub fn status(data_dir: &Path, names: &[String], now: DateTime<Local>) -> Vec<DeviceStatus> {
    names
        .iter()
        .map(|name| {
            let last = [now, now - Duration::days(1)]
                .iter()
                .filter_map(|day| std::fs::metadata(storage::day_file_path(data_dir, name, day)).ok())
                .filter_map(|m| m.modified().ok())
                .map(DateTime::<Local>::from)
                .max();
            DeviceStatus { name: name.clone(), last }
        })
        .collect()
}

/// Riga di LED con il nome accanto; il tooltip dice a quando risale l'ultimo dato.
pub fn html(list: &[DeviceStatus], now: DateTime<Local>, window: Duration) -> String {
    let mut h = String::from(r#"<div class="devices">"#);
    for d in list {
        let online = d.online(now, window);
        let title = match d.last {
            Some(t) if t.date_naive() == now.date_naive() => format!("ultimo dato alle {}", t.format("%H:%M")),
            Some(t) => format!("ultimo dato il {}", t.format("%d/%m alle %H:%M")),
            None => "nessun dato da ieri".to_string(),
        };
        let (class, state) = if online { ("on", "connesso") } else { ("off", "non connesso") };
        h.push_str(&format!(
            r#"<span class="device" title="{} ({title})"><span class="led {class}"></span>{}</span>"#,
            state,
            esc(&d.name)
        ));
    }
    h.push_str("</div>");
    h
}

/// Stile dei LED, da mettere nello `<style>` della pagina.
pub const CSS: &str = ".devices{display:flex;flex-wrap:wrap;gap:6px 22px;margin:10px 0 4px}\
.device{display:inline-flex;align-items:center;gap:7px;font-size:1.1em}\
.led{width:14px;height:14px;border-radius:50%;display:inline-block;flex:none}\
.led.on{background:#1fb141;box-shadow:0 0 6px #1fb141aa}\
.led.off{background:#d9281e;box-shadow:0 0 6px #d9281eaa}";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn green_when_recent_red_when_old_or_missing() {
        let dir = std::env::temp_dir().join(format!("cronotermo-devices-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let now = Local::now();
        std::fs::write(storage::day_file_path(&dir, "Cantina", &now), "x").unwrap();
        let names = vec!["Cantina".to_string(), "Palestra".to_string()];
        let list = status(&dir, &names, now);
        let window = Duration::minutes(5);
        assert!(list[0].online(now, window));
        assert!(!list[1].online(now, window));
        // stesso file, ma visto 10 minuti dopo: non più connesso
        assert!(!list[0].online(now + Duration::minutes(10), window));
        let h = html(&list, now, window);
        assert!(h.contains(r#"<span class="led on"></span>Cantina"#));
        assert!(h.contains(r#"<span class="led off"></span>Palestra"#));
        assert!(h.contains("nessun dato da ieri"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
