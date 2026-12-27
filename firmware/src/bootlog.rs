//! Registro dei riavvii, in flash: resta anche dopo uno spegni-e-riaccendi, quando la RAM
//! RTC di src/watchdog.rs si perde. Serve a capire, dopo, perché un sensore era sparito: il
//! 26/12/2026 il sensore Cantina, ricollegato in cantina, non è ripartito finché non è stato
//! spento e riacceso, e non restava traccia di cosa fosse successo prima.
//!
//! Nel registro ci sono due tipi di voce:
//! - **avvio**: numero progressivo, motivo, versione del firmware;
//! - **segno di vita**: ogni [`ALIVE_EVERY_SECS`], al primo orario ricevuto dal Pi e subito
//!   prima di un riavvio voluto, con il tempo da acceso, l'ora (se nota) e l'ultimo invio
//!   riuscito.
//!
//! Così per ogni avvio si sa quando è partito e fino a quando ha funzionato, con un'incertezza
//! di [`ALIVE_EVERY_SECS`]. Un buco tra l'ultimo segno di vita e l'avvio successivo, senza
//! avvii in mezzo, vuol dire che il firmware non è mai partito: niente corrente, oppure blocco
//! prima del programma (bootloader, alimentazione insufficiente all'accensione).
//!
//! L'ora viene dall'intestazione `Date` delle risposte del Pi (src/http.rs): il sensore non ha
//! un orologio suo.
//!
//! Formato: voci da 16 byte aggiunte una dopo l'altra nel terzo settore della partizione nvs
//! (i primi due sono della configurazione, src/config.rs); la flash si può scrivere sopra i
//! byte cancellati (0xFF) senza cancellare di nuovo. Quando il settore è pieno lo si cancella
//! e si riscrivono solo gli ultimi [`KEEP`] avvii: circa una cancellazione ogni due giorni,
//! niente per la durata della flash.

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use critical_section::Mutex as CsMutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::mutex::Mutex;
use embassy_time::{Duration, Instant, Timer};
use esp_bootloader_esp_idf::partitions::{self, DataPartitionSubType, FlashStorage, PartitionType};
use log::{info, warn};

use crate::watchdog::Reason;

/// La flash, divisa tra la pagina web (parametri, OTA) e questo registro.
pub type SharedFlash = Mutex<CriticalSectionRawMutex, FlashStorage<'static>>;

/// Ogni quanto si aggiunge un segno di vita.
pub const ALIVE_EVERY_SECS: u64 = 10 * 60;
/// Avvii conservati (e mostrati nella pagina).
pub const KEEP: usize = 10;

