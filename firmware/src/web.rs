//! Server HTTP del sensore, porta 80:
//!
//!   GET  /                    pagina con lo stato e i parametri modificabili
//!   POST /config              salva i parametri (modulo della pagina, serve il token) e riavvia
//!   POST /reset               torna ai parametri di fabbrica (serve il token) e riavvia
//!   GET  /boots               registro dei riavvii (src/bootlog.rs), una riga per avvio
//!   GET  /version             "cronotermo-sensore <versione> <zona> <slot> <chip> <intervallo>"
//!   POST /ota?token=<TOKEN>   corpo: l'immagine dell'app (`espflash save-image`, non --merge)
//!   POST /rollback?token=     torna al firmware dell'altro slot (quello di prima) e riavvia
//!
//! `/version` e `/ota`, `/rollback` sono usati dal Pi per gli aggiornamenti automatici
//! (tools/update-sensors.sh).
//!
//! OTA: l'immagine viene scritta nello slot non in uso, poi riletta e controllata (magic,
//! chip, segmenti, checksum, SHA-256 in coda) prima di attivarla e riavviare. Se qualcosa
//! non torna, lo slot in uso resta quello di prima. Il firmware nuovo si dichiara valido
//! appena ottiene un indirizzo IP, cioè quando può ricevere un altro aggiornamento.

use alloc::string::String;

use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embassy_time::{Duration, Instant, Timer};
use embedded_io_async::Write;
use esp_bootloader_esp_idf::ota::OtaImageState;
use esp_bootloader_esp_idf::ota_updater::OtaUpdater;
use esp_bootloader_esp_idf::partitions::{self, FlashStorage};
use log::{error, info, warn};
use sha2::{Digest, Sha256};

use crate::config::{self, Config};
use crate::status;

const PORT: u16 = 80;
const SECTOR: usize = 4096;

/// Chip id nell'header dell'immagine (esp_chip_id_t di ESP-IDF).
#[cfg(feature = "esp32")]
const CHIP_ID: u16 = 0x0000;
#[cfg(feature = "esp32c3")]
const CHIP_ID: u16 = 0x0005;

/// Nome per la pagina, nome per `/version` (lo stesso dei file delle release).
#[cfg(feature = "esp32")]
const CHIP: (&str, &str) = ("ESP32", "esp32");
#[cfg(feature = "esp32c3")]
const CHIP: (&str, &str) = ("ESP32-C3", "esp32c3");

struct Ctx<'a> {
    cfg: &'a Config,
    /// la configurazione viene dalla pagina (true) o è quella di fabbrica (false)
    from_page: bool,
    factory_saved: bool,
    slot: String,
    stack: Stack<'a>,
}

#[embassy_executor::task]
pub async fn web_task(stack: Stack<'static>, shared: &'static crate::bootlog::SharedFlash, cfg: &'static Config, from_page: bool, factory_saved: bool) {
    let mut pt_buf = [0u8; partitions::PARTITION_TABLE_MAX_LEN];

    // il firmware nuovo è valido quando è in rete; fino ad allora la flash resta libera per il
    // registro dei riavvii
    stack.wait_config_up().await;
    let mut flash = shared.lock().await;
    let slot = match OtaUpdater::new(&mut flash, &mut pt_buf) {
        Ok(mut ota) => {
            let slot = ota.selected_partition().map(|s| alloc::format!("{s:?}")).unwrap_or_else(|_| "?".into());
            let state = ota.current_ota_state();
            info!("OTA: in esecuzione dallo slot {slot}, stato {state:?}");
            if matches!(state, Ok(OtaImageState::New | OtaImageState::PendingVerify)) {
                match ota.set_current_ota_state(OtaImageState::Valid) {
                    Ok(()) => info!("OTA: firmware nuovo in rete, segnato come valido"),
                    Err(e) => error!("OTA: impossibile segnare il firmware come valido: {e:?}"),
                }
            }
            slot
        }
        Err(e) => {
            // tabella delle partizioni senza slot OTA (firmware flashato senza partitions.csv)
            warn!("OTA non disponibile ({e:?}): riflasha via USB con `cargo c3` / `cargo +esp esp32`");
            "nessuno".into()
        }
    };
    drop(flash);
    let ctx = Ctx { cfg, from_page, factory_saved, slot, stack };

    let mut rx = [0u8; 2048];
    let mut tx = [0u8; 1024];
    let mut buf = alloc::vec![0u8; SECTOR];
    loop {
        let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
        socket.set_timeout(Some(Duration::from_secs(20)));
        if socket.accept(PORT).await.is_err() {
            Timer::after(Duration::from_secs(1)).await;
            continue;
        }
        let mut flash = shared.lock().await;
        let reply = handle(&mut socket, &mut flash, &mut pt_buf, &mut buf, &ctx).await;
        if matches!(reply, Ok(Reply::Reboot(..))) {
            // ultimo segno di vita, così il registro dice fino a quando ha funzionato
            crate::bootlog::mark(&mut flash);
        }
        drop(flash);
        match reply {
            Ok(Reply::Text(m)) => respond(&mut socket, "200 OK", "text/plain", &m).await,
            Ok(Reply::Html(m)) => respond(&mut socket, "200 OK", "text/html", &m).await,
            Ok(Reply::Reboot(kind, m)) => {
                respond(&mut socket, "200 OK", kind, &m).await;
                info!("riavvio: {}", if kind == "text/plain" { m.trim() } else { "parametri cambiati" });
                Timer::after(Duration::from_millis(500)).await;
                esp_hal::system::software_reset();
            }
            Err((status, m)) => {
                warn!("HTTP {status}: {m}");
                respond(&mut socket, status, "text/plain", &m).await;
            }
        }
    }
}

