//! Avviso su Telegram quando un sensore smette di mandare dati da più di `ALERT_MINUTES`
//! (default 30), e di nuovo quando ricomincia. Nato dal blackout del 23/12/2026: la Cantina
//! è rimasta muta per tre giorni senza che nessuno se ne accorgesse.
//!
//! Avvisa solo dei cambiamenti: un sensore già fermo quando il server parte (per esempio
//! uno spento da mesi) non manda messaggi finché non torna e si ferma di nuovo.
//! Se Telegram non risponde (internet assente dopo un blackout) riprova ogni minuto.
//!
//! Token e chat: `TELEGRAM_TOKEN` e `TELEGRAM_CHAT_ID` nel file indicato da
//! `TELEGRAM_CONFIG` (lo stesso config.ini di update-sensors.sh). Se la variabile manca si
//! legge `TELEGRAM_CONFIG=` da `update.env` nella cartella di lavoro, cioè la stessa
//! configurazione degli script di aggiornamento.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Duration, Local};

use crate::AppState;
use crate::devices;

#[derive(Clone)]
pub struct Telegram {
    token: String,
    chat: String,
}

impl Telegram {
    /// Dalla configurazione (vedi l'intestazione del modulo); `None` se non c'è.
    pub fn from_env() -> Option<Self> {
        let path = std::env::var_os("TELEGRAM_CONFIG").map(PathBuf::from).or_else(|| {
            let env = std::fs::read_to_string("update.env").ok()?;
            value(&env, "TELEGRAM_CONFIG").map(PathBuf::from)
        })?;
        Self::from_file(&path)
    }

    fn from_file(path: &Path) -> Option<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("{}: {e}, avvisi Telegram disabilitati", path.display());
                return None;
            }
        };
        let token = value(&text, "TELEGRAM_TOKEN")?;
        let chat = value(&text, "TELEGRAM_CHAT_ID")?;
        Some(Telegram { token, chat })
    }

    async fn send(&self, client: &reqwest::Client, text: &str) -> Result<(), String> {
        let url = format!("https://api.telegram.org/bot{}/sendMessage", self.token);
        let reply = client
            .post(url)
            .json(&serde_json::json!({ "chat_id": self.chat, "text": text }))
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?; // l'URL contiene il token
        match reply.status() {
            s if s.is_success() => Ok(()),
            s => Err(format!("HTTP {s}")),
        }
    }
}

/// `KEY = valore` o `KEY: valore` (config.ini) oppure `KEY=valore` (update.env), prima occorrenza.
fn value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim_start().strip_prefix(key)?.trim_start();
        let v = rest.strip_prefix(['=', ':'])?.trim().trim_matches(['"', '\'']);
        (!v.is_empty()).then(|| v.to_string())
    })
}

#[derive(Debug, PartialEq)]
enum Zone {
    /// manda dati
    Ok,
    /// fermo dall'ultimo dato `since`; `notified`: l'avviso è partito (allora al ritorno se ne
    /// manda un altro)
    Down { since: Option<DateTime<Local>>, notified: bool },
}

/// Cosa fare per una zona, dato lo stato di prima e l'ultimo dato.
#[derive(Debug, PartialEq)]
enum Action {
    None,
    /// fermo da troppo: avvisare
    Stopped,
    /// è tornato dopo un avviso
    Back,
}

fn step(state: &Zone, last: Option<DateTime<Local>>, now: DateTime<Local>, limit: Duration) -> Action {
    let fresh = last.is_some_and(|t| now - t <= limit);
    match state {
        Zone::Ok if !fresh => Action::Stopped,
        Zone::Down { notified: true, .. } if fresh => Action::Back,
        _ => Action::None,
    }
}

fn since_text(t: Option<DateTime<Local>>, now: DateTime<Local>) -> String {
    match t {
        Some(t) if t.date_naive() == now.date_naive() => format!("dalle {}", t.format("%H:%M")),
        Some(t) => format!("dal {}", t.format("%d/%m alle %H:%M")),
        None => "da più di un giorno".to_string(),
    }
}

