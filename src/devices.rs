//! Stato dei dispositivi per la pagina `/plot`: un LED verde se il dispositivo ha mandato
//! dati di recente, rosso altrimenti. L'ultimo dato è l'ora di modifica del suo file
//! giornaliero (di oggi o di ieri, a cavallo della mezzanotte): vale anche subito dopo un
//! riavvio del server.
//!
//! Accanto al nome c'è la versione del firmware: il server ricorda da quale indirizzo arriva
//! ogni zona (`POST /data3`) e chiede `GET /version` al sensore ([`Registry`]).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Instant;

use chrono::{DateTime, Duration, Local};
use tokio::sync::Mutex;

use crate::plot::esc;
use crate::storage;

pub struct DeviceStatus {
    pub name: String,
    /// ultimo dato ricevuto
    pub last: Option<DateTime<Local>>,
    /// versione del firmware, se nota
    pub firmware: Option<Firmware>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Firmware {
    /// firmware Rust: risponde a `/version` con "cronotermo-sensore <versione> ..."
    Version(String),
    /// risponde, ma non a `/version`: il vecchio firmware NodeMCU (ESP8266)
    Old,
}

/// Quanto vale una versione letta dal sensore prima di richiederla.
const VERSION_TTL: std::time::Duration = std::time::Duration::from_secs(300);

struct Entry {
    ip: IpAddr,
    firmware: Option<Firmware>,
    checked: Option<Instant>,
}

/// Indirizzo e versione del firmware di ogni zona, in memoria.
pub struct Registry {
    entries: Mutex<HashMap<String, Entry>>,
    /// porta HTTP dei sensori (80; un'altra solo per le prove)
    port: u16,
}

impl Registry {
    pub fn new(port: u16) -> Self {
        Registry { entries: Mutex::default(), port }
    }

    /// Un dato della zona `id` è arrivato da `ip`.
    pub async fn seen(&self, id: &str, ip: IpAddr) {
        let mut entries = self.entries.lock().await;
        match entries.get_mut(id) {
            Some(e) if e.ip == ip => {}
            // indirizzo nuovo (o prima volta): la versione va richiesta
            _ => {
                entries.insert(id.to_string(), Entry { ip, firmware: None, checked: None });
            }
        }
    }

    /// Versione del firmware delle zone `names`; quelle vecchie di più di 5 minuti vengono
    /// richieste ai sensori, in parallelo e con un timeout breve.
    pub async fn firmware(&self, client: &reqwest::Client, names: &[String]) -> HashMap<String, Firmware> {
        let stale: Vec<(String, IpAddr)> = {
            let entries = self.entries.lock().await;
            names
                .iter()
                .filter_map(|n| entries.get(n).map(|e| (n, e)))
                .filter(|(_, e)| e.checked.is_none_or(|t| t.elapsed() > VERSION_TTL))
                .map(|(n, e)| (n.clone(), e.ip))
                .collect()
        };
        let mut tasks = tokio::task::JoinSet::new();
        for (name, ip) in stale {
            let client = client.clone();
            let url = format!("http://{}/version", SocketAddr::new(ip, self.port));
            tasks.spawn(async move {
                let reply = client.get(url).send().await;
                let firmware = match reply {
                    Ok(r) if r.status().is_success() => {
                        r.text().await.ok().and_then(|t| parse_version(&t)).or(Some(Firmware::Old))
                    }
                    Ok(_) => Some(Firmware::Old),
                    Err(_) => None, // non raggiungibile: resta quella di prima
                };
                (name, ip, firmware)
            });
        }
        let answers = tasks.join_all().await;

        let mut entries = self.entries.lock().await;
        for (name, ip, firmware) in answers {
            if let Some(e) = entries.get_mut(&name).filter(|e| e.ip == ip) {
                e.checked = Some(Instant::now());
                if firmware.is_some() {
                    e.firmware = firmware;
                }
            }
        }
        names
            .iter()
            .filter_map(|n| entries.get(n).and_then(|e| e.firmware.clone()).map(|f| (n.clone(), f)))
            .collect()
    }
}

/// "cronotermo-sensore 0.1.9 Cantina Ota1 esp32 60" → 0.1.9
fn parse_version(text: &str) -> Option<Firmware> {
    let mut words = text.split_whitespace();
    (words.next()? == "cronotermo-sensore").then(|| words.next().map(|v| Firmware::Version(v.to_string())))?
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
            DeviceStatus { name: name.clone(), last, firmware: None }
        })
        .collect()
}

