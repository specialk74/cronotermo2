//! Gestione del sensore nel tempo: lo cerca finché non c'è, lo reinizializza dopo
//! `MAX_ERRORS` letture fallite di fila e tiene aggiornato lo stato per la pagina web.
//! Ogni ricerca comincia con il comando di reset del BME280 (src/bme280.rs).
//! Lo sblocco del bus I²C (9 impulsi su SCL + STOP) lo fa già esp-hal dopo un timeout.

use alloc::format;
use alloc::string::String;

use embassy_time::{Delay, Instant};
use embedded_hal::delay::DelayNs;
use embedded_hal::i2c::I2c;
use log::{error, info, warn};

use crate::bme280::{Bme280, Measurement};
use crate::status;

/// Letture fallite di fila prima di ricominciare da capo (ricerca e calibrazione).
const MAX_ERRORS: u8 = 3;

enum State<I> {
    Present(Bme280<I>),
    Absent(I),
    /// solo durante i passaggi di stato
    Moving,
}

pub struct Sensor<I> {
    state: State<I>,
    errors: u8,
    /// correzione della temperatura, °C
    offset: f32,
}

impl<I: I2c> Sensor<I> {
    pub fn new(i2c: I, offset: f32) -> Self {
        let mut s = Sensor { state: State::Absent(i2c), errors: 0, offset };
        if !s.probe() {
            warn!("nessun BME280/BMP280 su I2C: lo cerco a ogni ciclo, intanto controllo solo il collegamento");
            lost();
        }
        s
    }

    /// Una misura valida e già corretta, oppure `None` (sensore assente o lettura fallita).
    pub fn read(&mut self) -> Option<Measurement> {
        if let State::Absent(_) = self.state
            && !self.probe()
        {
            return None;
        }
        let State::Present(dev) = &mut self.state else { return None };
        match dev.measure(|ms| Delay.delay_ms(ms)) {
            Ok(m) => {
                let m = m.corrected(self.offset);
                if self.errors > 0 {
                    info!("sensore: lettura di nuovo valida dopo {} errori", self.errors);
                }
                self.errors = 0;
                status::update(|st| {
                    st.sensor_lost = None;
                    st.measurement = Some((m, Instant::now()));
                });
                Some(m)
            }
            Err(e) => {
                self.errors += 1;
                error!("lettura del sensore non riuscita ({}/{MAX_ERRORS}): {e:?}", self.errors);
                if self.errors == 1 {
                    lost();
                }
                if self.errors >= MAX_ERRORS {
                    warn!("sensore: {MAX_ERRORS} errori di fila, lo cerco di nuovo da capo");
                    if let State::Present(dev) = core::mem::replace(&mut self.state, State::Moving) {
                        self.state = State::Absent(dev.release());
                    }
                    self.errors = 0;
                    self.probe();
                }
                None
            }
        }
    }

    /// Cerca il sensore e ne legge la calibrazione; true se trovato.
    fn probe(&mut self) -> bool {
        let State::Absent(i2c) = core::mem::replace(&mut self.state, State::Moving) else {
            return true;
        };
        match Bme280::probe(i2c, |ms| Delay.delay_ms(ms)) {
            Ok(dev) => {
                let desc = format!("{} (0x{:02x})", dev.model(), dev.address());
                info!("sensore {desc} trovato");
                status::update(|st| st.sensor = Some(desc));
                self.state = State::Present(dev);
                true
            }
            Err((i2c, _)) => {
                self.state = State::Absent(i2c);
                false
            }
        }
    }
}

/// Segna l'inizio di un periodo senza letture valide (se non era già segnato).
fn lost() {
    status::update(|st| {
        if st.sensor_lost.is_none() {
            st.sensor_lost = Some(Instant::now());
        }
    });
}

/// Descrizione per la pagina: modello, oppure da quanto non risponde.
pub fn describe(sensor: &Option<String>, lost: Option<Instant>) -> String {
    match (sensor, lost) {
        (_, Some(t)) => {
            let s = (Instant::now() - t).as_secs();
            let since = if s < 120 { format!("{s} s") } else { format!("{} min", s / 60) };
            match sensor {
                Some(model) => format!("⚠️ {model} non risponde da {since}"),
                None => format!("⚠️ non trovato (lo cerco da {since})"),
            }
        }
        (Some(model), None) => model.clone(),
        (None, None) => "non trovato".into(),
    }
}
