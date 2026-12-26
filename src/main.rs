//! Cronotermo: riscrittura in Rust di `app2.py` (Flask).
//!
//! Endpoint:
//! - `POST /predict` `{"value": f, "token": ..}` → `{"prediction": f}`
//! - `POST /data`    `{"token": t, "value": [v, ..]}` → accoda `<t>.csv`
//! - `POST /data2`   lista di `{"token", "value"}` → accoda `data.csv`
//! - `POST /data3`   `{"id": zona, "<col>": v, ..}` → file giornaliero `<zona><AAAA><GGG>.csv`
//! - `POST /data4`   `{"id": zona, ..}` → accoda `<zona>.csv`
//! - `GET  /plot[?days=N][&watt]` → pagina HTML con lo stato dei dispositivi (LED verde se
//!   hanno mandato dati negli ultimi `ONLINE_MINUTES`, rosso altrimenti) e il grafico del giorno;
//!   orario e valori sotto il mouse; si ricarica da sola ogni minuto
//! - `GET  /version` → versione del programma (usata da `tools/install-release.sh`)
//! - `GET|POST /sensore/<zona>/...` → pagina web del sensore, attraverso il Pi (src/proxy.rs)
//! - avviso su Telegram quando un sensore smette di mandare dati (src/alerts.rs)
//! - `GET  /` → `/plot`; `/manifest.webmanifest` e le icone per installarla come app sul
//!   telefono (Aggiungi a schermata Home)

mod alerts;
mod config;
mod devices;
mod plot;
mod predict;
mod proxy;
mod storage;
mod weather;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Json, Redirect, Response};
use axum::routing::{any, get, post};
use chrono::{Duration, Local};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use config::Config;
use plot::{Chart, Series};
use predict::LinearModel;

/// Versione del build: `CRONOTERMO_VERSION` (messa dalla pipeline con `tools/version.sh`),
/// altrimenti quella di Cargo.toml.
pub const VERSION: &str = match option_env!("CRONOTERMO_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
};

pub struct AppState {
    config: Config,
    model: LinearModel,
    /// Serializza le scritture sui CSV (Flask girava con `threaded=True` senza protezioni).
    file_lock: Mutex<()>,
    /// Indirizzo e firmware dei sensori, per la pagina `/plot`.
    sensors: devices::Registry,
    /// Per chiedere `/version` ai sensori.
    http: reqwest::Client,
}

impl AppState {
    pub async fn write_day_row(&self, id: &str, values: &Map<String, Value>) -> std::io::Result<()> {
        let _guard = self.file_lock.lock().await;
        let now = Local::now();
        let path = storage::day_file_path(&self.config.data_dir, id, &now);
        let values = values.clone();
        tokio::task::spawn_blocking(move || storage::append_day_row(&path, &values, &now))
            .await
            .map_err(std::io::Error::other)?
    }

    async fn append_with_header(&self, path: std::path::PathBuf, header: String, line: String) -> std::io::Result<()> {
        let _guard = self.file_lock.lock().await;
        tokio::task::spawn_blocking(move || storage::append_with_header(&path, || header, &line))
            .await
            .map_err(std::io::Error::other)?
    }
}

type AppResult = Result<Response, AppError>;

struct AppError(StatusCode, String);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        tracing::warn!("{}: {}", self.0, self.1);
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

fn bad(msg: impl Into<String>) -> AppError {
    AppError(StatusCode::BAD_REQUEST, msg.into())
}

/// Come `get_json(force=True)`: ignora il Content-Type.
fn parse_json(body: &Bytes) -> Result<Value, AppError> {
    serde_json::from_slice(body).map_err(|e| bad(format!("JSON non valido: {e}")))
}

fn ok() -> AppResult {
    Ok(Json(json!({ "result": "OK!" })).into_response())
}

/// Il token/id finisce nel nome del file: niente separatori di percorso.
fn safe_name(v: &Value, field: &str) -> Result<String, AppError> {
    let s = storage::cell(v);
    if s.is_empty() || s.contains(['/', '\\', '\0']) || s.starts_with('.') {
        return Err(bad(format!("campo '{field}' non valido")));
    }
    Ok(s)
}

fn first_value(v: &Value) -> Result<String, AppError> {
    match v {
        Value::Array(a) => a.first().map(storage::cell).ok_or_else(|| bad("'value' vuoto")),
        Value::Null => Err(bad("campo 'value' mancante")),
        other => Ok(storage::cell(other)),
    }
}