pub async fn run(state: Arc<AppState>, telegram: Telegram, limit: Duration) {
    tracing::info!("avvisi Telegram: sensore fermo da più di {} min", limit.num_minutes());
    let client = match reqwest::Client::builder().timeout(std::time::Duration::from_secs(20)).build() {
        Ok(c) => c,
        Err(e) => return tracing::warn!("avvisi Telegram disabilitati: {e}"),
    };
    let data_dir = state.config.data_dir.clone();
    let zones: Vec<String> = state.config.devices().into_iter().map(|z| z.luogo).collect();

    // all'avvio: quelli già fermi restano zitti
    let now = Local::now();
    let mut states: HashMap<String, Zone> = zones
        .iter()
        .map(|z| {
            let last = devices::last_data(&data_dir, z, now);
            let st = if last.is_some_and(|t| now - t <= limit) {
                Zone::Ok
            } else {
                Zone::Down { since: last, notified: false }
            };
            (z.clone(), st)
        })
        .collect();

    let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
    loop {
        tick.tick().await;
        let now = Local::now();
        for z in &zones {
            let last = devices::last_data(&data_dir, z, now);
            let st = states.get_mut(z).expect("zona nota");
            let text = match step(st, last, now, limit) {
                Action::None => {
                    // tornato senza che fosse partito un avviso: di nuovo sorvegliato
                    if matches!(st, Zone::Down { notified: false, .. }) && last.is_some_and(|t| now - t <= limit) {
                        *st = Zone::Ok;
                    }
                    continue;
                }
                Action::Stopped => format!(
                    "⚠️ Cronotermo: il sensore {z} non manda dati {}. Se non torna, spegnilo e riaccendilo.",
                    since_text(last, now)
                ),
                Action::Back => {
                    let since = match st {
                        Zone::Down { since, .. } => *since,
                        Zone::Ok => None,
                    };
                    format!("✅ Cronotermo: il sensore {z} manda di nuovo dati (era fermo {}).", since_text(since, now))
                }
            };
            match telegram.send(&client, &text).await {
                Ok(()) => {
                    tracing::info!("Telegram: {text}");
                    *st = match st {
                        Zone::Ok => Zone::Down { since: last, notified: true },
                        Zone::Down { .. } => Zone::Ok,
                    };
                }
                // riprova al prossimo giro
                Err(e) => tracing::warn!("Telegram non raggiunto ({e}): {text}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_config_ini_and_update_env() {
        let ini = "[DEFAULT]\nTELEGRAM_TOKEN = 123:abc\nTELEGRAM_CHAT_ID: -42\nTELEGRAM_TOKEN_OLD = x\n";
        assert_eq!(value(ini, "TELEGRAM_TOKEN").as_deref(), Some("123:abc"));
        assert_eq!(value(ini, "TELEGRAM_CHAT_ID").as_deref(), Some("-42"));
        let env = "#TELEGRAM_CONFIG=/vecchio\nTELEGRAM_CONFIG=\"/home/pi/x.ini\"\n";
        assert_eq!(value(env, "TELEGRAM_CONFIG").as_deref(), Some("/home/pi/x.ini"));
        assert_eq!(value("TELEGRAM_CONFIG=\n", "TELEGRAM_CONFIG"), None);
    }

    #[test]
    fn alerts_only_on_changes() {
        let now = Local::now();
        let limit = Duration::minutes(30);
        let recent = Some(now - Duration::minutes(2));
        let old = Some(now - Duration::minutes(31));
        assert_eq!(step(&Zone::Ok, recent, now, limit), Action::None);
        assert_eq!(step(&Zone::Ok, old, now, limit), Action::Stopped);
        assert_eq!(step(&Zone::Ok, None, now, limit), Action::Stopped);
        let notified = Zone::Down { since: old, notified: true };
        assert_eq!(step(&notified, old, now, limit), Action::None);
        assert_eq!(step(&notified, recent, now, limit), Action::Back);
        // fermo già all'avvio: nessun messaggio, né ora né al ritorno
        let silent = Zone::Down { since: None, notified: false };
        assert_eq!(step(&silent, None, now, limit), Action::None);
        assert_eq!(step(&silent, recent, now, limit), Action::None);
    }
}
