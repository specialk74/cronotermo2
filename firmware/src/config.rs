//! Configurazione del dispositivo, in due blocchi nella partizione `nvs` della flash:
//!
//! - **di fabbrica** (settore 1): quella di `device.env`, token compreso. La scrive il firmware
//!   compilato con un `device.env` (flash via USB o OTA da `tools/ota.sh`) quando non c'è o è
//!   diversa. Il firmware generico della CI (`DEVICE_ENV=none`) non ha configurazione propria
//!   e usa questa: per questo può essere lo stesso binario per tutti i sensori.
//! - **della pagina** (settore 0): i parametri cambiati da `src/web.rs`; il ripristino la
//!   cancella e si torna a quella di fabbrica.
//!
//! Formato di ogni blocco: magic (`CTF1` / `CTS1`), lunghezza (u16 LE), testo `CHIAVE=valore`
//! una per riga, primi 8 byte dello SHA-256 del testo. Un blocco assente o rovinato non conta.
//!
//! Le reti Wi-Fi di fabbrica restano sempre come ultima scelta: una rete sbagliata salvata
//! dalla pagina non rende il sensore irraggiungibile. Il token si cambia solo da device.env.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use esp_bootloader_esp_idf::partitions::{self, DataPartitionSubType, FlashStorage, PartitionType};
use sha2::{Digest, Sha256};

/// Versione del firmware: quella della CI (tools/version.sh), oppure `<Cargo.toml>-dev` per
/// una compilazione locale, che il Pi sostituisce con quella della release.
pub const VERSION: &str = match option_env!("CRONOTERMO_FW_VERSION") {
    Some(v) => v,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};

/// Un blocco di configurazione nella partizione nvs.
#[derive(Clone, Copy)]
struct Block {
    magic: &'static [u8; 4],
    offset: u32,
}
const USER: Block = Block { magic: b"CTS1", offset: 0 };
const FACTORY: Block = Block { magic: b"CTF1", offset: 0x1000 };
const MAX_LEN: usize = 2048;
/// Dimensione di un settore della flash: si cancella solo un settore intero.
const SECTOR: u32 = 0x1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Zona: il Pi salva in `<device_id><AAAA><GGG>.csv`.
    pub device_id: String,
    /// `IP:porta` del Raspberry Pi.
    pub server: String,
    pub key_temp: String,
    pub key_pressure: String,
    pub key_humidity: String,
    pub interval_secs: u32,
    /// Correzione della temperatura in decimi di °C (es. -20 = -2,0 °C): compensa il calore
    /// della scheda o la tolleranza del sensore. In decimi per poter confrontare le config.
    pub temp_offset_tenths: i16,
    pub wifi_ssid: String,
    pub wifi_password: String,
    pub wifi_ssid2: String,
    pub wifi_password2: String,
    /// Segreto per la pagina dei parametri, `POST /ota` e `POST /rollback`.
    pub ota_token: String,
}

/// Nome nel formato salvato (uguale a device.env), etichetta della pagina, è una password.
pub const FIELDS: [(&str, &str, bool); 11] = [
    ("DEVICE_ID", "Zona (nome del file sul Pi)", false),
    ("SERVER", "Server (IP:porta)", false),
    ("KEY_TEMP", "Colonna temperatura", false),
    ("KEY_PRESSURE", "Colonna pressione", false),
    ("KEY_HUMIDITY", "Colonna umidità", false),
    ("INTERVAL_SECS", "Intervallo di misura (s)", false),
    ("TEMP_OFFSET", "Correzione temperatura (°C, es. -2.0)", false),
    ("WIFI_SSID", "Rete Wi-Fi", false),
    ("WIFI_PASSWORD", "Password Wi-Fi", true),
    ("WIFI_SSID2", "Rete Wi-Fi di riserva", false),
    ("WIFI_PASSWORD2", "Password Wi-Fi di riserva", true),
];

