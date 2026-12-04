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
//! Aggiornamento via rete: vedi src/ota.rs e tools/ota.sh.
//!
//! Senza sensore non invia nulla (per non sporcare i dati della zona), ma ogni ciclo
//! controlla comunque il collegamento con `GET /version`.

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
mod config;
mod http;
mod ota;

use alloc::format;
use alloc::string::String;

use embassy_executor::Spawner;
use embassy_net::{Runner, Stack, StackResources};
use embassy_time::{Delay, Duration, Instant, Timer};
use embedded_hal::delay::DelayNs;
use esp_backtrace as _;
use esp_hal::clock::CpuClock;
use esp_hal::gpio::{Level, Output, OutputConfig};
use esp_hal::i2c::master::{Config as I2cConfig, I2c};
use esp_hal::rng::Rng;
use esp_hal::time::Rate;
use esp_hal::timer::timg::TimerGroup;
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{AuthenticationMethodConfig, Config as WifiConfig, Interface, WifiController};
use log::{error, info, warn};
use static_cell::StaticCell;

extern crate alloc;

esp_bootloader_esp_idf::esp_app_desc!();

/// LED di stato acceso a livello alto (ESP32 DevKit) o basso (ESP32-C3 SuperMini).
const LED_ON: Level = if cfg!(feature = "esp32c3") { Level::Low } else { Level::High };

#[allow(clippy::large_stack_frames, reason = "buffer e risorse dello stack di rete in main")]
#[esp_rtos::main]
async fn main(spawner: Spawner) -> ! {
    esp_println::logger::init_logger_from_env();

    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));

    #[cfg(feature = "esp32")]
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 98768);
    #[cfg(feature = "esp32c3")]
    esp_alloc::heap_allocator!(#[esp_hal::ram(reclaimed)] size: 66320);

    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);

    info!(
        "cronotermo-sensore {} - zona \"{}\" -> http://{}/data3 ogni {} s",
        env!("CARGO_PKG_VERSION"),
        config::DEVICE_ID,
        config::SERVER,
        config::interval_secs()
    );
    let server = config::server().expect("SERVER in device.env non valido (atteso IP:porta)");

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
    let mut sensor = match bme280::Bme280::probe(i2c) {
        Ok(s) => {
            info!("sensore {} trovato all'indirizzo 0x{:02x}", s.model(), s.address());
            Some(s)
        }
        Err((_, e)) => {
            warn!("nessun BME280/BMP280 su I2C ({e:?}): non invierò misure, controllo solo il collegamento");
            None
        }
    };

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
    spawner.spawn(wifi_task(controller).expect("task Wi-Fi"));
    spawner.spawn(net_task(runner).expect("task rete"));
    spawner.spawn(ota::ota_task(stack, peripherals.FLASH).expect("task OTA"));

    let interval = Duration::from_secs(config::interval_secs());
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

        match sensor.as_mut().map(|s| s.measure(|ms| Delay.delay_ms(ms))) {
            Some(Ok(m)) => {
                let body = data3_json(&m);
                info!("misura: {:.2} °C, {:.2} hPa, {:?} % -> {body}", m.temperature, m.pressure, m.humidity);
                match http::request(stack, server, "POST", "/data3", Some(&body), &mut buf).await {
                    Ok(r) if r.status == 200 => {
                        info!("inviata: {}", r.body.trim());
                        blink(&mut led).await;
                    }
                    Ok(r) => error!("il server ha risposto {}: {}", r.status, r.body.trim()),
                    Err(e) => error!("invio non riuscito: {e:?}"),
                }
            }
            Some(Err(e)) => error!("lettura del sensore non riuscita: {e:?}"),
            None => match http::request(stack, server, "GET", "/version", None, &mut buf).await {
                Ok(r) => info!("collegamento ok (server {}), nessun sensore: niente da inviare", r.body.trim()),
                Err(e) => warn!("server non raggiungibile: {e:?}"),
            },
        }

        let elapsed = Instant::now() - started;
        Timer::after(interval.checked_sub(elapsed).unwrap_or(Duration::from_secs(1))).await;
    }
}

/// Lo stesso corpo del vecchio firmware: valori come stringhe con due decimali.
fn data3_json(m: &bme280::Measurement) -> String {
    let mut body = format!("{{\"id\":\"{}\"", config::DEVICE_ID);
    let mut field = |key: &str, value: Option<f32>| {
        if let (false, Some(v)) = (key.is_empty(), value) {
            body.push_str(&format!(",\"{key}\":\"{v:.2}\""));
        }
    };
    field(config::KEY_TEMP, Some(m.temperature));
    field(config::KEY_PRESSURE, Some(m.pressure));
    field(config::KEY_HUMIDITY, m.humidity);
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

/// Collega e ricollega il Wi-Fi, provando le reti di device.env in ordine.
#[embassy_executor::task]
async fn wifi_task(mut controller: WifiController<'static>) {
    let networks = config::NETWORKS.iter().filter(|(ssid, _)| !ssid.is_empty());
    let networks: heapless::Vec<(&str, &str), 2> = networks.copied().collect();
    let mut next = 0;
    loop {
        let (ssid, password) = networks[next % networks.len()];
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
                next -= 1; // se cade, si riprova prima la stessa rete
                let _ = controller.wait_for_disconnect_async().await;
                warn!("Wi-Fi \"{ssid}\" scollegato");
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