const OFFSET: u32 = 0x2000;
const SECTOR: usize = 0x1000;
const REC: usize = 16;
const KIND_BOOT: u8 = 0xB0;
const KIND_ALIVE: u8 = 0xA0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Alive {
    /// secondi da acceso
    pub uptime: u32,
    /// ora (secondi dal 1970, UTC), se già ricevuta dal Pi
    pub unix: Option<u32>,
    /// secondi da acceso dell'ultimo invio riuscito al Pi
    pub last_ok: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Boot {
    pub seq: u32,
    pub reason: Reason,
    /// codice del chip (per [`Reason::Other`])
    pub raw: u8,
    pub version: String,
    /// l'ultimo segno di vita
    pub alive: Option<Alive>,
    /// ora dell'avvio, dal primo segno di vita con l'ora
    pub started: Option<u32>,
}

struct State {
    /// dal più vecchio; l'ultimo è l'avvio in corso
    boots: Vec<Boot>,
    /// byte già scritti nel settore
    used: usize,
    /// ora ricevuta dal Pi e secondi da acceso in quel momento
    clock: Option<(u32, u64)>,
}

static STATE: CsMutex<RefCell<State>> =
    CsMutex::new(RefCell::new(State { boots: Vec::new(), used: SECTOR, clock: None }));

// ---------------------------------------------------------------- ora

/// Ora ricevuta dal Pi (intestazione `Date`).
pub fn set_time(unix: u32) {
    let up = Instant::now().as_secs();
    critical_section::with(|cs| STATE.borrow_ref_mut(cs).clock = Some((unix, up)));
}

/// Ora attuale, se il Pi l'ha già data.
pub fn now() -> Option<u32> {
    let up = Instant::now().as_secs();
    critical_section::with(|cs| STATE.borrow_ref(cs).clock).map(|(unix, at)| unix + (up - at) as u32)
}

// ---------------------------------------------------------------- formato

fn encode_boot(b: &Boot) -> [u8; REC] {
    let mut r = [0u8; REC];
    r[0] = KIND_BOOT;
    r[1] = b.reason as u8;
    r[2] = b.raw;
    r[4..8].copy_from_slice(&b.seq.to_le_bytes());
    let v = b.version.as_bytes();
    let n = v.len().min(8);
    r[8..8 + n].copy_from_slice(&v[..n]);
    r
}

fn encode_alive(a: &Alive) -> [u8; REC] {
    let mut r = [0u8; REC];
    r[0] = KIND_ALIVE;
    r[4..8].copy_from_slice(&a.uptime.to_le_bytes());
    r[8..12].copy_from_slice(&a.unix.unwrap_or(0).to_le_bytes());
    r[12..16].copy_from_slice(&a.last_ok.unwrap_or(u32::MAX).to_le_bytes());
    r
}

fn word(r: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([r[at], r[at + 1], r[at + 2], r[at + 3]])
}

/// Voci del settore, e byte usati (fino alla prima voce ancora cancellata).
fn parse(sector: &[u8]) -> (Vec<Boot>, usize) {
    let mut boots: Vec<Boot> = Vec::new();
    for (i, r) in sector.as_chunks::<REC>().0.iter().enumerate() {
        if r.iter().all(|&b| b == 0xFF) {
            return (boots, i * REC);
        }
        match r[0] {
            KIND_BOOT => {
                let version = r[8..16].iter().take_while(|&&b| b != 0).map(|&b| b as char).collect();
                boots.push(Boot {
                    seq: word(r, 4),
                    reason: Reason::from_code(r[1]),
                    raw: r[2],
                    version,
                    alive: None,
                    started: None,
                });
            }
            KIND_ALIVE => {
                if let Some(b) = boots.last_mut() {
                    let a = Alive {
                        uptime: word(r, 4),
                        unix: Some(word(r, 8)).filter(|&t| t != 0),
                        last_ok: Some(word(r, 12)).filter(|&t| t != u32::MAX),
                    };
                    if b.started.is_none() {
                        b.started = a.unix.map(|t| t.saturating_sub(a.uptime));
                    }
                    b.alive = Some(a);
                }
            }
            // voce rovinata (corrente mancata durante la scrittura): la salto
            _ => {}
        }
    }
    (boots, sector.len())
}

/// Le voci da riscrivere dopo aver cancellato il settore: gli ultimi avvii con il loro ultimo
/// segno di vita (e il primo con l'ora, perché resti l'ora dell'avvio).
fn compacted(boots: &[Boot]) -> Vec<u8> {
    let mut out = Vec::new();
    for b in &boots[boots.len().saturating_sub(KEEP)..] {
        out.extend_from_slice(&encode_boot(b));
        if let (Some(start), Some(a)) = (b.started, b.alive)
            && a.unix.is_none_or(|t| t.saturating_sub(a.uptime) != start)
        {
            // segno di vita "finto" all'avvio, solo per conservarne l'ora
            out.extend_from_slice(&encode_alive(&Alive { uptime: 0, unix: Some(start), last_ok: None }));
        }
        if let Some(a) = b.alive {
            out.extend_from_slice(&encode_alive(&a));
        }
    }
    out
}

// ---------------------------------------------------------------- flash

fn with_region<R>(
    flash: &mut FlashStorage<'_>,
    f: impl FnOnce(&mut partitions::FlashRegion<'_, '_>) -> Result<R, partitions::Error>,
) -> Result<R, partitions::Error> {
    let mut pt_buf = [0u8; partitions::PARTITION_TABLE_MAX_LEN];
    let pt = partitions::read_partition_table(flash, &mut pt_buf)?;
    let entry = pt
        .find_partition(PartitionType::Data(DataPartitionSubType::Nvs))?
        .ok_or(partitions::Error::Invalid)?;
    let mut region = entry.as_flash_region(flash)?;
    if region.partition_size() < OFFSET as usize + SECTOR {
        return Err(partitions::Error::Invalid);
    }
    f(&mut region)
}

/// Aggiunge una voce; se il settore è pieno, o la voce non si rilegge uguale (byte non
/// cancellati), cancella e riscrive gli ultimi avvii (`st.boots` contiene già la voce nuova).
fn append(flash: &mut FlashStorage<'_>, st: &mut State, rec: &[u8; REC]) {
    let res = with_region(flash, |region| {
        if st.used + REC <= SECTOR {
            region.write(OFFSET + st.used as u32, rec)?;
            let mut back = [0u8; REC];
            region.read(OFFSET + st.used as u32, &mut back)?;
            if &back == rec {
                st.used += REC;
                return Ok(());
            }
            warn!("registro dei riavvii: voce non scritta bene, riscrivo il settore");
        }
        let data = compacted(&st.boots);
        region.erase(OFFSET, OFFSET + SECTOR as u32)?;
        region.write(OFFSET, &data)?;
        st.used = data.len();
        Ok(())
    });
    if let Err(e) = res {
        warn!("registro dei riavvii non scritto: {e:?}");
    }
}

/// All'avvio: legge il registro e aggiunge questo avvio.
pub fn init(flash: &mut FlashStorage<'_>, reason: Reason, raw: u8) {
    let mut sector = alloc::vec![0u8; SECTOR];
    let (mut boots, used) = match with_region(flash, |r| r.read(OFFSET, &mut sector)) {
        Ok(()) => parse(&sector),
        Err(e) => {
            warn!("registro dei riavvii non leggibile: {e:?}");
            (Vec::new(), SECTOR)
        }
    };
    let seq = boots.last().map_or(1, |b| b.seq.wrapping_add(1));
    let boot = Boot { seq, reason, raw, version: crate::config::VERSION.into(), alive: None, started: None };
    let rec = encode_boot(&boot);
    boots.push(boot);
    let skip = boots.len().saturating_sub(KEEP);
    boots.drain(..skip);
    if let Some(prev) = boots.iter().rev().nth(1) {
        info!(
            "avvio n. {seq}; il precedente (n. {}) è rimasto acceso almeno {} min",
            prev.seq,
            prev.alive.map_or(0, |a| a.uptime / 60)
        );
    }
    let mut st = State { boots, used, clock: None };
    append(flash, &mut st, &rec);
    critical_section::with(|cs| {
        let mut cur = STATE.borrow_ref_mut(cs);
        cur.boots = st.boots;
        cur.used = st.used;
    });
}

/// Aggiunge un segno di vita dell'avvio in corso.
pub fn mark(flash: &mut FlashStorage<'_>) {
    let a = Alive {
        uptime: Instant::now().as_secs() as u32,
        unix: now(),
        last_ok: crate::watchdog::last_ok().map(|t| t as u32),
    };
    let mut st = critical_section::with(|cs| {
        let mut cur = STATE.borrow_ref_mut(cs);
        if let Some(b) = cur.boots.last_mut() {
            if b.started.is_none() {
                b.started = a.unix.map(|t| t.saturating_sub(a.uptime));
            }
            b.alive = Some(a);
        }
        State { boots: cur.boots.clone(), used: cur.used, clock: None }
    });
    append(flash, &mut st, &encode_alive(&a));
    critical_section::with(|cs| STATE.borrow_ref_mut(cs).used = st.used);
}

/// Gli avvii registrati, dal più recente.
pub fn boots() -> Vec<Boot> {
    critical_section::with(|cs| STATE.borrow_ref(cs).boots.iter().rev().cloned().collect())
}

/// Segni di vita periodici, e uno appena il Pi dà l'ora (così si sa quando è partito).
#[embassy_executor::task]
pub async fn bootlog_task(flash: &'static SharedFlash) {
    let mut last = Instant::now();
    let mut had_time = false;
    loop {
        Timer::after(Duration::from_secs(20)).await;
        let has_time = now().is_some();
        if (has_time && !had_time) || last.elapsed() >= Duration::from_secs(ALIVE_EVERY_SECS) {
            had_time = has_time;
            mark(&mut *flash.lock().await);
            last = Instant::now();
        }
    }
}

// ---------------------------------------------------------------- testo

/// "27/12 11:44" in ora italiana (ora legale dall'ultima domenica di marzo all'ultima di
/// ottobre, alle 01:00 UTC).
pub fn local_time(unix: u32) -> String {
    let t = unix as i64;
    let (y, _, _) = civil(t.div_euclid(86400));
    let last_sunday = |m: u32, last: u32| {
        let d = days(y, m, last);
        let weekday = (d + 4).rem_euclid(7); // 1/1/1970 era giovedì; 0 = domenica
        (d - weekday) * 86400 + 3600
    };
    let dst = (last_sunday(3, 31)..last_sunday(10, 31)).contains(&t);
    let local = t + if dst { 7200 } else { 3600 };
    let (_, m, d) = civil(local.div_euclid(86400));
    let s = local.rem_euclid(86400);
    alloc::format!("{d:02}/{m:02} {:02}:{:02}", s / 3600, s / 60 % 60)
}

/// Giorni dal 1/1/1970 → (anno, mese, giorno). Algoritmo di H. Hinnant.
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// (anno, mese, giorno) → giorni dal 1/1/1970.
fn days(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// "Sun, 27 Dec 2026 10:48:01 GMT" → secondi dal 1970.
pub fn parse_http_date(s: &str) -> Option<u32> {
    let mut it = s.split_whitespace().skip(1);
    let d: u32 = it.next()?.parse().ok()?;
    let month = it.next()?.get(..3)?;
    let m = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        .iter()
        .position(|&n| n == month)? as u32
        + 1;
    let y: i64 = it.next()?.parse().ok()?;
    let mut hms = it.next()?.split(':').map(|p| p.parse::<i64>().ok());
    let (h, mi, se) = (hms.next()??, hms.next()??, hms.next()??);
    let t = days(y, m, d) * 86400 + h * 3600 + mi * 60 + se;
    u32::try_from(t).ok().filter(|_| y >= 2024)
}

fn duration(secs: u32) -> String {
    if secs < 3600 {
        alloc::format!("{} min", secs / 60)
    } else if secs < 2 * 86400 {
        alloc::format!("{} h {} min", secs / 3600, secs / 60 % 60)
    } else {
        alloc::format!("{} giorni {} h", secs / 86400, secs / 3600 % 24)
    }
}

/// Una riga per avvio, dal più recente: (numero, avvio, motivo, durata e invii).
pub fn rows() -> Vec<[String; 4]> {
    let up = Instant::now().as_secs() as u32;
    let current_start = now().map(|t| t.saturating_sub(up));
    let boots = boots();
    boots
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let current = i == 0;
            let started = if current { current_start.or(b.started) } else { b.started };
            let when = started.map(local_time).unwrap_or_else(|| "ora non nota".into());
            let mut reason = String::from(b.reason.text());
            if b.reason == Reason::Other {
                reason.push_str(&alloc::format!(" (codice {})", b.raw));
            }
            let life = if current {
                alloc::format!("in corso, da {}", duration(up))
            } else {
                match b.alive {
                    None => "meno di 1 min (nessun segno di vita)".into(),
                    Some(a) => {
                        let mut s = alloc::format!("acceso almeno {}", duration(a.uptime));
                        if let Some(end) = a.unix {
                            s.push_str(&alloc::format!(", vivo alle {}", local_time(end)));
                        }
                        match a.last_ok {
                            None => s.push_str("; nessun invio riuscito"),
                            Some(ok) if a.uptime.saturating_sub(ok) > 5 * 60 => s.push_str(&alloc::format!(
                                "; ultimo invio riuscito {} prima",
                                duration(a.uptime - ok)
                            )),
                            Some(_) => s.push_str("; inviava"),
                        }
                        s
                    }
                }
            };
            [alloc::format!("{}", b.seq), when, alloc::format!("{reason}, firmware {}", b.version), life]
        })
        .collect()
}