enum Reply {
    Text(String),
    Html(String),
    /// risposta (tipo, corpo), poi riavvio
    Reboot(&'static str, String),
}

type HttpError = (&'static str, String);

fn err(status: &'static str, m: impl Into<String>) -> HttpError {
    (status, m.into())
}

async fn handle(
    socket: &mut TcpSocket<'_>,
    flash: &mut FlashStorage<'_>,
    pt_buf: &mut [u8; partitions::PARTITION_TABLE_MAX_LEN],
    buf: &mut [u8],
    ctx: &Ctx<'_>,
) -> Result<Reply, HttpError> {
    // intestazione della richiesta, fino alla riga vuota
    let mut head = [0u8; 1536];
    let mut len = 0;
    let header_end = loop {
        if len == head.len() {
            return Err(err("431 Request Header Fields Too Large", "intestazione troppo lunga"));
        }
        let n = socket.read(&mut head[len..]).await.map_err(|_| err("400 Bad Request", "lettura"))?;
        if n == 0 {
            return Err(err("400 Bad Request", "connessione chiusa"));
        }
        len += n;
        if let Some(p) = head[..len].windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let text = core::str::from_utf8(&head[..header_end]).map_err(|_| err("400 Bad Request", "intestazione non UTF-8"))?;
    let mut lines = text.split("\r\n");
    let mut request = lines.next().unwrap_or("").split(' ');
    let (method, target) = (request.next().unwrap_or(""), request.next().unwrap_or(""));
    let content_length: Option<usize> = lines.find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok())?
    });
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let already = &head[header_end..len];

