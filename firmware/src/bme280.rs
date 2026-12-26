//! Driver minimale per BME280 (temperatura, pressione, umidità) e BMP280 (senza umidità)
//! su I²C, in modalità "forced": una misura a richiesta. Formule di compensazione in
//! virgola mobile dal datasheet Bosch (BST-BME280-DS002, §8.1).

use embedded_hal::i2c::I2c;

const REG_ID: u8 = 0xD0;
const REG_RESET: u8 = 0xE0;
/// Scritto in REG_RESET: stesso effetto di un'accensione.
const RESET_CMD: u8 = 0xB6;
const REG_CALIB_TP: u8 = 0x88;
const REG_CALIB_H: u8 = 0xE1;
const REG_CTRL_HUM: u8 = 0xF2;
const REG_STATUS: u8 = 0xF3;
const REG_CTRL_MEAS: u8 = 0xF4;
const REG_DATA: u8 = 0xF7;

const ID_BME280: u8 = 0x60;
const ID_BMP280: [u8; 3] = [0x56, 0x57, 0x58];

#[derive(Clone, Copy, Debug)]
pub struct Measurement {
    /// °C
    pub temperature: f32,
    /// hPa
    pub pressure: f32,
    /// %, solo BME280
    pub humidity: Option<f32>,
}

impl Measurement {
    /// Somma `offset` °C alla temperatura e ricalcola l'umidità relativa a quella temperatura:
    /// la quantità di vapore resta la stessa, cambia la pressione di saturazione (Magnus).
    /// Un sensore scaldato dalla scheda segna più caldo e, per lo stesso motivo, più secco.
    pub fn corrected(self, offset: f32) -> Self {
        if offset == 0.0 {
            return self;
        }
        let measured = self.temperature as f64;
        let real = measured + offset as f64;
        let magnus = |t: f64| 17.62 * t / (243.12 + t);
        let humidity = self
            .humidity
            .map(|h| (h as f64 * exp_small(magnus(measured) - magnus(real))).clamp(0.0, 100.0) as f32);
        Measurement { temperature: real as f32, humidity, ..self }
    }
}

/// e^x per |x| piccolo (qui al massimo ~0,7): serie di Taylor, senza libm.
fn exp_small(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for n in 1..20 {
        term *= x / n as f64;
        sum += term;
    }
    sum
}

#[derive(Default)]
struct Calib {
    t1: f64,
    t2: f64,
    t3: f64,
    p: [f64; 9],
    h1: f64,
    h2: f64,
    h3: f64,
    h4: f64,
    h5: f64,
    h6: f64,
}

pub struct Bme280<I> {
    i2c: I,
    addr: u8,
    humidity: bool,
    calib: Calib,
}

#[derive(Debug)]
pub enum Error<E> {
    I2c(E),
    /// Nessun BME280/BMP280 agli indirizzi 0x76 e 0x77.
    NotFound,
    /// La misura non è terminata in tempo.
    Timeout,
    /// Valori grezzi "non misurato" (0x80000) o risultato fuori dai limiti del sensore:
    /// tipico di un sensore appena riavviato o con un collegamento difettoso.
    InvalidData,
}

impl<E> From<E> for Error<E> {
    fn from(e: E) -> Self {
        Error::I2c(e)
    }
}

impl<I: I2c> Bme280<I> {
    /// Cerca il sensore a 0x76 e 0x77 e ne legge la calibrazione.
    ///
    /// Prima di leggere l'ID manda il comando di reset: un chip rimasto in uno stato strano
    /// (per esempio dopo una corrente tornata a scatti) riparte come appena acceso, senza
    /// doverlo spegnere. `delay_ms` serve ad aspettare che riparta (2 ms dal datasheet).
    pub fn probe(mut i2c: I, mut delay_ms: impl FnMut(u32)) -> Result<Self, (I, Error<I::Error>)> {
        for addr in [0x76, 0x77] {
            // se all'indirizzo non risponde nessuno la scrittura fallisce: si prova comunque l'ID
            if i2c.write(addr, &[REG_RESET, RESET_CMD]).is_ok() {
                delay_ms(5);
            }
            let mut id = [0u8];
            if i2c.write_read(addr, &[REG_ID], &mut id).is_err() {
                continue;
            }
            let humidity = match id[0] {
                ID_BME280 => true,
                x if ID_BMP280.contains(&x) => false,
                _ => continue,
            };
            let mut dev = Bme280 { i2c, addr, humidity, calib: Calib::default() };
            return match dev.read_calibration() {
                Ok(()) => Ok(dev),
                Err(e) => Err((dev.i2c, e)),
            };
        }
        Err((i2c, Error::NotFound))
    }

