//! Oltre al linker (come il template di esp-generate), legge `device.env`: la
//! configurazione del dispositivo (Wi-Fi, server, chiavi delle colonne, token), che finisce
//! nel binario come variabili d'ambiente di compilazione (`env!` in src/config.rs).
//!
//! `DEVICE_ENV=none` compila un firmware generico, senza configurazione né segreti: è quello
//! della CI, pubblicato nelle release e installato dal Pi via OTA. Usa la configurazione già
//! salvata nella flash del sensore (src/config.rs).

use std::collections::BTreeMap;

/// Chiavi di `device.env`; quelle con valore di default sono facoltative.
const KEYS: &[(&str, Option<&str>)] = &[
    ("DEVICE_ID", None),
    ("SERVER", None),
    ("KEY_TEMP", None),
    ("KEY_PRESSURE", Some("")),
    ("KEY_HUMIDITY", Some("")),
    ("INTERVAL_SECS", Some("60")),
    ("TEMP_OFFSET", Some("0")),
    ("WIFI_SSID", None),
    ("WIFI_PASSWORD", Some("")),
    ("WIFI_SSID2", Some("")),
    ("WIFI_PASSWORD2", Some("")),
    ("OTA_TOKEN", Some("")),
];

fn main() {
    linker_be_nice();
    if std::env::var("TARGET").unwrap_or_default().starts_with("xtensa") {
        check_xtensa_linker_available();
    }
    device_config();
    println!("cargo:rerun-if-env-changed=CRONOTERMO_FW_VERSION");
    // make sure linkall.x is the last linker script (otherwise might cause problems with flip-link)
    println!("cargo:rustc-link-arg=-Tlinkall.x");
}

#[cfg(unix)]
fn check_xtensa_linker_available() {
    println!("cargo:rerun-if-env-changed=PATH");

    let target = std::env::var("TARGET").unwrap_or_default();
    println!(
        "cargo:rerun-if-env-changed={}",
        cargo_linker_env_var(&target)
    );

    let linker = xtensa_linker(&target);

    let error = match std::process::Command::new(&linker)
        .arg("--version")
        .output()
    {
        Ok(_) => return,
        Err(error) => error,
    };

    let export_file = std::env::var("HOME")
        .map(|home| format!("{home}/export-esp.sh"))
        .unwrap_or_else(|_| "$HOME/export-esp.sh".to_string());

    panic!(
        "Xtensa linker `{linker}` was not found in PATH or could not be executed: {error}.\n\n\
         Xtensa targets on Unix require espup's environment export file to be sourced before building.\n\
         Try: `source {export_file}`\n\n\
         If the export file does not exist, run `espup install` first.\n\
         For more details, see:\n\
         https://github.com/esp-rs/espup?tab=readme-ov-file#environment-variables-setup"
    );
}

#[cfg(not(unix))]
fn check_xtensa_linker_available() {}

#[cfg(unix)]
fn xtensa_linker(target: &str) -> String {
    if let Some(linker) = cargo_configured_linker(target) {
        return linker;
    }

    target
        .strip_prefix("xtensa-")
        .and_then(|target| target.strip_suffix("-none-elf"))
        .map(|chip| format!("xtensa-{chip}-elf-gcc"))
        .unwrap_or_else(|| "xtensa-esp32-elf-gcc".to_string())
}

#[cfg(unix)]
fn cargo_configured_linker(target: &str) -> Option<String> {
    std::env::var(cargo_linker_env_var(target)).ok()
}

#[cfg(unix)]
fn cargo_linker_env_var(target: &str) -> String {
    let target = target.replace('-', "_").to_ascii_uppercase();
    format!("CARGO_TARGET_{target}_LINKER")
}

fn linker_be_nice() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        let kind = &args[1];
        let what = &args[2];

        match kind.as_str() {
            "undefined-symbol" => match what.as_str() {
                what if what.starts_with("_defmt_") => {
                    eprintln!();
                    eprintln!(
                        "💡 `defmt` not found - make sure `defmt.x` is added as a linker script and you have included `use defmt_rtt as _;`"
                    );
                    eprintln!();
                }
                "_stack_start" => {
                    eprintln!();
                    eprintln!("💡 Is the linker script `linkall.x` missing?");
                    eprintln!();
                }
                what if what.starts_with("esp_rtos_") => {
                    eprintln!();
                    eprintln!(
                        "💡 `esp-radio` has no scheduler enabled. Make sure you have initialized `esp-rtos` or provided an external scheduler."
                    );
                    eprintln!();
                }
                "embedded_test_linker_file_not_added_to_rustflags" => {
                    eprintln!();
                    eprintln!(
                        "💡 `embedded-test` not found - make sure `embedded-test.x` is added as a linker script for tests"
                    );
                    eprintln!();
                }
                "free"
                | "malloc"
                | "calloc"
                | "get_free_internal_heap_size"
                | "malloc_internal"
                | "realloc_internal"
                | "calloc_internal"
                | "free_internal" => {
                    eprintln!();
                    eprintln!(
                        "💡 Did you forget the `esp-alloc` dependency or didn't enable the `compat` feature on it?"
                    );
                    eprintln!();
                }
                _ => (),
            },
            // we don't have anything helpful for "missing-lib" yet
            _ => {
                std::process::exit(1);
            }
        }

        std::process::exit(0);
    }

    // gcc (Xtensa) vuole l'opzione del linker con -Wl, rust-lld (RISC-V) senza
    let prefix = if std::env::var("TARGET").unwrap_or_default().starts_with("xtensa") {
        "-Wl,"
    } else {
        ""
    };
    println!(
        "cargo:rustc-link-arg={prefix}--error-handling-script={}",
        std::env::current_exe().unwrap().display()
    );
}

fn device_config() {
    // DEVICE_ENV=altro.env per un altro sensore (es. Palestra) senza toccare device.env
    let path = std::env::var("DEVICE_ENV").unwrap_or_else(|_| "device.env".into());
    println!("cargo:rerun-if-env-changed=DEVICE_ENV");
    if path == "none" {
        for (k, default) in KEYS {
            println!("cargo:rustc-env=CFG_{k}={}", default.unwrap_or(""));
        }
        return;
    }
    println!("cargo:rerun-if-changed={path}");
    let content = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path}: {e}\nCopia device.env.example in device.env e completalo \
(oppure DEVICE_ENV=none per il firmware generico).")
    });
    let mut values = BTreeMap::new();
    for (n, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("{path}:{}: manca '=' in \"{line}\"", n + 1));
        let k = k.trim();
        assert!(KEYS.iter().any(|(name, _)| *name == k), "{path}:{}: chiave sconosciuta {k}", n + 1);
        values.insert(k.to_string(), v.trim().trim_matches('"').to_string());
    }
    for (k, default) in KEYS {
        let v = match (values.get(*k), default) {
            (Some(v), _) => v.clone(),
            (None, Some(d)) => d.to_string(),
            (None, None) => panic!("{path}: manca {k}"),
        };
        println!("cargo:rustc-env=CFG_{k}={v}");
    }
}