    match (method, path) {
        ("GET", "/") => Ok(Reply::Html(page(ctx, None, None))),
        ("GET", "/boots") => Ok(Reply::Text(
            crate::bootlog::rows().iter().map(|r| alloc::format!("{}\t{}\t{}\t{}\n", r[0], r[1], r[2], r[3])).collect(),
        )),
        ("GET", "/version") => Ok(Reply::Text(alloc::format!(
            "cronotermo-sensore {} {} {} {} {}\n",
            config::VERSION,
            if ctx.cfg.device_id.is_empty() { "-" } else { &ctx.cfg.device_id },
            ctx.slot,
            CHIP.1,
            ctx.cfg.interval_secs
        ))),
        ("POST", "/config" | "/reset") => {
            let body = read_form(socket, content_length, already).await?;
            let form = parse_form(&body);
            let field = |name: &str| form.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
            if !token_ok(ctx, field("token").unwrap_or("")) {
                return Ok(Reply::Html(page(ctx, None, Some("Token sbagliato: niente è stato cambiato."))));
            }
            if path == "/reset" {
                config::reset(flash).map_err(|e| err("500 Internal Server Error", alloc::format!("flash: {e:?}")))?;
                return Ok(Reply::Reboot("text/html", saved_page("Parametri tornati a quelli di fabbrica (device.env).")));
            }
            let mut new = ctx.cfg.clone();
            for (key, _, password) in config::FIELDS {
                let Some(value) = field(key) else { continue };
                // password lasciata vuota = invariata
                if password && value.is_empty() {
                    continue;
                }
                if let Err(e) = new.set(key, value) {
                    return Ok(Reply::Html(page(ctx, Some(&form), Some(&e))));
                }
            }
            if new == *ctx.cfg {
                return Ok(Reply::Html(page(ctx, None, Some("Nessun parametro cambiato."))));
            }
            config::save(flash, &new).map_err(|e| err("500 Internal Server Error", alloc::format!("flash: {e:?}")))?;
            Ok(Reply::Reboot("text/html", saved_page("Parametri salvati.")))
        }
        ("POST", "/ota") => {
            let token = query.split('&').find_map(|kv| kv.strip_prefix("token=")).unwrap_or("");
            if !token_ok(ctx, token) {
                return Err(err("403 Forbidden", "token mancante o sbagliato"));
            }
            let total = content_length.ok_or_else(|| err("411 Length Required", "manca Content-Length"))?;
            receive(socket, flash, pt_buf, buf, total, already).await
        }
        ("POST", "/rollback") => {
            let token = query.split('&').find_map(|kv| kv.strip_prefix("token=")).unwrap_or("");
            if !token_ok(ctx, token) {
                return Err(err("403 Forbidden", "token mancante o sbagliato"));
            }
            rollback(flash, pt_buf, buf)
        }
        _ => Err(err("404 Not Found", "pagina inesistente: vai su /")),
    }
}

fn token_ok(ctx: &Ctx<'_>, token: &str) -> bool {
    !ctx.cfg.ota_token.is_empty() && token == ctx.cfg.ota_token
}

async fn read_form(socket: &mut TcpSocket<'_>, len: Option<usize>, already: &[u8]) -> Result<String, HttpError> {
    let len = len.ok_or_else(|| err("411 Length Required", "manca Content-Length"))?;
    if len > 4096 {
        return Err(err("413 Content Too Large", "modulo troppo grande"));
    }
    let mut body = alloc::vec![0u8; len];
    let mut got = already.len().min(len);
    body[..got].copy_from_slice(&already[..got]);
    while got < len {
        let n = socket.read(&mut body[got..]).await.map_err(|_| err("400 Bad Request", "lettura"))?;
        if n == 0 {
            return Err(err("400 Bad Request", "modulo incompleto"));
        }
        got += n;
    }
    String::from_utf8(body).map_err(|_| err("400 Bad Request", "modulo non UTF-8"))
}