    pub fn model(&self) -> &'static str {
        if self.humidity { "BME280" } else { "BMP280" }
    }

    pub fn address(&self) -> u8 {
        self.addr
    }

    /// Restituisce il bus I²C, per cercare di nuovo il sensore da capo.
    pub fn release(self) -> I {
        self.i2c
    }

    fn read_calibration(&mut self) -> Result<(), Error<I::Error>> {
        let mut b = [0u8; 26];
        self.i2c.write_read(self.addr, &[REG_CALIB_TP], &mut b)?;
        let u16le = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]) as f64;
        let i16le = |i: usize| i16::from_le_bytes([b[i], b[i + 1]]) as f64;
        let c = &mut self.calib;
        c.t1 = u16le(0);
        c.t2 = i16le(2);
        c.t3 = i16le(4);
        c.p[0] = u16le(6);
        for (k, p) in c.p.iter_mut().enumerate().skip(1) {
            *p = i16le(6 + 2 * k);
        }
        if self.humidity {
            c.h1 = b[25] as f64;
            let mut e = [0u8; 7];
            self.i2c.write_read(self.addr, &[REG_CALIB_H], &mut e)?;
            c.h2 = i16::from_le_bytes([e[0], e[1]]) as f64;
            c.h3 = e[2] as f64;
            c.h4 = (((e[3] as i8 as i16) << 4) | (e[4] & 0x0F) as i16) as f64;
            c.h5 = (((e[5] as i8 as i16) << 4) | (e[4] >> 4) as i16) as f64;
            c.h6 = e[6] as i8 as f64;
        }
        Ok(())
    }

    /// Avvia una misura (oversampling ×1) e restituisce il risultato compensato.
    /// `delay_ms` serve ad aspettare la conversione (circa 10 ms).
    pub fn measure(&mut self, mut delay_ms: impl FnMut(u32)) -> Result<Measurement, Error<I::Error>> {
        if self.humidity {
            // ctrl_hum ha effetto solo dopo una scrittura di ctrl_meas
            self.i2c.write(self.addr, &[REG_CTRL_HUM, 0b001])?;
        }
        // osrs_t ×1, osrs_p ×1, forced mode
        self.i2c.write(self.addr, &[REG_CTRL_MEAS, (0b001 << 5) | (0b001 << 2) | 0b01])?;
        let mut ready = false;
        for _ in 0..20 {
            delay_ms(5);
            let mut status = [0u8];
            self.i2c.write_read(self.addr, &[REG_STATUS], &mut status)?;
            if status[0] & 0b1000 == 0 {
                ready = true;
                break;
            }
        }
        if !ready {
            return Err(Error::Timeout);
        }

        let mut d = [0u8; 8];
        let len = if self.humidity { 8 } else { 6 };
        self.i2c.write_read(self.addr, &[REG_DATA], &mut d[..len])?;
        let adc_p = ((d[0] as u32) << 12 | (d[1] as u32) << 4 | (d[2] as u32) >> 4) as f64;
        let adc_t = ((d[3] as u32) << 12 | (d[4] as u32) << 4 | (d[5] as u32) >> 4) as f64;
        let adc_h = ((d[6] as u32) << 8 | d[7] as u32) as f64;
        // 0x80000 = conversione non eseguita (valore di reset dei registri)
        if adc_t == 524288.0 || adc_p == 524288.0 {
            return Err(Error::InvalidData);
        }
        let m = self.calib.compensate(adc_t, adc_p, self.humidity.then_some(adc_h));
        // campo di misura del BME280: -40…85 °C, 300…1100 hPa
        let plausible = (-40.0..=85.0).contains(&m.temperature) && (300.0..=1100.0).contains(&m.pressure);
        if !plausible {
            return Err(Error::InvalidData);
        }
        Ok(m)
    }
}

impl Calib {
    fn compensate(&self, adc_t: f64, adc_p: f64, adc_h: Option<f64>) -> Measurement {
        // temperatura
        let v1 = (adc_t / 16384.0 - self.t1 / 1024.0) * self.t2;
        let v2 = adc_t / 131072.0 - self.t1 / 8192.0;
        let v2 = v2 * v2 * self.t3;
        let t_fine = v1 + v2;
        let temperature = t_fine / 5120.0;

        // pressione
        let p = &self.p;
        let mut v1 = t_fine / 2.0 - 64000.0;
        let mut v2 = v1 * v1 * p[5] / 32768.0;
        v2 += v1 * p[4] * 2.0;
        v2 = v2 / 4.0 + p[3] * 65536.0;
        v1 = (p[2] * v1 * v1 / 524288.0 + p[1] * v1) / 524288.0;
        v1 = (1.0 + v1 / 32768.0) * p[0];
        let pressure = if v1 == 0.0 {
            0.0
        } else {
            let mut pa = 1048576.0 - adc_p;
            pa = (pa - v2 / 4096.0) * 6250.0 / v1;
            let v1 = p[8] * pa * pa / 2147483648.0;
            let v2 = pa * p[7] / 32768.0;
            pa + (v1 + v2 + p[6]) / 16.0
        };

        // umidità
        let humidity = adc_h.map(|adc_h| {
            let h = t_fine - 76800.0;
            let h = (adc_h - (self.h4 * 64.0 + self.h5 / 16384.0 * h))
                * (self.h2 / 65536.0 * (1.0 + self.h6 / 67108864.0 * h * (1.0 + self.h3 / 67108864.0 * h)));
            let h = h * (1.0 - self.h1 * h / 524288.0);
            h.clamp(0.0, 100.0) as f32
        });

        Measurement { temperature: temperature as f32, pressure: (pressure / 100.0) as f32, humidity }
    }
}
