//! Sensore per cronotermo (ESP32 / ESP32-C3), al posto del vecchio firmware NodeMCU:
//! ogni INTERVAL_SECS legge un BME280 e invia al Raspberry Pi, come il vecchio
//! `httpGETRequest2()`:
//!
//!   POST http://<SERVER>/data3   {"id":"Cantina","11618":"23.12","27651":"1009.00","1":"46.43"}
//!
//! Collegamento del BME280 (I²C, 3,3 V):
//!   ESP32:    SDA = GPIO21, SCL = GPIO22   (LED di stato su GPIO2)
//!   ESP32-C3: SDA = GPIO6,  SCL = GPIO7    (LED di stato su GPIO8, acceso a livello basso)
//!
//! Pagina web dei parametri e aggiornamento via rete: vedi src/web.rs e tools/ota.sh.
//! I parametri cambiati dalla pagina sono salvati in flash (src/config.rs).
//!
//! Senza sensore non invia nulla (per non sporcare i dati della zona), ma ogni ciclo
//! controlla comunque il collegamento con `GET /version`.
//!
//! Se si blocca, o non riesce a inviare per 15 minuti, si riavvia da solo (src/watchdog.rs).

#![no_std]
#![no_main]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]

#[cfg(all(feature = "esp32", feature = "esp32c3"))]
compile_error!("Scegli una sola scheda: --features esp32 oppure --features esp32c3");
#[cfg(not(any(feature = "esp32", feature = "esp32c3")))]
compile_error!("Scegli la scheda: cargo +esp esp32 oppure cargo c3 (vedi .cargo/config.toml)");

mod bme280;
mod bootlog;
mod config;
mod http;
mod sensor;
mod status;
mod watchdog;
mod web;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use embassy_executor::Spawner;
use embassy_net::{Runner, Stack, StackResources};
use embassy_time::{Duration, Instant, Timer};
use esp_backtrace as _;
use esp_hal::clock::CpuClock;
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::rng::Rng;
use esp_hal::rtc_cntl::Rtc;
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;
use esp_radio::wifi::sta::StationConfig;
use esp_hal::flash::{Config as FlashConfig, Flash};
use esp_radio::wifi::{AuthenticationMethodConfig, Config as WifiConfig, Interface, WifiController};
use log::{error, info, warn};
use static_cell::StaticCell;

use crate::config::Config;

extern crate alloc;

esp_bootloader_esp_idf::esp_app_desc!();

/// LED di stato acceso a livello alto (ESP32 DevKit) o basso (ESP32-C3 SuperMini).
const LED_ON: Level = if cfg!(feature = "esp32c3") { Level::Low } else { Level::High };