impl Config {
    /// Quella compilata da device.env (vuota nel firmware generico).
    fn compiled() -> Self {
        Config {
            device_id: env!("CFG_DEVICE_ID").into(),
            server: env!("CFG_SERVER").into(),
            key_temp: env!("CFG_KEY_TEMP").into(),
            key_pressure: env!("CFG_KEY_PRESSURE").into(),
            key_humidity: env!("CFG_KEY_HUMIDITY").into(),
            interval_secs: env!("CFG_INTERVAL_SECS").parse().unwrap_or(60),
            temp_offset_tenths: parse_offset(env!("CFG_TEMP_OFFSET")).unwrap_or(0),
            wifi_ssid: env!("CFG_WIFI_SSID").into(),
            wifi_password: env!("CFG_WIFI_PASSWORD").into(),
            wifi_ssid2: env!("CFG_WIFI_SSID2").into(),
            wifi_password2: env!("CFG_WIFI_PASSWORD2").into(),
            ota_token: env!("CFG_OTA_TOKEN").into(),
        }
    }

    /// Ha almeno quello che serve per lavorare (zona e rete).
    pub fn is_configured(&self) -> bool {
        !self.device_id.is_empty() && !self.wifi_ssid.is_empty()
    }

    pub fn get(&self, key: &str) -> String {
        match key {
            "DEVICE_ID" => self.device_id.clone(),
            "SERVER" => self.server.clone(),
            "KEY_TEMP" => self.key_temp.clone(),
            "KEY_PRESSURE" => self.key_pressure.clone(),
            "KEY_HUMIDITY" => self.key_humidity.clone(),
            "INTERVAL_SECS" => self.interval_secs.to_string(),
            "TEMP_OFFSET" => format_offset(self.temp_offset_tenths),
            "WIFI_SSID" => self.wifi_ssid.clone(),
            "WIFI_PASSWORD" => self.wifi_password.clone(),
            "WIFI_SSID2" => self.wifi_ssid2.clone(),
            "WIFI_PASSWORD2" => self.wifi_password2.clone(),
            "OTA_TOKEN" => self.ota_token.clone(),
            _ => String::new(),
        }
    }

    /// Imposta un campo controllandone il valore; errore in italiano per la pagina.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let value = value.trim();
        if value.contains(['\n', '\r']) {
            return Err(alloc::format!("{key}: a capo non ammesso"));
        }
        let column = |v: &str| -> Result<String, String> {
            if v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                Ok(v.into())
            } else {
                Err(alloc::format!("{key}: solo lettere, cifre, _ e -"))
            }
        };
        match key {
            "DEVICE_ID" => {
                if value.is_empty() || !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                    return Err("Zona: obbligatoria, solo lettere, cifre, _ e -".into());
                }
                self.device_id = value.into();
            }
            "SERVER" => {
                parse_server(value).ok_or("Server: atteso IP:porta, es. 192.168.1.187:9099")?;
                self.server = value.into();
            }
            "KEY_TEMP" => {
                if value.is_empty() {
                    return Err("Colonna temperatura: obbligatoria".into());
                }
                self.key_temp = column(value)?;
            }
            "KEY_PRESSURE" => self.key_pressure = column(value)?,
            "KEY_HUMIDITY" => self.key_humidity = column(value)?,
            "INTERVAL_SECS" => {
                self.interval_secs = value
                    .parse()
                    .ok()
                    .filter(|v| (5..=3600).contains(v))
                    .ok_or("Intervallo: da 5 a 3600 secondi")?;
            }
            "TEMP_OFFSET" => {
                self.temp_offset_tenths =
                    parse_offset(value).ok_or("Correzione temperatura: da -10 a 10 °C, es. -2.0")?;
            }
            "WIFI_SSID" | "WIFI_SSID2" => {
                if value.len() > 32 {
                    return Err("Rete Wi-Fi: al massimo 32 caratteri".into());
                }
                if key == "WIFI_SSID" {
                    if value.is_empty() {
                        return Err("Rete Wi-Fi: obbligatoria".into());
                    }
                    self.wifi_ssid = value.into();
                } else {
                    self.wifi_ssid2 = value.into();
                }
            }
            "WIFI_PASSWORD" | "WIFI_PASSWORD2" => {
                if !value.is_empty() && !(8..=63).contains(&value.len()) {
                    return Err("Password Wi-Fi: da 8 a 63 caratteri (vuota = rete aperta)".into());
                }
                if key == "WIFI_PASSWORD" {
                    self.wifi_password = value.into();
                } else {
                    self.wifi_password2 = value.into();
                }
            }
            "OTA_TOKEN" => {
                if !value.is_empty() && !(16..=64).contains(&value.len()) {
                    return Err("Token: da 16 a 64 caratteri".into());
                }
                self.ota_token = column(value)?;
            }
            _ => return Err(alloc::format!("campo sconosciuto {key}")),
        }
        Ok(())
    }

    /// Correzione della temperatura in °C.
    pub fn temp_offset(&self) -> f32 {
        self.temp_offset_tenths as f32 / 10.0
    }

    pub fn server_addr(&self) -> Option<(core::net::Ipv4Addr, u16)> {
        parse_server(&self.server)
    }

    /// Reti da provare in ordine: quelle configurate, poi quelle di fabbrica.
    pub fn networks(&self, factory: &Config) -> Vec<(String, String)> {
        let d = factory;
        let mut list: Vec<(String, String)> = Vec::new();
        for (s, p) in [
            (&self.wifi_ssid, &self.wifi_password),
            (&self.wifi_ssid2, &self.wifi_password2),
            (&d.wifi_ssid, &d.wifi_password),
            (&d.wifi_ssid2, &d.wifi_password2),
        ] {
            if !s.is_empty() && !list.iter().any(|(ls, lp)| ls == s && lp == p) {
                list.push((s.clone(), p.clone()));
            }
        }
        list
    }

    /// Testo del blocco; il token solo in quello di fabbrica.
    fn serialize(&self, with_token: bool) -> String {
        let mut text = String::new();
        let token = with_token.then_some("OTA_TOKEN");
        for key in FIELDS.iter().map(|(k, _, _)| *k).chain(token) {
            text.push_str(key);
            text.push('=');
            text.push_str(&self.get(key));
            text.push('\n');
        }
        text
    }

    /// Applica un blocco salvato sopra `base`.
    fn parse(base: &Config, text: &str, with_token: bool) -> Self {
        let mut cfg = base.clone();
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                if k == "OTA_TOKEN" && !with_token {
                    continue;
                }
                // un valore non più valido resta quello di base
                let _ = cfg.set(k, v);
            }
        }
        cfg
    }
}

