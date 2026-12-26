//! Stato dei dispositivi per la pagina `/plot`: un LED verde se il dispositivo ha mandato
//! dati di recente, rosso altrimenti. L'ultimo dato è l'ora di modifica del suo file
//! giornaliero (di oggi o di ieri, a cavallo della mezzanotte): vale anche subito dopo un
//! riavvio del server.
//!
//! Dopo i sensori c'è la scheda della temperatura esterna (OpenWeatherMap, `outdoor`), con
//! il nome della città al posto della versione e senza pressione.
//!
//! Sotto la lettura attuale ci sono la minima e la massima della giornata mostrata nel
//! grafico (oggi o un giorno passato), con l'ora in cui sono state misurate.
//!
//! Accanto al nome c'è la versione del firmware: il server ricorda da quale indirizzo arriva
//! ogni zona (`POST /data3`) e chiede `GET /version` al sensore ([`Registry`]).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Instant;

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime};
use tokio::sync::Mutex;

use crate::config::Zona;
use crate::plot::esc;
use crate::storage;

pub struct DeviceStatus {
    pub name: String,
    /// ultimo dato ricevuto
    pub last: Option<DateTime<Local>>,
    /// versione del firmware, se nota
    pub firmware: Option<Firmware>,
    /// ultima lettura valida (temperatura, pressione)
    pub reading: Option<Reading>,
    /// la pagina del sensore è raggiungibile attraverso il Pi (indirizzo noto)
    pub page: bool,
    /// giorno mostrato nel grafico, e la sua temperatura minima e massima (se ci sono dati)
    pub range_day: NaiveDate,
    pub range: Option<DayRange>,
    /// temperatura esterna da OpenWeatherMap (`name` è la città), non un sensore
    pub outdoor: bool,
}

/// Temperatura minima e massima di un giorno, con l'ora: la prima volta che è stata
/// raggiunta, come le annotazioni del grafico.
#[derive(Debug, PartialEq)]
pub struct DayRange {
    pub min: (NaiveDateTime, f64),
    pub max: (NaiveDateTime, f64),
}

impl DayRange {
    pub fn of(points: &[(NaiveDateTime, Option<f64>)]) -> Option<Self> {
        let mut valid = points.iter().filter_map(|(t, v)| v.map(|v| (*t, v)));
        let first = valid.next()?;
        let (min, max) = valid.fold((first, first), |(lo, hi), p| {
            (if p.1 < lo.1 { p } else { lo }, if p.1 > hi.1 { p } else { hi })
        });
        Some(DayRange { min, max })
    }
}

pub struct Reading {
    pub at: NaiveDateTime,
    pub temperature: f64,
    pub pressure: Option<f64>,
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

