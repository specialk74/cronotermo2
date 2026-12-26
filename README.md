# Cronotermo

Riscrittura in Rust di `app2.py` (Flask) che gira sul Raspberry Pi: riceve le misure
dei sensori, salva la temperatura esterna da OpenWeatherMap ogni minuto e mostra il
grafico del giorno su `/plot`.

| Endpoint | |
|---|---|
| `POST /predict` | `{"value": f}` → `{"prediction": f}` (inversa della retta di riscaldamento) |
| `POST /data` | `{"token": t, "value": [v]}` → accoda `<WORK_DIR>/<t>.csv` |
| `POST /data2` | lista di `{"token", "value"}` → accoda `<WORK_DIR>/data.csv` |
| `POST /data3` | `{"id": zona, "<colonna>": v, ...}` → `<DATA_DIR>/<zona><AAAA><GGG>.csv` |
| `POST /data4` | `{"id": zona, ...}` → accoda `<WORK_DIR>/<zona>.csv` |
| `GET /plot[?days=N][&watt]` | pagina con lo stato dei dispositivi (LED verde: dati arrivati negli ultimi `ONLINE_MINUTES`, default 5; rosso altrimenti), la versione del firmware di ogni sensore (chiesta a `http://<ip>/version`, con l'indirizzo da cui arriva `/data3`; "NodeMCU" per il vecchio firmware) e quella del programma sul Pi e il grafico (SVG) del giorno, N giorni fa; passando il mouse (o il dito) sul grafico si vedono orario e valori di tutti i sensori; nella scheda di ogni sensore, e in quella della temperatura esterna (OpenWeatherMap, se configurato), anche la temperatura minima e massima del giorno mostrato, con l'ora; si ricarica da sola ogni minuto, ma non mentre si usa il grafico |
| `GET`/`POST /sensore/<zona>/...` | pagina web del sensore attraverso il Pi (link "pagina del sensore" nella sua scheda): funziona anche da fuori casa via Tailscale. Inoltra a `http://<ip>/...` (indirizzo da cui arriva `/data3`) e riscrive i link della pagina; corpo al massimo 16 KiB, quindi niente OTA |
| `GET /version` | versione del programma |

Configurazione con variabili d'ambiente: `PORT` (9099), `DATA_DIR` (`/home/pi/data`),
`WORK_DIR` (cartella corrente), `APIKEY_FILE`
(`/home/pi/Cronotermo/openweathermap_apikey.txt`: prima riga API key, seconda la città).
`ALERT_MINUTES` (30; 0 = mai): avviso su Telegram quando un sensore non manda dati da
tanti minuti, e di nuovo quando ricomincia (solo per i sensori che stavano mandando dati:
uno già fermo all'avvio del server resta zitto). Token e chat (`TELEGRAM_TOKEN`,
`TELEGRAM_CHAT_ID`) dal file `TELEGRAM_CONFIG`, preso dall'ambiente o da `update.env`
nella cartella di lavoro, come per gli script di aggiornamento.
Log: `RUST_LOG=cronotermo=debug`.

## Sviluppo

```sh
cargo test
cargo clippy --all-targets -- -D warnings
PORT=19099 DATA_DIR=/tmp/data cargo run
```

## Accesso da fuori casa (Tailscale) e app sul telefono

Sul Pi `tailscale serve` pubblica il servizio in HTTPS, solo dentro la rete Tailscale
(la porta 443 è già dell'app della spesa):

```sh
sudo tailscale serve --bg --https=8443 http://127.0.0.1:9099   # una volta, resta attivo
tailscale serve status                                         # per vederlo
sudo tailscale serve --https=8443 off                          # per toglierlo
```

Indirizzo: `https://<nome-del-pi>.<tua-rete>.ts.net:8443/` (quello completo lo mostra
`tailscale serve status` sul Pi), con il certificato di Tailscale. Dal
telefono, con Tailscale acceso, aprilo nel browser e usa "Aggiungi a schermata Home"
(Android: menu ⋮ → "Installa app"; iPhone: Condividi → "Aggiungi alla schermata Home"):
si apre a tutto schermo con la sua icona (manifest e icone in `assets/`).

## Pipeline e release

`.github/workflows/ci.yml`, a ogni push: clippy, test, build per il Pi
(`armv7-unknown-linux-musleabihf`, binario statico, con `cargo zigbuild`).
Ogni push su `main` è una versione (`tools/version.sh`: MAJOR.MINOR da Cargo.toml, PATCH +
numero di commit) pubblicata come GitHub Release `vX.Y.Z` con
`cronotermo-X.Y.Z-armv7-unknown-linux-musleabihf.tar.gz` (binario, unit systemd,
`install-release.sh`, `update-sensors.sh`, firmware dei sensori) e il suo `.sha256`. Si
tengono le ultime 5 release.

Il firmware dei sensori (`firmware/`) viene compilato per ESP32 ed ESP32-C3 nella versione
generica (`DEVICE_ENV=none`): niente zona, Wi-Fi o token dentro il binario, che usa la
configurazione salvata nella flash di ogni sensore. Per questo può stare in una release
pubblica ed è lo stesso per tutti i sensori. La sua versione è quella dell'ultimo commit che
ha cambiato il firmware (`tools/version.sh <commit>`), quindi un push che tocca solo il
server non aggiorna i sensori.

Dependabot apre ogni lunedì le pull request di aggiornamento; minori e patch vengono unite
da sole se la CI passa, e diventano una release.

## Aggiornamento automatico sul Pi

In `~/cronotermo-rs` sul Pi:

- `install-release.sh --auto`, da cron ogni 5 minuti, chiede a GitHub l'ultima release. Se è
  più nuova di quella in funzione (`/version`), la scarica e controlla checksum e versione
  del binario. Poi salva in `backup/` il binario e l'unit attuali, installa quelli nuovi
  (`/etc/systemd/system/cronotermo.service`) e riavvia il servizio. Infine verifica servizio
  attivo, `/plot`, `/version` e `/predict`.
- Se la verifica fallisce rimette il binario e l'unit di prima. La vecchia unit di `app2.py` in
  `/lib/systemd/system` è stata tolta il 07/12/2026 (copia in
  `backup/cronotermo.service-lib-python-prima-20261207-171054`). Poi si segna la versione in
  `.release-fallita` per non ritentarla ogni 5 minuti e avvisa su Telegram, se configurato.
- `install-release.sh --release 0.1.3` installa quella versione, anche più vecchia, per tornare
  indietro a mano.
- Log: `~/cronotermo-rs/auto-update.log`.

## Aggiornamento automatico dei sensori

`install-release.sh` mette il firmware della release in `~/cronotermo-rs/firmware/`.
`update-sensors.sh --auto`, da cron ogni 5 minuti, lo passa ai sensori di `SENSORS`
(`update.env`), uno alla volta:

1. `GET /version` del sensore: versione, zona, chip e intervallo. Se ha già la versione della
   release, o è spento, non fa niente.
2. `POST /ota` con l'immagine del suo chip e il token `SENSOR_OTA_TOKEN`. Il sensore la
   controlla (chip, checksum, SHA-256) prima di attivarla.
3. Aspetta che torni in rete con la versione nuova.
4. Se prima mandava dati, aspetta che ne arrivino di nuovi nei CSV della zona. Se non
   arrivano entro due intervalli più due minuti, `POST /rollback` lo riporta al firmware di
   prima (l'altro slot OTA).

Al primo problema si ferma, avvisa su Telegram e non ritenta quella versione su quel sensore
(`.sensori/<ip>.fallita`). Se il sensore non torna in rete serve il cavo USB.

Un sensore deve avere la configurazione di fabbrica in flash, scritta la prima volta da un
firmware compilato con il suo `device.env` (flash via USB o `firmware/tools/ota.sh`): la
pagina del sensore mostra "Parametri: di fabbrica (salvati in flash)". Un firmware compilato
in locale si chiama `X.Y.Z-dev` e il Pi lo sostituisce con quello della release: per provarne
uno senza che venga sostituito, togli il sensore da `SENSORS`.

Installazione (una volta):

```sh
mkdir -p ~/cronotermo-rs && cd ~/cronotermo-rs
curl -fsSLO https://raw.githubusercontent.com/specialk74/cronotermo2/main/tools/install-release.sh
chmod +x install-release.sh
curl -fsSL -o update.env https://raw.githubusercontent.com/specialk74/cronotermo2/main/tools/update.env.example
( crontab -l; echo '*/5 * * * * $HOME/cronotermo-rs/install-release.sh --auto >> $HOME/cronotermo-rs/auto-update.log 2>&1'
  echo '*/5 * * * * $HOME/cronotermo-rs/update-sensors.sh --auto >> $HOME/cronotermo-rs/auto-update.log 2>&1' ) | crontab -
chmod 600 update.env   # poi SENSORS e SENSOR_OTA_TOKEN
```

Il servizio gira come root, come prima, perché i CSV in `/home/pi/data` sono di root.
Lo script usa `sudo -n systemctl` (l'utente `pi` ha sudo senza password).