/// Riga di LED con il nome e la versione del firmware accanto; il tooltip dice a quando
/// risale l'ultimo dato. In fondo la versione del programma sul Raspberry Pi.
pub fn html(list: &[DeviceStatus], now: DateTime<Local>, window: Duration, server_version: &str) -> String {
    let mut h = String::from(r#"<div class="devices">"#);
    for d in list {
        let online = d.online(now, window);
        let title = match d.last {
            Some(t) if t.date_naive() == now.date_naive() => format!("ultimo dato alle {}", t.format("%H:%M")),
            Some(t) => format!("ultimo dato il {}", t.format("%d/%m alle %H:%M")),
            None => "nessun dato da ieri".to_string(),
        };
        let (class, state) = if online { ("on", "connesso") } else { ("off", "non connesso") };
        let version = match &d.firmware {
            Some(Firmware::Version(v)) => format!(r#"<span class="ver">{}</span>"#, esc(v)),
            Some(Firmware::Old) => r#"<span class="ver">NodeMCU</span>"#.to_string(),
            None => String::new(),
        };
        h.push_str(&format!(
            r#"<span class="device" title="{} ({title})"><span class="led {class}"></span>{}{version}</span>"#,
            state,
            esc(&d.name)
        ));
    }
    h.push_str(&format!(r#"<span class="device server">Raspberry Pi<span class="ver">{}</span></span>"#, esc(server_version)));
    h.push_str("</div>");
    h
}

/// Stile dei LED, da mettere nello `<style>` della pagina.
pub const CSS: &str = ".devices{display:flex;flex-wrap:wrap;gap:6px 22px;margin:10px 0 4px}\
.device{display:inline-flex;align-items:center;gap:7px;font-size:1.1em}\
.led{width:14px;height:14px;border-radius:50%;display:inline-block;flex:none}\
.led.on{background:#1fb141;box-shadow:0 0 6px #1fb141aa}\
.led.off{background:#d9281e;box-shadow:0 0 6px #d9281eaa}\
.ver{font-size:.75em;color:#777;margin-left:2px}.server{margin-left:auto;color:#555}";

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
        let mut list = status(&dir, &names, now);
        list[0].firmware = Some(Firmware::Version("0.1.9".into()));
        list[1].firmware = Some(Firmware::Old);
        let window = Duration::minutes(5);
        assert!(list[0].online(now, window));
        assert!(!list[1].online(now, window));
        // stesso file, ma visto 10 minuti dopo: non più connesso
        assert!(!list[0].online(now + Duration::minutes(10), window));
        let h = html(&list, now, window, "0.1.12");
        assert!(h.contains(r#"<span class="led on"></span>Cantina<span class="ver">0.1.9</span>"#));
        assert!(h.contains(r#"<span class="led off"></span>Palestra<span class="ver">NodeMCU</span>"#));
        assert!(h.contains(r#"Raspberry Pi<span class="ver">0.1.12</span>"#));
        assert!(h.contains("nessun dato da ieri"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn version_parsing() {
        assert_eq!(
            parse_version("cronotermo-sensore 0.1.9 Cantina Ota1 esp32 60\n"),
            Some(Firmware::Version("0.1.9".into()))
        );
        assert_eq!(parse_version("<html>"), None);
        assert_eq!(parse_version(""), None);
    }
}
