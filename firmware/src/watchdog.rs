//! Due protezioni contro un sensore acceso che non manda più niente al Pi. È successo dopo
//! il blackout del 23/12/2026: niente dati finché il sensore non è stato spento e riacceso.
//!
//! - **Watchdog hardware** (RWDT): se il programma si blocca del tutto e questo task non
//!   gira per [`HW_TIMEOUT_SECS`], il chip si riavvia da solo.
//! - **Nessun invio riuscito** per [`NO_SEND_LIMIT_SECS`]: riavvio software, che riparte da
//!   capo con Wi-Fi, rete, bus I²C e sensore. Vale anche quando il Pi è spento o il sensore
//!   manca: riavviarsi ogni 15 minuti non fa danni.
//!
//! Il motivo dell'ultimo riavvio compare nella pagina web ([`boot_reason`]). Per distinguere
//! il riavvio di questo modulo dagli altri riavvii software (OTA, parametri) si lascia un
//! segno nella RAM RTC, che resta valida durante un riavvio software.

use core::cell::Cell;

use critical_section::Mutex;
use embassy_time::{Duration, Instant, Timer};
use esp_hal::rtc_cntl::{Rtc, RwdtStage};
use log::{info, warn};

/// Il task deve girare almeno una volta ogni tanti secondi, altrimenti il chip si riavvia.
const HW_TIMEOUT_SECS: u64 = 60;
/// Senza un invio riuscito per tanto tempo (anche dopo l'accensione), riavvio software.
pub const NO_SEND_LIMIT_SECS: u64 = 15 * 60;
/// Ogni quanto controlla e "nutre" il watchdog hardware.
const CHECK_EVERY: Duration = Duration::from_secs(5);

/// Il segno lasciato prima del riavvio "nessun invio"; altri valori (anche a caso, dopo
/// un'accensione) non significano niente.
const MARK_NO_SEND: u32 = 0x5E4D_0F15;

#[esp_hal::ram(unstable(rtc_fast, persistent))]
static mut RESTART_MARK: u32 = 0;

/// Istante dell'ultimo invio riuscito al Pi, in secondi dall'avvio (0 = nessuno).
static LAST_OK: Mutex<Cell<u64>> = Mutex::new(Cell::new(0));

/// Il ciclo di misura chiama questa funzione dopo ogni invio riuscito (HTTP 200).
pub fn sent_ok() {
    let now = Instant::now().as_secs();
    critical_section::with(|cs| LAST_OK.borrow(cs).set(now));
}

/// Da qui in poi non ci si aspettano invii (manca l'indirizzo del server): niente riavvii
/// per "nessun invio", che interromperebbero chi lo sta correggendo dalla pagina web.
pub fn no_sends_expected() {
    critical_section::with(|cs| LAST_OK.borrow(cs).set(u64::MAX));
}

/// Avvia il watchdog hardware: da qui in poi [`watchdog_task`] deve girare.
pub fn start(rtc: &mut Rtc<'_>) {
    rtc.rwdt.set_timeout(RwdtStage::Stage0, esp_hal::time::Duration::from_secs(HW_TIMEOUT_SECS));
    rtc.rwdt.enable();
    info!(
        "watchdog: riavvio se bloccato per {HW_TIMEOUT_SECS} s o senza invii riusciti per {} min",
        NO_SEND_LIMIT_SECS / 60
    );
}

#[embassy_executor::task]
pub async fn watchdog_task(mut rtc: Rtc<'static>) {
    loop {
        rtc.rwdt.feed();
        let last = critical_section::with(|cs| LAST_OK.borrow(cs).get());
        let idle = Instant::now().as_secs().saturating_sub(last);
        if idle >= NO_SEND_LIMIT_SECS {
            warn!("watchdog: nessun invio riuscito da {} min, riavvio", idle / 60);
            // SAFETY: un solo scrittore (questo task), subito prima del riavvio
            unsafe { (&raw mut RESTART_MARK).write_volatile(MARK_NO_SEND) };
            Timer::after(Duration::from_millis(200)).await;
            esp_hal::system::software_reset();
        }
        Timer::after(CHECK_EVERY).await;
    }
}

/// Perché il chip si è (ri)avviato, in parole; da chiamare una volta all'avvio (cancella il
/// segno lasciato da questo modulo).
pub fn boot_reason() -> &'static str {
    // SAFETY: letto e cancellato all'avvio, prima che parta il task che lo scrive
    let mark = unsafe { (&raw const RESTART_MARK).read_volatile() };
    unsafe { (&raw mut RESTART_MARK).write_volatile(0) };
    let reason = esp_hal::system::reset_reason();
    let name = alloc::format!("{reason:?}").to_ascii_lowercase();
    describe(mark == MARK_NO_SEND, &name)
}

/// `name`: il nome del motivo dato dal chip (le varianti cambiano tra ESP32 ed ESP32-C3).
fn describe(no_send_mark: bool, name: &str) -> &'static str {
    if name.contains("wdt") {
        "watchdog: programma bloccato"
    } else if name.contains("sw") && no_send_mark {
        "automatico: nessun invio riuscito per 15 min"
    } else if name.contains("brownout") {
        "calo di tensione"
    } else if name.contains("poweron") {
        "accensione"
    } else if name.contains("sw") {
        "software (aggiornamento o parametri)"
    } else {
        "altro"
    }
}