#[allow(clippy::large_stack_frames, reason = "buffer e risorse dello stack di rete in main")]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();

    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    // esp_hal::init spegne il watchdog del bootloader: lo riaccendo subito, così anche un blocco
    // durante l'avvio fa ripartire il chip
    let mut rtc = Rtc::new(peripherals.RTC_TIMER);
    watchdog::start(&mut rtc);

    #[cfg(feature = "esp32")]
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 98768);
    #[cfg(feature = "esp32c3")]
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 66320);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0);

    let (reason, raw_reason) = watchdog::boot_reason();
    status::update(|st| st.boot = reason.text());
    info!("avvio: {}", reason.text());

    // parametri: salvati in flash dalla pagina web, altrimenti quelli di device.env
    // il driver di esp-hal tiene fermi gli interrupt durante le scritture: sull'ESP32 un
    // interrupt del Wi-Fi a metà scrittura bloccherebbe il chip
    let mut flash = Flash::new(peripherals.FLASH, FlashConfig::default()).expect("flash");
    let config::Loaded { cfg, factory, from_page, factory_saved } = config::load(&mut flash);
    bootlog::init(&mut flash, reason, raw_reason);
    static FLASH: StaticCell<bootlog::SharedFlash> = StaticCell::new();
    let flash: &'static bootlog::SharedFlash = FLASH.init(embassy_sync::mutex::Mutex::new(flash));
    spawner.spawn(watchdog::watchdog_task(rtc, flash).expect("task watchdog"));
    spawner.spawn(bootlog::bootlog_task(flash).expect("task registro riavvii"));
    static CONFIG: StaticCell<Config> = StaticCell::new();
    let cfg: &'static Config = CONFIG.init(cfg);
    info!(
        "cronotermo-sensore {} - zona \"{}\" -> http://{}/data3 ogni {} s (parametri {})",
        config::VERSION,
        cfg.device_id,
        cfg.server,
        cfg.interval_secs,
        if from_page { "salvati dalla pagina" } else { "di fabbrica" }
    );

    // LED e sensore
    #[cfg(feature = "esp32")]
    let (led_pin, sda, scl) = (peripherals.GPIO2, peripherals.GPIO21, peripherals.GPIO22);
    #[cfg(feature = "esp32c3")]
    let (led_pin, sda, scl) = (peripherals.GPIO8, peripherals.GPIO6, peripherals.GPIO7);
    let mut led = Output::new(led_pin, !LED_ON, OutputConfig::default());

    let i2c = I2c::new(peripherals.I2C0, I2cConfig::default().with_frequency(Rate::from_khz(100)))
        .expect("configurazione I2C")
        .with_sda(sda)
        .with_scl(scl);
    // se manca o smette di rispondere viene cercato di nuovo (src/sensor.rs)
    // la correzione della temperatura (TEMP_OFFSET) vale anche per la pagina web
    let mut sensor = sensor::Sensor::new(i2c, cfg.temp_offset());

    // Wi-Fi e rete
    let station = Interface::station();
    let controller = WifiController::new(peripherals.WIFI, Default::default()).expect("inizializzazione Wi-Fi");
    let rng = Rng::new();
    let seed = (rng.random() as u64) << 32 | rng.random() as u64;
    static RESOURCES: StaticCell<StackResources<4>> = StaticCell::new();
    let (stack, runner) = embassy_net::new(
        station,
        embassy_net::Config::dhcpv4(Default::default()),
        RESOURCES.init(StackResources::new()),
        seed,
    );
    spawner.spawn(wifi_task(controller, cfg.networks(&factory)).expect("task Wi-Fi"));
    spawner.spawn(net_task(runner).expect("task rete"));
    spawner.spawn(web::web_task(stack, flash, cfg, from_page, factory_saved).expect("task web"));

    // senza server non si misura, ma la pagina web resta raggiungibile per correggerlo
    let Some(server) = cfg.server_addr().or_else(|| factory.server_addr()) else {
        error!("SERVER non valido (atteso IP:porta): correggilo dalla pagina web o da device.env");
        watchdog::no_sends_expected();
        loop {
            Timer::after(Duration::from_secs(3600)).await;
        }
    };

    let interval = Duration::from_secs(cfg.interval_secs.into());
    let mut buf = [0u8; 1024];
    let mut first = true;
    loop {
        let started = Instant::now();
        wait_for_network(stack).await;

        if first {
            match http::request(stack, server, "GET", "/version", None, &mut buf).await {
                Ok(r) => info!("server {}:{} raggiungibile, versione {}", server.0, server.1, r.body.trim()),
                Err(e) => warn!("server {}:{} non raggiungibile: {e:?}", server.0, server.1),
            }
            first = false;
        }

        match sensor.read() {
            Some(m) => {
                let body = data3_json(cfg, &m);
                info!("misura: {:.2} °C, {:.2} hPa, {:?} % -> {body}", m.temperature, m.pressure, m.humidity);
                match http::request(stack, server, "POST", "/data3", Some(&body), &mut buf).await {
                    Ok(r) if r.status == 200 => {
                        info!("inviata: {}", r.body.trim());
                        sent(true, String::from("OK"));
                        watchdog::sent_ok();
                        blink(&mut led).await;
                    }
                    Ok(r) => {
                        error!("il server ha risposto {}: {}", r.status, r.body.trim());
                        sent(false, format!("HTTP {}", r.status));
                    }
                    Err(e) => {
                        error!("invio non riuscito: {e:?}");
                        sent(false, format!("{e:?}"));
                    }
                }
            }
            // niente da inviare (meglio un buco nel grafico di un valore falso): controllo solo il server
            None => match http::request(stack, server, "GET", "/version", None, &mut buf).await {
                Ok(r) => info!("collegamento ok (server {}), nessuna misura valida: niente da inviare", r.body.trim()),
                Err(e) => warn!("server non raggiungibile: {e:?}"),
            },
        }

        let elapsed = Instant::now() - started;
        Timer::after(interval.checked_sub(elapsed).unwrap_or(Duration::from_secs(1))).await;
    }
}