async fn predict(State(st): State<Arc<AppState>>, body: Bytes) -> AppResult {
    let req = parse_json(&body)?;
    let value = match &req["value"] {
        Value::Array(a) => a.first().and_then(Value::as_f64),
        v => v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())),
    }
    .ok_or_else(|| bad("campo 'value' mancante o non numerico"))?;
    Ok(Json(json!({ "prediction": st.model.predict(value) })).into_response())
}

async fn data(State(st): State<Arc<AppState>>, body: Bytes) -> AppResult {
    let req = parse_json(&body)?;
    let token = safe_name(&req["token"], "token")?;
    let value = first_value(&req["value"])?;
    tracing::info!("data\tvalue: {value} - token: {token}");
    let path = st.config.work_dir.join(format!("{token}.csv"));
    let line = format!("{};{value}", Local::now().format("%Y/%m/%d %H:%M:%S"));
    let _guard = st.file_lock.lock().await;
    let path2 = path.clone();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path2)?;
        writeln!(f, "{line}")
    })
    .await
    .map_err(std::io::Error::other)??;
    ok()
}

/// Nel Python questo endpoint era incoerente (si aspettava contemporaneamente un oggetto e una
/// lista) e andava sempre in errore. Qui accetta una lista di `{"token", "value"}` (o un singolo
/// oggetto) e scrive `data.csv` con una colonna per token.
async fn data2(State(st): State<Arc<AppState>>, body: Bytes) -> AppResult {
    let req = parse_json(&body)?;
    let items: Vec<&Value> = match &req {
        Value::Array(a) => a.iter().collect(),
        v @ Value::Object(_) => vec![v],
        _ => return Err(bad("atteso un oggetto o una lista di oggetti")),
    };
    let header = std::iter::once("data".to_string())
        .chain(items.iter().filter(|v| !v["token"].is_null()).map(|v| storage::cell(&v["token"])))
        .collect::<Vec<_>>()
        .join(";");
    let mut line = Local::now().format("%Y/%m/%d %H:%M:%S").to_string();
    for v in items.iter().filter(|v| !v["value"].is_null()) {
        line.push(';');
        line.push_str(&first_value(&v["value"])?);
    }
    tracing::info!("data2\t{req}");
    st.append_with_header(st.config.work_dir.join("data.csv"), header, line).await?;
    ok()
}

async fn data3(
    State(st): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Bytes,
) -> AppResult {
    let req = parse_json(&body)?;
    let obj = req.as_object().ok_or_else(|| bad("atteso un oggetto JSON"))?;
    let id = safe_name(obj.get("id").unwrap_or(&Value::Null), "id")?;
    st.write_day_row(&id, obj).await?;
    st.sensors.seen(&id, peer.ip()).await;
    ok()
}

async fn data4(State(st): State<Arc<AppState>>, body: Bytes) -> AppResult {
    let req = parse_json(&body)?;
    let obj = req.as_object().ok_or_else(|| bad("atteso un oggetto JSON"))?;
    let id = safe_name(obj.get("id").unwrap_or(&Value::Null), "id")?;
    tracing::info!("data4\t{req}");
    let fields: Vec<(&String, &Value)> = obj.iter().filter(|(k, _)| k.as_str() != "id").collect();
    let header = std::iter::once("data".to_string())
        .chain(fields.iter().map(|(k, _)| k.to_string()))
        .collect::<Vec<_>>()
        .join(";");
    let mut line = Local::now().format("%Y/%m/%d %H:%M").to_string();
    for (_, v) in &fields {
        line.push(';');
        line.push_str(&storage::cell(v));
    }
    st.append_with_header(st.config.work_dir.join(format!("{id}.csv")), header, line).await?;
    ok()
}