fn parse_server(s: &str) -> Option<(core::net::Ipv4Addr, u16)> {
    let (ip, port) = s.split_once(':')?;
    Some((ip.parse().ok()?, port.parse().ok().filter(|p| *p > 0)?))
}

/// "-2", "-2.0", "-2,0", "+1.5", "" → decimi di °C, entro ±10 °C.
fn parse_offset(s: &str) -> Option<i16> {
    let s = s.trim();
    if s.is_empty() {
        return Some(0);
    }
    let v: f32 = s.replace(',', ".").parse().ok()?;
    let tenths = v * 10.0;
    let rounded = (if tenths < 0.0 { tenths - 0.5 } else { tenths + 0.5 }) as i16;
    (v.is_finite() && (-100..=100).contains(&rounded)).then_some(rounded)
}

fn format_offset(tenths: i16) -> String {
    let sign = if tenths < 0 { "-" } else { "" };
    let a = tenths.unsigned_abs();
    alloc::format!("{sign}{}.{}", a / 10, a % 10)
}

fn checksum(text: &[u8]) -> [u8; 8] {
    let digest = Sha256::digest(text);
    let mut out = [0u8; 8];
    out.copy_from_slice(&digest[..8]);
    out
}

fn with_nvs<R>(
    flash: &mut FlashStorage<'_>,
    f: impl FnOnce(&mut partitions::FlashRegion<'_, '_>) -> Result<R, partitions::Error>,
) -> Result<R, partitions::Error> {
    let mut pt_buf = [0u8; partitions::PARTITION_TABLE_MAX_LEN];
    let pt = partitions::read_partition_table(flash, &mut pt_buf)?;
    let entry = pt
        .find_partition(PartitionType::Data(DataPartitionSubType::Nvs))?
        .ok_or(partitions::Error::Invalid)?;
    f(&mut entry.as_flash_region(flash)?)
}