fn sent(ok: bool, message: String) {
    status::update(|st| st.send = Some((ok, message, Instant::now())));
}

/// Lo stesso corpo del vecchio firmware: valori come stringhe con due decimali.
fn data3_json(cfg: &Config, m: &bme280::Measurement) -> String {
    let mut body = format!("{{\"id\":\"{}\"", cfg.device_id);
    let mut field = |key: &str, value: Option<f32>| {
        if let (false, Some(v)) = (key.is_empty(), value) {
            body.push_str(&format!(",\"{key}\":\"{v:.2}\""));
        }
    };
    field(&cfg.key_temp, Some(m.temperature));
    field(&cfg.key_pressure, Some(m.pressure));
    field(&cfg.key_humidity, m.humidity);
    body.push('}');
    body
}

async fn blink(led: &mut Output<'_>) {
    led.set_level(LED_ON);
    Timer::after(Duration::from_millis(150)).await;
    led.set_level(!LED_ON);
}

async fn wait_for_network(stack: Stack<'_>) {
    if stack.config_v4().is_some() {
        return;
    }
    info!("in attesa della rete...");
    stack.wait_config_up().await;
    if let Some(cfg) = stack.config_v4() {
        info!("indirizzo IP: {}", cfg.address);
    }
}

/// Collega e ricollega il Wi-Fi, provando le reti in ordine (quelle della pagina, poi quelle
/// di device.env).
#[embassy_executor::task]
async fn wifi_task(mut controller: WifiController<'static>, networks: Vec<(String, String)>) {
    if networks.is_empty() {
        error!("nessuna rete Wi-Fi configurata: flasha via USB con un device.env");
        return;
    }
    let mut next = 0;
    loop {
        let (ssid, password) = &networks[next % networks.len()];
        let (ssid, password) = (ssid.as_str(), password.as_str());
        next += 1;
        let auth = if password.is_empty() {
            AuthenticationMethodConfig::Open
        } else {
            AuthenticationMethodConfig::Wpa2Personal(password.try_into().expect("password Wi-Fi troppo lunga"))
        };
        let cfg = WifiConfig::Station(
            StationConfig::default().with_ssid(ssid.try_into().expect("SSID troppo lungo")).with_authentication(auth),
        );
        if let Err(e) = controller.set_config(&cfg) {
            error!("configurazione Wi-Fi \"{ssid}\": {e:?}");
            Timer::after(Duration::from_secs(5)).await;
            continue;
        }
        info!("collegamento a \"{ssid}\"...");
        match controller.connect_async().await {
            Ok(_) => {
                info!("Wi-Fi collegato a \"{ssid}\"");
                status::update(|st| st.wifi = Some(ssid.into()));
                next -= 1; // se cade, si riprova prima la stessa rete
                let _ = controller.wait_for_disconnect_async().await;
                warn!("Wi-Fi \"{ssid}\" scollegato");
                status::update(|st| st.wifi = None);
            }
            Err(e) => warn!("collegamento a \"{ssid}\" non riuscito: {e:?}"),
        }
        Timer::after(Duration::from_secs(3)).await;
    }
}

#[embassy_executor::task]
async fn net_task(mut runner: Runner<'static, Interface>) {
    runner.run().await
}