fn nav_link(days: i64, watt: bool, text: &str) -> String {
    let mut q = Vec::new();
    if days > 0 {
        q.push(format!("days={days}"));
    }
    if watt {
        q.push("watt".to_string());
    }
    let q = if q.is_empty() { String::new() } else { format!("?{}", q.join("&")) };
    format!(r#"<a href="plot{q}">{text}</a>&nbsp;&nbsp;&nbsp;&nbsp;"#)
}

async fn plot_page(State(st): State<Arc<AppState>>, Query(params): Query<Vec<(String, String)>>) -> AppResult {
    let days: i64 = match params.iter().find(|(k, _)| k == "days") {
        Some((_, v)) => v.trim().parse().map_err(|_| bad("parametro 'days' non valido"))?,
        None => 0,
    };
    if !(0..=36_500).contains(&days) {
        return Err(bad("parametro 'days' fuori intervallo"));
    }
    let watt = params.iter().any(|(k, _)| k == "watt");
    let day = Local::now() - Duration::days(days);
    let date = day.format("%Y/%m/%d");

    let zones = st.config.devices();
    let names: Vec<String> = zones.iter().map(|z| z.luogo.clone()).collect();
    let firmware = st.sensors.firmware(&st.http, &names).await;
    let mut addresses = Vec::new();
    for n in &names {
        if st.sensors.address(n).await.is_some() {
            addresses.push(n.clone());
        }
    }
    let st2 = st.clone();
    let body = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
        let data_dir = &st2.config.data_dir;
        // stato dei dispositivi: sempre quello di adesso, anche guardando un giorno passato
        let now = Local::now();
        let mut list = devices::status(data_dir, &zones, now, day);
        for d in &mut list {
            d.firmware = firmware.get(&d.name).cloned();
            d.page = addresses.contains(&d.name);
        }
        // temperatura esterna (OpenWeatherMap): stessa scheda, dopo i sensori
        if let Some(z) = st2.config.outdoor() {
            let mut outdoor = devices::status(data_dir, &[z], now, day);
            outdoor.iter_mut().for_each(|d| d.outdoor = true);
            list.extend(outdoor);
        }
        let side = devices::html(&list, now, Duration::minutes(st2.config.online_minutes), VERSION);
        let read = |luogo: &str| -> std::io::Result<Option<storage::DayFile>> {
            let path = storage::day_file_path(data_dir, luogo, &day);
            let f = storage::read_day_file(&path)?;
            if f.is_none() {
                tracing::debug!("{} NOT EXIST", path.display());
            }
            Ok(f)
        };
        if watt {
            let f = read("Palestra")?;
            let wh = f.as_ref().and_then(|f| f.series("1084227584")).unwrap_or_default();
            let w: Vec<_> = wh.iter().map(|(t, v)| (*t, v.map(|v| v / 60.0))).collect();
            let top = Chart {
                title: format!("Watt-h - {date}"),
                series: vec![Series { label: "Watt-h".into(), points: wh }],
                annotate: false,
                unit: "Wh".into(),
            };
            let bottom = Chart {
                title: format!("Watt - {date}"),
                series: vec![Series { label: "Watt".into(), points: w }],
                annotate: false,
                unit: "W".into(),
            };
            Ok(layout(&format!("{}{}", top.to_svg(1600.0, 800.0), bottom.to_svg(1600.0, 800.0)), &side))
        } else {
            let mut series = Vec::new();
            for z in &st2.config.zone {
                match read(&z.luogo)?.and_then(|f| f.series(&z.colonna)) {
                    Some(points) => series.push(Series { label: z.luogo.clone(), points }),
                    None => tracing::debug!("{}: colonna {} assente", z.luogo, z.colonna),
                }
            }
            let chart = Chart { title: format!("Temperature - {date}"), series, annotate: true, unit: "°C".into() };
            Ok(layout(&chart.to_svg(1600.0, 800.0), &side))
        }
    })
    .await
    .map_err(std::io::Error::other)??;

    let mut html = format!(
        r##"<!DOCTYPE html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Cronotermo</title><link rel="manifest" href="/manifest.webmanifest"><link rel="icon" href="/icon.svg" type="image/svg+xml"><link rel="apple-touch-icon" href="/apple-touch-icon.png"><meta name="theme-color" content="#e2402b"><meta name="color-scheme" content="light dark"><meta name="apple-mobile-web-app-capable" content="yes"><meta name="mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-title" content="Cronotermo"><style>body{{font-family:sans-serif;margin:8px}}a{{font-size:1.1em}}svg{{display:block;max-width:1600px}}{}{}{}</style></head><body>"##,
        plot::THEME_CSS,
        devices::CSS,
        plot::HOVER_CSS
    );
    html.push_str(&nav_link(days + 10, watt, "Prev(10)"));
    html.push_str(&nav_link(days + 1, watt, "Prev"));
    if days > 0 {
        html.push_str(&nav_link(0, watt, "Today"));
    }
    if days > 1 {
        html.push_str(&nav_link(days - 1, watt, "Next"));
    }
    if days > 10 {
        html.push_str(&nav_link(days - 10, watt, "Next(10)"));
    }
    html.push_str(&body);
    html.push_str("<script>");
    html.push_str(plot::HOVER_JS);
    html.push_str(RELOAD_JS);
    html.push_str("</script></body></html>");
    Ok(Html(html).into_response())
}