/// `application/x-www-form-urlencoded` → coppie (nome, valore).
fn parse_form(body: &str) -> alloc::vec::Vec<(String, String)> {
    body.split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (url_decode(k), url_decode(v))
        })
        .collect()
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = alloc::vec::Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(core::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn ago(t: Instant) -> String {
    let s = (Instant::now() - t).as_secs();
    if s < 120 { alloc::format!("{s} s fa") } else { alloc::format!("{} min fa", s / 60) }
}

/// Chiaro o scuro secondo il tema del sistema (`color-scheme` adatta anche campi e pulsanti).
const STYLE: &str = ":root{color-scheme:light dark;--bg:#fff;--fg:#222;--line:#eee;--muted:#666;--label:#444;\
--msg:#fff3cd;--msg-b:#e0c36a;--danger:#f8d7da;--danger-b:#d9a0a6}\
@media (prefers-color-scheme:dark){:root{--bg:#18181b;--fg:#e4e4e7;--line:#333338;--muted:#9a9aa2;--label:#c4c4cc;\
--msg:#3d3410;--msg-b:#7a6524;--danger:#45191d;--danger-b:#7d3a41}}\
body{font-family:system-ui,sans-serif;max-width:640px;margin:0 auto;padding:12px;background:var(--bg);color:var(--fg)}\
h1{font-size:1.4em}h2{font-size:1.1em;margin-top:1.6em}table{border-collapse:collapse;width:100%;table-layout:fixed}\
td{padding:4px 6px;border-bottom:1px solid var(--line);overflow-wrap:anywhere}td:first-child{color:var(--muted);width:38%}\
label{display:block;margin-top:10px;font-size:.9em;color:var(--label)}input{width:100%;box-sizing:border-box;padding:8px;font-size:1em}\
button{margin-top:14px;padding:10px 16px;font-size:1em}.msg{padding:10px;background:var(--msg);border:1px solid var(--msg-b)}\
.note{font-size:.85em;color:var(--muted)}.danger{background:var(--danger);border:1px solid var(--danger-b)}";

/// Pagina principale. `form`: valori appena inviati (per non perderli dopo un errore).
fn page(ctx: &Ctx<'_>, form: Option<&[(String, String)]>, message: Option<&str>) -> String {
    use core::fmt::Write as _;
    let cfg = ctx.cfg;
    let mut h = String::with_capacity(6000);
    let _ = write!(
        h,
        "<!DOCTYPE html><html lang=\"it\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><meta name=\"color-scheme\" content=\"light dark\"><title>Sensore {zona}</title>\
<style>{STYLE}</style></head><body><h1>Sensore {zona}</h1>",
        zona = esc(&cfg.device_id)
    );
    if let Some(m) = message {
        let _ = write!(h, "<p class=\"msg\">{}</p>", esc(m));
    }

    // stato
    let ip = ctx.stack.config_v4().map(|c| alloc::format!("{}", c.address)).unwrap_or_else(|| "-".into());
    let _ = write!(h, "<h2>Stato</h2><table>");
    let row = |h: &mut String, k: &str, v: &str| {
        let _ = write!(h, "<tr><td>{k}</td><td>{v}</td></tr>");
    };
    status::read(|s| {
        row(&mut h, "Firmware", &alloc::format!("{} su {}, slot {}", config::VERSION, CHIP.0, esc(&ctx.slot)));
        row(&mut h, "Wi-Fi", &alloc::format!("{} ({ip})", esc(s.wifi.as_deref().unwrap_or("non collegato"))));
        row(&mut h, "Sensore", &esc(&crate::sensor::describe(&s.sensor, s.sensor_lost)));
        match &s.measurement {
            Some((m, t)) => {
                let hum = m.humidity.map(|v| alloc::format!(", {v:.1} %")).unwrap_or_default();
                row(&mut h, "Ultima misura", &alloc::format!("{:.2} °C, {:.1} hPa{hum} ({})", m.temperature, m.pressure, ago(*t)));
            }
            None => row(&mut h, "Ultima misura", "-"),
        }
        match &s.send {
            Some((ok, m, t)) => row(
                &mut h,
                "Ultimo invio al Pi",
                &alloc::format!("{} {} ({})", if *ok { "✅" } else { "❌" }, esc(m), ago(*t)),
            ),
            None => row(&mut h, "Ultimo invio al Pi", "-"),
        }
        let up = Instant::now().as_secs();
        row(&mut h, "Acceso da", &alloc::format!("{} h {} min", up / 3600, up / 60 % 60));
        row(&mut h, "Ultimo riavvio", s.boot);
        row(
            &mut h,
            "Parametri",
            match (ctx.from_page, ctx.factory_saved) {
                (true, _) => "salvati dalla pagina",
                (false, true) => "di fabbrica (salvati in flash)",
                (false, false) => "di fabbrica (solo nel firmware: non aggiornabile dal Pi)",
            },
        );
    });
    let _ = write!(h, "</table>");

    // registro dei riavvii
    let _ = write!(h, "<h2>Ultimi avvii</h2><table class=\"boots\">");
    for [n, when, reason, life] in crate::bootlog::rows() {
        let _ = write!(h, "<tr><td>n. {n} &middot; {}</td><td>{}<br><span class=\"note\">{}</span></td></tr>", esc(&when), esc(&reason), esc(&life));
    }
    let _ = write!(
        h,
        "</table><p class=\"note\">Segni di vita ogni {} min. Se tra l'ultimo segno di vita di un avvio e \
l'avvio dopo non c'è niente, il firmware non è partito: corrente mancata, oppure blocco all'accensione.</p>",
        crate::bootlog::ALIVE_EVERY_SECS / 60
    );

    // modulo
    let _ = write!(h, "<h2>Parametri</h2><form method=\"post\" action=\"/config\">");
    for (key, label, password) in config::FIELDS {
        let sent = form.and_then(|f| f.iter().find(|(k, _)| k == key)).map(|(_, v)| v.clone());
        if password {
            let _ = write!(
                h,
                "<label>{label}<input type=\"password\" name=\"{key}\" autocomplete=\"new-password\" \
placeholder=\"{}\"></label>",
                if cfg.get(key).is_empty() { "nessuna (rete aperta)" } else { "invariata: lascia vuoto per non cambiarla" }
            );
        } else {
            let value = sent.unwrap_or_else(|| cfg.get(key));
            let _ = write!(h, "<label>{label}<input name=\"{key}\" value=\"{}\"></label>", esc(&value));
        }
    }
    let _ = write!(
        h,
        "<label>Token (OTA_TOKEN di device.env)<input type=\"password\" name=\"token\" required></label>\
<button type=\"submit\">Salva e riavvia</button></form>\
<p class=\"note\">Se il sensore non riesce a collegarsi alle reti indicate qui, prova anche quelle di \
fabbrica: una rete sbagliata non lo rende irraggiungibile.</p>\
<h2>Ripristino</h2><form method=\"post\" action=\"/reset\" class=\"danger msg\">\
Torna ai parametri di fabbrica (quelli compilati da device.env).\
<label>Token<input type=\"password\" name=\"token\" required></label>\
<button type=\"submit\">Ripristina e riavvia</button></form></body></html>"
    );
    h
}

fn saved_page(message: &str) -> String {
    alloc::format!(
        "<!DOCTYPE html><html lang=\"it\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><meta name=\"color-scheme\" content=\"light dark\">\
<meta http-equiv=\"refresh\" content=\"10;url=/\"><style>{STYLE}</style></head><body>\
<p class=\"msg\">{} Il sensore si riavvia: la pagina si ricarica tra 10 secondi.</p>\
<p class=\"note\">Se hai cambiato la rete Wi-Fi, il sensore potrebbe avere un altro indirizzo IP.</p></body></html>",
        esc(message)
    )
}

async fn receive(
    socket: &mut TcpSocket<'_>,
    flash: &mut FlashStorage<'_>,
    pt_buf: &mut [u8; partitions::PARTITION_TABLE_MAX_LEN],
    buf: &mut [u8],
    total: usize,
    already: &[u8],
) -> Result<Reply, HttpError> {
    let mut ota = OtaUpdater::new(flash, pt_buf).map_err(|e| err("500 Internal Server Error", alloc::format!("{e:?}")))?;
    let (mut region, target) = ota.next_partition().map_err(|e| err("500 Internal Server Error", alloc::format!("{e:?}")))?;
    if total < 64 || total > region.partition_size() {
        return Err(err(
            "413 Content Too Large",
            alloc::format!("immagine di {total} byte, lo slot ne contiene {}", region.partition_size()),
        ));
    }
    info!("OTA: ricevo {total} byte nello slot {target:?}");

    // ricezione a settori da 4 KiB, scritti man mano
    let mut written = 0usize;
    let mut fill = already.len().min(buf.len());
    buf[..fill].copy_from_slice(&already[..fill]);
    while written < total {
        while fill < buf.len() && written + fill < total {
            let want = (buf.len() - fill).min(total - written - fill);
            let n = socket.read(&mut buf[fill..fill + want]).await.map_err(|_| err("400 Bad Request", "ricezione interrotta"))?;
            if n == 0 {
                return Err(err("400 Bad Request", alloc::format!("ricevuti solo {} byte", written + fill)));
            }
            fill += n;
        }
        if written == 0 {
            if buf[0] != 0xE9 {
                return Err(err("422 Unprocessable Content", "non è un'immagine ESP (usa espflash save-image senza --merge)"));
            }
            let chip = u16::from_le_bytes([buf[12], buf[13]]);
            if chip != CHIP_ID {
                return Err(err("422 Unprocessable Content", alloc::format!("immagine per un altro chip (id {chip})")));
            }
        }
        // la flash va cancellata prima di scriverla, e si scrive a parole da 4 byte: l'ultimo
        // pezzo viene completato con 0xFF (lo stato della flash cancellata)
        region
            .erase(written as u32, (written + SECTOR) as u32)
            .map_err(|e| err("500 Internal Server Error", alloc::format!("cancellazione: {e:?}")))?;
        let padded = fill.next_multiple_of(4);
        buf[fill..padded].fill(0xFF);
        fill = padded;
        region.write(written as u32, &buf[..fill]).map_err(|e| err("500 Internal Server Error", alloc::format!("scrittura: {e:?}")))?;
        written += fill;
        fill = 0;
        if written % (64 * 1024) < SECTOR {
            info!("OTA: {} / {} KiB", written / 1024, total / 1024);
        }
    }

    // rilettura e controllo prima di attivarla
    verify(&mut region, total, buf).map_err(|m| err("422 Unprocessable Content", m))?;
    ota.activate_next_partition().map_err(|e| err("500 Internal Server Error", alloc::format!("{e:?}")))?;
    ota.set_current_ota_state(OtaImageState::New)
        .map_err(|e| err("500 Internal Server Error", alloc::format!("{e:?}")))?;
    Ok(Reply::Reboot("text/plain", alloc::format!("immagine di {total} byte verificata e attivata nello slot {target:?}: riavvio\n")))
}

/// Riattiva il firmware dell'altro slot, dopo averlo controllato come un'immagine ricevuta.
fn rollback(
    flash: &mut FlashStorage<'_>,
    pt_buf: &mut [u8; partitions::PARTITION_TABLE_MAX_LEN],
    buf: &mut [u8],
) -> Result<Reply, HttpError> {
    let e500 = |e: partitions::Error| err("500 Internal Server Error", alloc::format!("{e:?}"));
    let mut ota = OtaUpdater::new(flash, pt_buf).map_err(e500)?;
    let (mut region, target) = ota.next_partition().map_err(e500)?;
    let size = region.partition_size();
    let mut magic = [0u8; 1];
    region.read(0, &mut magic).map_err(e500)?;
    if magic[0] != 0xE9 {
        return Err(err("409 Conflict", "nell'altro slot non c'è un firmware"));
    }
    verify(&mut region, size, buf).map_err(|m| err("409 Conflict", alloc::format!("firmware dell'altro slot non valido: {m}")))?;
    ota.activate_next_partition().map_err(e500)?;
    ota.set_current_ota_state(OtaImageState::New).map_err(e500)?;
    Ok(Reply::Reboot("text/plain", alloc::format!("torno al firmware dello slot {target:?}: riavvio\n")))
}

/// Controlla l'immagine scritta: header, segmenti, checksum e SHA-256 finale.
fn verify(region: &mut partitions::AutoFlashRegion<'_, '_>, total: usize, buf: &mut [u8]) -> Result<(), alloc::string::String> {
    let mut read = |offset: usize, out: &mut [u8]| {
        region.read(offset as u32, out).map_err(|e| alloc::format!("rilettura: {e:?}"))
    };
    let mut header = [0u8; 24];
    read(0, &mut header)?;
    let segments = header[1] as usize;
    let hash_appended = header[23] == 1;

    let mut pos = 24;
    let mut checksum = 0xEFu8;
    let mut sha = Sha256::new();
    sha.update(header);
    for _ in 0..segments {
        let mut seg = [0u8; 8];
        read(pos, &mut seg)?;
        sha.update(seg);
        let seg_len = u32::from_le_bytes([seg[4], seg[5], seg[6], seg[7]]) as usize;
        pos += 8;
        if pos + seg_len > total {
            return Err(alloc::format!("segmento oltre la fine dell'immagine ({pos} + {seg_len} > {total})"));
        }
        let mut done = 0;
        while done < seg_len {
            let n = (seg_len - done).min(buf.len());
            read(pos + done, &mut buf[..n])?;
            sha.update(&buf[..n]);
            checksum = buf[..n].iter().fold(checksum, |c, b| c ^ b);
            done += n;
        }
        pos += seg_len;
    }
    // padding fino a un multiplo di 16, con il checksum nell'ultimo byte
    let end = (pos + 1).next_multiple_of(16);
    if end > total {
        return Err("immagine troncata".into());
    }
    let mut tail = [0u8; 16];
    read(pos, &mut tail[..end - pos])?;
    sha.update(&tail[..end - pos]);
    if tail[end - pos - 1] != checksum {
        return Err("checksum dei segmenti sbagliato".into());
    }
    if hash_appended {
        let mut expected = [0u8; 32];
        if end + 32 > total {
            return Err("manca lo SHA-256 in coda".into());
        }
        read(end, &mut expected)?;
        if sha.finalize().as_slice() != expected {
            return Err("SHA-256 sbagliato".into());
        }
    }
    Ok(())
}

async fn respond(socket: &mut TcpSocket<'_>, status: &str, kind: &str, body: &str) {
    let head = alloc::format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.write_all(body.as_bytes()).await;
    let _ = socket.flush().await;
    socket.close();
    Timer::after(Duration::from_millis(50)).await;
    socket.abort();
}