/// Cancella il settore del blocco (un blocco per settore), come serve prima di scriverlo.
fn erase_block(region: &mut partitions::FlashRegion<'_, '_>, block: Block) -> Result<(), partitions::Error> {
    region.erase(block.offset, block.offset + SECTOR)
}

/// Testo di un blocco, se presente e integro.
fn read_block(flash: &mut FlashStorage<'_>, block: Block) -> Result<Option<String>, partitions::Error> {
    with_nvs(flash, |region| {
        let mut head = [0u8; 6];
        region.read(block.offset, &mut head)?;
        if &head[..4] != block.magic {
            return Ok(None);
        }
        let len = u16::from_le_bytes([head[4], head[5]]) as usize;
        if len > MAX_LEN {
            return Ok(None);
        }
        let mut data = alloc::vec![0u8; len + 8];
        region.read(block.offset + 6, &mut data)?;
        let (text, sum) = data.split_at(len);
        if checksum(text) != sum {
            return Ok(None);
        }
        Ok(String::from_utf8(text.into()).ok())
    })
}

fn write_block(flash: &mut FlashStorage<'_>, block: Block, text: &str) -> Result<(), partitions::Error> {
    let mut data = Vec::with_capacity(text.len() + 14);
    data.extend_from_slice(block.magic);
    data.extend_from_slice(&(text.len() as u16).to_le_bytes());
    data.extend_from_slice(text.as_bytes());
    data.extend_from_slice(&checksum(text.as_bytes()));
    // la flash si scrive a parole da 4 byte: il resto resta 0xFF, come dopo la cancellazione
    data.resize(data.len().next_multiple_of(4), 0xFF);
    with_nvs(flash, |region| {
        erase_block(region, block)?;
        region.write(block.offset, &data)
    })
}

pub struct Loaded {
    /// quella in uso
    pub cfg: Config,
    /// quella di fabbrica: reti di riserva e destinazione del ripristino
    pub factory: Config,
    /// `cfg` viene dalla pagina web
    pub from_page: bool,
    /// la configurazione di fabbrica è in flash (serve al firmware generico della CI)
    pub factory_saved: bool,
}

/// Legge i due blocchi; se il firmware è compilato con un device.env, aggiorna quello di
/// fabbrica.
pub fn load(flash: &mut FlashStorage<'_>) -> Loaded {
    let compiled = Config::compiled();
    let read = |flash: &mut FlashStorage<'_>, block| {
        read_block(flash, block).unwrap_or_else(|e| {
            log::warn!("configurazione: partizione nvs non leggibile ({e:?})");
            None
        })
    };

    let stored = read(flash, FACTORY).map(|t| Config::parse(&compiled, &t, true));
    let mut factory_saved = stored.is_some();
    let factory = if compiled.is_configured() {
        if stored.as_ref() != Some(&compiled) {
            factory_saved = match write_block(flash, FACTORY, &compiled.serialize(true)) {
                // riletta: deve tornare uguale
                Ok(()) => read(flash, FACTORY).map(|t| Config::parse(&compiled, &t, true)).as_ref() == Some(&compiled),
                Err(e) => {
                    log::error!("configurazione di fabbrica non salvata: {e:?}");
                    false
                }
            };
            if factory_saved {
                log::info!("configurazione di fabbrica salvata in flash (da device.env)");
            }
        }
        compiled
    } else {
        stored.unwrap_or_else(|| {
            log::error!("firmware generico senza configurazione di fabbrica in flash: flasha via USB con un device.env");
            compiled
        })
    };

    match read(flash, USER).map(|t| Config::parse(&factory, &t, false)) {
        Some(mut cfg) => {
            cfg.ota_token = factory.ota_token.clone();
            Loaded { cfg, factory, from_page: true, factory_saved }
        }
        None => Loaded { cfg: factory.clone(), factory, from_page: false, factory_saved },
    }
}

/// Parametri della pagina web.
pub fn save(flash: &mut FlashStorage<'_>, cfg: &Config) -> Result<(), partitions::Error> {
    write_block(flash, USER, &cfg.serialize(false))
}

/// Torna alla configurazione di fabbrica cancellando i parametri della pagina.
pub fn reset(flash: &mut FlashStorage<'_>) -> Result<(), partitions::Error> {
    with_nvs(flash, |region| erase_block(region, USER))
}
