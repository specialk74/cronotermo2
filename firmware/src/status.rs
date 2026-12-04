//! Stato del sensore mostrato dalla pagina web (aggiornato dal ciclo di misura e dal Wi-Fi).

use alloc::string::String;
use core::cell::RefCell;

use critical_section::Mutex;
use embassy_time::Instant;

use crate::bme280::Measurement;

pub struct Status {
    pub wifi: Option<String>,
    pub sensor: Option<&'static str>,
    pub measurement: Option<(Measurement, Instant)>,
    /// esito dell'ultimo invio al Pi, messaggio, quando
    pub send: Option<(bool, String, Instant)>,
}

static STATUS: Mutex<RefCell<Status>> =
    Mutex::new(RefCell::new(Status { wifi: None, sensor: None, measurement: None, send: None }));

pub fn update(f: impl FnOnce(&mut Status)) {
    critical_section::with(|cs| f(&mut STATUS.borrow_ref_mut(cs)));
}

pub fn read<R>(f: impl FnOnce(&Status) -> R) -> R {
    critical_section::with(|cs| f(&STATUS.borrow_ref(cs)))
}
