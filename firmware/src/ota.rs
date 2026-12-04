//! Aggiornamento OTA via rete: un piccolo server HTTP sulla porta 80.
//!
//!   GET  /version             → "cronotermo-sensore <versione> <zona> <slot>"
//!   POST /ota?token=<TOKEN>   corpo: l'immagine dell'app (`espflash save-image`, non --merge)
//!
//! L'immagine viene scritta nello slot OTA non in uso, poi riletta e controllata (magic,
//! chip, segmenti, checksum, SHA-256 in coda) prima di attivarla e riavviare. Se qualcosa
//! non torna, lo slot in uso resta quello di prima. Il firmware nuovo si dichiara valido
//! appena ottiene un indirizzo IP, cioè quando può ricevere un altro aggiornamento.

use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embassy_time::{Duration, Timer};
use embedded_io_async::Write;
use esp_bootloader_esp_idf::ota::OtaImageState;
use esp_bootloader_esp_idf::ota_updater::OtaUpdater;
use esp_bootloader_esp_idf::partitions::{self, FlashStorage};
use esp_hal::peripherals::FLASH;
use log::{error, info, warn};
use sha2::{Digest, Sha256};

use crate::config;

const PORT: u16 = 80;
const SECTOR: usize = 4096;

/// Chip id nell'header dell'immagine (esp_chip_id_t di ESP-IDF).
#[cfg(feature = "esp32")]
const CHIP_ID: u16 = 0x0000;
#[cfg(feature = "esp32c3")]
const CHIP_ID: u16 = 0x0005;

#[embassy_executor::task]
pub async fn ota_task(stack: Stack<'static>, flash: FLASH<'static>) {
    let mut flash = FlashStorage::new(flash);
    let mut pt_buf = [0u8; partitions::PARTITION_TABLE_MAX_LEN];

    let slot = match OtaUpdater::new(&mut flash, &mut pt_buf) {
        Ok(mut ota) => {
            let slot = ota.selected_partition().map(|s| alloc::format!("{s:?}")).unwrap_or_else(|_| "?".into());
            let state = ota.current_ota_state();
            info!("OTA: in esecuzione dallo slot {slot}, stato {state:?}");
            stack.wait_config_up().await;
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
            return;
        }
    };

    let mut rx = [0u8; 2048];
    let mut tx = [0u8; 512];
    let mut buf = alloc::vec![0u8; SECTOR];
    loop {
        let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
        socket.set_timeout(Some(Duration::from_secs(20)));
        if socket.accept(PORT).await.is_err() {
            Timer::after(Duration::from_secs(1)).await;
            continue;
        }
        let (status, message) = match handle(&mut socket, &mut flash, &mut pt_buf, &mut buf, &slot).await {
            Ok(Reply::Text(m)) => ("200 OK", m),
            Ok(Reply::Reboot(m)) => {
                respond(&mut socket, "200 OK", &m).await;
                info!("OTA: {m}");
                Timer::after(Duration::from_millis(500)).await;
                esp_hal::system::software_reset();
            }
            Err((status, m)) => {
                warn!("OTA: {status}: {m}");
                (status, m)
            }
        };
        respond(&mut socket, status, &message).await;
    }
}

enum Reply {
    Text(alloc::string::String),
    Reboot(alloc::string::String),
}

type HttpError = (&'static str, alloc::string::String);

fn err(status: &'static str, m: impl Into<alloc::string::String>) -> HttpError {
    (status, m.into())
}

async fn handle(
    socket: &mut TcpSocket<'_>,
    flash: &mut FlashStorage<'_>,
    pt_buf: &mut [u8; partitions::PARTITION_TABLE_MAX_LEN],
    buf: &mut [u8],
    slot: &str,
) -> Result<Reply, HttpError> {
    // intestazione della richiesta, fino alla riga vuota
    let mut head = [0u8; 1024];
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

    match (method, path) {
        ("GET", "/" | "/version") => Ok(Reply::Text(alloc::format!(
            "cronotermo-sensore {} {} {slot}\n",
            env!("CARGO_PKG_VERSION"),
            config::DEVICE_ID
        ))),
        ("POST", "/ota") => {
            let token = query.split('&').find_map(|kv| kv.strip_prefix("token=")).unwrap_or("");
            if config::OTA_TOKEN.is_empty() || token != config::OTA_TOKEN {
                return Err(err("403 Forbidden", "token mancante o sbagliato"));
            }
            let total = content_length.ok_or_else(|| err("411 Length Required", "manca Content-Length"))?;
            let already = &head[header_end..len];
            receive(socket, flash, pt_buf, buf, total, already).await
        }
        _ => Err(err("404 Not Found", "usa GET /version o POST /ota?token=...")),
    }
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
    Ok(Reply::Reboot(alloc::format!("immagine di {total} byte verificata e attivata nello slot {target:?}: riavvio\n")))
}

/// Controlla l'immagine scritta: header, segmenti, checksum e SHA-256 finale.
fn verify(region: &mut partitions::FlashRegion<'_, '_>, total: usize, buf: &mut [u8]) -> Result<(), alloc::string::String> {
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

async fn respond(socket: &mut TcpSocket<'_>, status: &str, body: &str) {
    let head = alloc::format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = socket.write_all(head.as_bytes()).await;
    let _ = socket.write_all(body.as_bytes()).await;
    let _ = socket.flush().await;
    socket.close();
    Timer::after(Duration::from_millis(50)).await;
    socket.abort();
}