/// Grafici a sinistra, schede dei sensori a destra.
fn layout(charts: &str, side: &str) -> String {
    format!(r#"<div class="layout"><div class="charts">{charts}</div>{side}</div>"#)
}

/// Ricarica la pagina ogni minuto (LED e grafico aggiornati), ma non mentre si sta usando
/// il mouse sul grafico: si aspetta che sia fermo da 15 secondi.
const RELOAD_JS: &str = r#"
setInterval(function () {
  if (!window.lastPointer || Date.now() - window.lastPointer > 15000) location.reload();
}, 60000);
"#;

/// Manifest per installare la pagina come app sul telefono.
const MANIFEST: &str = r##"{
  "name": "Cronotermo",
  "short_name": "Cronotermo",
  "description": "Temperature di casa e stato dei sensori",
  "lang": "it",
  "start_url": "/plot",
  "scope": "/",
  "display": "standalone",
  "background_color": "#ffffff",
  "theme_color": "#e2402b",
  "icons": [
    {"src": "/icon-192.png", "sizes": "192x192", "type": "image/png"},
    {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png"},
    {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable"},
    {"src": "/icon.svg", "sizes": "any", "type": "image/svg+xml"}
  ]
}
"##;

/// File statici dentro il binario: (tipo, contenuto).
fn asset(kind: &'static str, body: &'static [u8]) -> Response {
    ([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "public, max-age=86400")], body).into_response()
}

fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(|| async { Redirect::temporary("/plot") }))
        .route("/manifest.webmanifest", get(|| async { asset("application/manifest+json", MANIFEST.as_bytes()) }))
        .route("/icon.svg", get(|| async { asset("image/svg+xml", include_bytes!("../assets/icon.svg")) }))
        .route("/icon-192.png", get(|| async { asset("image/png", include_bytes!("../assets/icon-192.png")) }))
        .route("/icon-512.png", get(|| async { asset("image/png", include_bytes!("../assets/icon-512.png")) }))
        .route(
            "/apple-touch-icon.png",
            get(|| async { asset("image/png", include_bytes!("../assets/apple-touch-icon.png")) }),
        )
        .route("/predict", post(predict))
        .route("/data", post(data))
        .route("/data2", post(data2))
        .route("/data3", post(data3))
        .route("/data4", post(data4))
        .route("/plot", get(plot_page))
        .route("/sensore/{zona}", get(proxy::root))
        .route("/sensore/{zona}/", any(proxy::index))
        .route("/sensore/{zona}/{*rest}", any(proxy::path))
        .route("/version", get(|| async { VERSION }))
        .with_state(state)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    if std::env::args().nth(1).is_some_and(|a| a == "--version" || a == "-V") {
        println!("cronotermo {VERSION}");
        return Ok(());
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "cronotermo=info".into()),
        )
        .init();

    let config = Config::from_env();
    std::fs::create_dir_all(&config.data_dir)?;
    std::fs::create_dir_all(&config.work_dir)?;
    tracing::info!(
        "data_dir={} work_dir={} città={:?} zone={:?}",
        config.data_dir.display(),
        Path::new(&config.work_dir).display(),
        config.weather.as_ref().map(|w| &w.city),
        config.zone.iter().map(|z| &z.luogo).collect::<Vec<_>>()
    );

    let model = LinearModel::fit();
    tracing::info!("modello: intercept={} coef={}", model.intercept, model.coef);

    let addr = SocketAddr::from(([0, 0, 0, 0], config.port));
    let weather = config.weather.clone();
    // porta HTTP dei sensori: 80; SENSOR_PORT solo per le prove con un sensore finto
    let sensor_port = std::env::var("SENSOR_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(80);
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(2))
        .build()
        .map_err(std::io::Error::other)?;
    let state = Arc::new(AppState {
        config,
        model,
        file_lock: Mutex::new(()),
        sensors: devices::Registry::new(sensor_port),
        http,
    });

    if let Some(w) = weather {
        tokio::spawn(weather::run(state.clone(), w));
    }
    let alert_minutes = state.config.alert_minutes;
    match alerts::Telegram::from_env() {
        Some(_) if alert_minutes == 0 => tracing::info!("avvisi Telegram disabilitati (ALERT_MINUTES=0)"),
        Some(t) => {
            tokio::spawn(alerts::run(state.clone(), t, Duration::minutes(alert_minutes)));
        }
        None => tracing::info!("avvisi Telegram disabilitati: manca la configurazione (TELEGRAM_CONFIG)"),
    }

    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("cronotermo {VERSION} in ascolto su http://{addr}");
    // l'indirizzo di chi invia serve a /data3 (per chiedere la versione ai sensori)
    axum::serve(listener, app(state).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
}