    /// Indirizzo HTTP del sensore della zona, se ha già mandato un dato.
    pub async fn address(&self, id: &str) -> Option<SocketAddr> {
        self.entries.lock().await.get(id).map(|e| SocketAddr::new(e.ip, self.port))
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

/// Quando è arrivato l'ultimo dato della zona: ora di modifica del suo file di oggi o di ieri.
pub fn last_data(data_dir: &Path, luogo: &str, now: DateTime<Local>) -> Option<DateTime<Local>> {
    [now, now - Duration::days(1)]
        .iter()
        .filter_map(|day| std::fs::metadata(storage::day_file_path(data_dir, luogo, day)).ok())
        .filter_map(|m| m.modified().ok())
        .map(DateTime::<Local>::from)
        .max()
}

/// Stato attuale delle zone, più minima e massima del giorno `day` (quello del grafico).
pub fn status(data_dir: &Path, zones: &[Zona], now: DateTime<Local>, day: DateTime<Local>) -> Vec<DeviceStatus> {
    zones
        .iter()
        .map(|z| {
            let days = [now, now - Duration::days(1)];
            let last = last_data(data_dir, &z.luogo, now);
            // ultima lettura valida: nel file di oggi, altrimenti in quello di ieri
            let reading = days.iter().find_map(|day| {
                let file = storage::read_day_file(&storage::day_file_path(data_dir, &z.luogo, day)).ok()??;
                let last_valid = |col: &str| file.series(col)?.into_iter().rev().find_map(|(t, v)| v.map(|v| (t, v)));
                let (t, temperature) = last_valid(&z.colonna)?;
                let pressure = z.pressione.as_deref().and_then(last_valid).map(|(_, p)| p);
                Some(Reading { at: t, temperature, pressure })
            });
            let range = storage::read_day_file(&storage::day_file_path(data_dir, &z.luogo, &day))
                .ok()
                .flatten()
                .and_then(|f| f.series(&z.colonna))
                .and_then(|points| DayRange::of(&points));
            DeviceStatus {
                name: z.luogo.clone(),
                last,
                firmware: None,
                reading,
                page: false,
                range_day: day.date_naive(),
                range,
                outdoor: false,
            }
        })
        .collect()
}

/// Colonna accanto al grafico: una scheda per sensore (LED, nome, versione del firmware,
/// temperatura e pressione attuali), poi la versione del programma sul Raspberry Pi.
/// Il tooltip della scheda dice a quando risale l'ultimo dato.
pub fn html(list: &[DeviceStatus], now: DateTime<Local>, window: Duration, server_version: &str) -> String {
    let mut h = String::from(r#"<aside class="devices">"#);
    for d in list {
        let online = d.online(now, window);
        let title = match d.last {
            Some(t) if t.date_naive() == now.date_naive() => format!("ultimo dato alle {}", t.format("%H:%M")),
            Some(t) => format!("ultimo dato il {}", t.format("%d/%m alle %H:%M")),
            None => "nessun dato da ieri".to_string(),
        };
        let (class, state) = if online { ("on", "connesso") } else { ("off", "non connesso") };
        let version = match &d.firmware {
            _ if d.outdoor => format!(r#"<span class="ver">{}</span>"#, esc(&d.name)),
            Some(Firmware::Version(v)) => format!(r#"<span class="ver">{}</span>"#, esc(v)),
            Some(Firmware::Old) => r#"<span class="ver">NodeMCU</span>"#.to_string(),
            None => String::new(),
        };
        let values = match &d.reading {
            Some(r) => {
                let pressure = match r.pressure {
                    _ if d.outdoor => String::new(),
                    Some(p) => format!(r#"<div class="press">{p:.1} hPa</div>"#),
                    None => r#"<div class="press">– hPa</div>"#.to_string(),
                };
                let when = if r.at.date() == now.date_naive() {
                    format!("alle {}", r.at.format("%H:%M"))
                } else {
                    format!("il {}", r.at.format("%d/%m alle %H:%M"))
                };
                format!(
                    r#"<div class="temp">{:.1} °C</div>{pressure}<div class="when">{when}</div>"#,
                    r.temperature
                )
            }
            None if d.outdoor => r#"<div class="temp none">– °C</div>"#.to_string(),
            None => r#"<div class="temp none">– °C</div><div class="press">– hPa</div>"#.to_string(),
        };
        let range = range_html(d, now.date_naive());
        let link = if d.page {
            format!(r#"<a class="page" href="/sensore/{0}/">pagina del sensore ›</a>"#, esc(&d.name))
        } else {
            String::new()
        };
        h.push_str(&format!(
            r#"<div class="device{}" title="{state} ({title})"><div class="name"><span class="led {class}"></span>{}{version}</div>{values}{range}{link}</div>"#,
            if online { "" } else { " stale" },
            if d.outdoor { "Esterno".to_string() } else { esc(&d.name) }
        ));
    }
    h.push_str(&format!(r#"<div class="server">Raspberry Pi <span class="ver">{}</span></div>"#, esc(server_version)));
    h.push_str("</aside>");
    h
}

/// Minima e massima del giorno del grafico: "oggi", "ieri" o la data.
fn range_html(d: &DeviceStatus, today: NaiveDate) -> String {
    let day = match (today - d.range_day).num_days() {
        0 => "oggi".to_string(),
        1 => "ieri".to_string(),
        _ => d.range_day.format("%d/%m/%Y").to_string(),
    };
    match &d.range {
        Some(r) => format!(
            r#"<div class="range"><div class="rday">min / max {day}</div><div><span class="lo">▼ {:.1} °C</span> <span class="at">{}</span></div><div><span class="hi">▲ {:.1} °C</span> <span class="at">{}</span></div></div>"#,
            r.min.1,
            r.min.0.format("%H:%M"),
            r.max.1,
            r.max.0.format("%H:%M")
        ),
        None => format!(r#"<div class="range"><div class="rday">min / max {day}</div><div class="at">nessun dato</div></div>"#),
    }
}

/// Stile della pagina: grafico a sinistra e schede dei sensori a destra; su uno schermo
/// stretto (telefono) le schede vanno sopra il grafico, in riga.
pub const CSS: &str = ".layout{display:flex;gap:14px;align-items:flex-start}\
.charts{flex:1 1 auto;min-width:0}\
.devices{flex:0 0 190px;display:flex;flex-direction:column;gap:10px;margin-top:8px}\
.device{border:1px solid var(--border);border-radius:10px;padding:8px 12px;background:var(--card)}\
.device.stale .temp,.device.stale .press{color:var(--muted)}\
.name{display:flex;align-items:center;gap:7px;font-size:1.05em;font-weight:600}\
.led{width:13px;height:13px;border-radius:50%;display:inline-block;flex:none}\
.led.on{background:#1fb141;box-shadow:0 0 6px #1fb141aa}\
.led.off{background:#d9281e;box-shadow:0 0 6px #d9281eaa}\
.ver{font-size:.75em;color:var(--muted);font-weight:normal;margin-left:auto}\
.temp{font-size:1.9em;font-weight:600;margin-top:4px;font-variant-numeric:tabular-nums}\
.press{color:var(--soft);font-variant-numeric:tabular-nums}.when{font-size:.8em;color:var(--muted);margin-top:2px}\
.server{font-size:.9em;color:var(--muted);text-align:right}\
.range{margin-top:6px;padding-top:5px;border-top:1px solid var(--border);font-variant-numeric:tabular-nums}\
.rday{font-size:.75em;color:var(--muted);text-transform:uppercase;letter-spacing:.03em}\
.lo{color:#2b7bd6;font-weight:600}.hi{color:#d9481e;font-weight:600}.at{font-size:.85em;color:var(--muted)}\
.page{display:inline-block;margin-top:5px;font-size:.85em;color:var(--link);text-decoration:none}\
@media (max-width:760px){.layout{flex-direction:column-reverse;align-items:stretch}\
.devices{flex-direction:row;flex-wrap:wrap;flex-basis:auto;width:100%}\
.device{flex:1 1 140px}.temp{font-size:1.5em}.server{width:100%}}";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn green_when_recent_red_when_old_or_missing() {
        let dir = std::env::temp_dir().join(format!("cronotermo-devices-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let now = Local::now();
        // l'ultima riga ha valori mancanti: conta l'ultima lettura valida
        let day = now.format("%Y/%m/%d");
        std::fs::write(
            storage::day_file_path(&dir, "Cantina", &now),
            format!("1,11618,27651,Data\n45.0,21.53,1006.24,{day} 09:00\n45.1,nan,nan,{day} 09:01\n"),
        )
        .unwrap();
        let zona = |l: &str, c: &str, p: &str| Zona { luogo: l.into(), colonna: c.into(), pressione: Some(p.into()) };
        let zones = vec![zona("Cantina", "11618", "27651"), zona("Palestra", "2", "3")];
        let mut list = status(&dir, &zones, now, now);
        list[0].firmware = Some(Firmware::Version("0.1.9".into()));
        list[0].page = true;
        list[1].firmware = Some(Firmware::Old);
        let window = Duration::minutes(5);
        assert!(list[0].online(now, window));
        assert!(!list[1].online(now, window));
        // stesso file, ma visto 10 minuti dopo: non più connesso
        assert!(!list[0].online(now + Duration::minutes(10), window));
        let h = html(&list, now, window, "0.1.12");
        assert!(h.contains(r#"<span class="led on"></span>Cantina<span class="ver">0.1.9</span>"#));
        assert!(h.contains(r#"<div class="temp">21.5 °C</div><div class="press">1006.2 hPa</div><div class="when">alle 09:00</div>"#));
        assert!(h.contains(r#"<a class="page" href="/sensore/Cantina/">pagina del sensore ›</a>"#));
        assert_eq!(h.matches("pagina del sensore").count(), 1);
        assert!(h.contains(r#"<span class="led off"></span>Palestra<span class="ver">NodeMCU</span>"#));
        assert!(h.contains(r#"<div class="temp none">– °C</div>"#));
        assert!(h.contains(r#"Raspberry Pi <span class="ver">0.1.12</span>"#));
        assert!(h.contains("nessun dato da ieri"));
        // minima e massima di oggi (la riga senza valori non conta); Palestra senza dati
        assert!(h.contains(r#"<span class="lo">▼ 21.5 °C</span> <span class="at">09:00</span>"#));
        assert!(h.contains(r#"<span class="hi">▲ 21.5 °C</span> <span class="at">09:00</span>"#));
        assert!(h.contains(r#"min / max oggi</div><div class="at">nessun dato</div>"#));
        // un giorno passato: la data al posto di "oggi"
        let past = status(&dir, &zones, now, now - Duration::days(3));
        assert!(past[0].range.is_none());
        let label = (now - Duration::days(3)).format("min / max %d/%m/%Y").to_string();
        assert!(html(&past, now, window, "x").contains(&label));
        // temperatura esterna: "Esterno" con la città, senza pressione
        std::fs::write(
            storage::day_file_path(&dir, "Torino", &now),
            format!("1,Data\n5.79,{day} 06:10\n6.7,{day} 09:00\n"),
        )
        .unwrap();
        let city = Zona { luogo: "Torino".into(), colonna: "1".into(), pressione: None };
        let mut ext = status(&dir, &[city], now, now);
        ext[0].outdoor = true;
        let h = html(&ext, now, window, "x");
        assert!(h.contains(r#"<span class="led on"></span>Esterno<span class="ver">Torino</span>"#));
        assert!(h.contains(r#"<div class="temp">6.7 °C</div><div class="when">alle 09:00</div>"#));
        assert!(h.contains(r#"<span class="lo">▼ 5.8 °C</span> <span class="at">06:10</span>"#));
        assert!(!h.contains("hPa"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn day_range_first_min_and_max() {
        let t = |m: u32| NaiveDate::from_ymd_opt(2026, 12, 26).unwrap().and_hms_opt(10, m, 0).unwrap();
        let points = vec![(t(0), Some(18.0)), (t(1), None), (t(2), Some(16.5)), (t(3), Some(19.2)), (t(4), Some(16.5))];
        let r = DayRange::of(&points).unwrap();
        assert_eq!(r.min, (t(2), 16.5));
        assert_eq!(r.max, (t(3), 19.2));
        assert_eq!(DayRange::of(&[(t(0), None)]), None);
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
