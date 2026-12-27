# cronotermo-sensore

Firmware Rust (`no_std`, esp-hal + embassy) per ESP32 ed ESP32-C3, al posto del vecchio
firmware NodeMCU (ESP8266). Ogni `INTERVAL_SECS` legge un BME280 (o BMP280) e invia al
Raspberry Pi lo stesso JSON del vecchio `httpGETRequest2()`:

```
POST http://192.168.1.187:9099/data3
{"id":"Cantina","11618":"23.12","27651":"1009.00","1":"46.43"}
```

Il server lo salva in `/home/pi/data/Cantina<AAAA><GGG>.csv`, come prima.

## Configurazione

`device.env` (escluso da git: contiene le password del Wi-Fi), da `device.env.example`:
zona (`DEVICE_ID`), indirizzo del Pi (`SERVER`), nomi delle colonne (`KEY_TEMP`,
`KEY_PRESSURE`, `KEY_HUMIDITY`), intervallo, e una o due reti Wi-Fi (la seconda è di
riserva) e `OTA_TOKEN`. Viene letto in compilazione: dopo una modifica si ricompila e si
riflasha. Per un altro sensore senza toccare `device.env`: `DEVICE_ENV=palestra.env cargo c3`.

All'avvio un firmware compilato con un `device.env` salva quella configurazione nella flash
(partizione `nvs`, "configurazione di fabbrica"). Il firmware generico della CI
(`DEVICE_ENV=none`, nessun segreto dentro) usa quella: è il firmware che il Pi installa da
solo sui sensori a ogni release che cambia `firmware/` (vedi il README principale). Un nuovo
sensore va quindi flashato una volta via USB con il suo `device.env`.

## Correzione della temperatura

`TEMP_OFFSET` (in `device.env` o dalla pagina dei parametri) è sommato a ogni temperatura,
per esempio `-2.0` se il sensore segna 2 °C più di un termometro di riferimento. Spesso è il
calore dell'ESP32 (Wi-Fi sempre acceso) che arriva al BME280: tenerlo lontano dalla scheda,
con qualche cm di cavo, riduce l'errore. L'umidità relativa viene ricalcolata alla
temperatura corretta (formula di Magnus), perché un sensore più caldo la sottostima: per
esempio 22 °C e 50 % con correzione -2,0 diventano 20 °C e 56,5 %. La pagina web e il Pi
ricevono già i valori corretti.

## Collegamenti

| | BME280 SDA | BME280 SCL | LED di stato |
|---|---|---|---|
| ESP32 | GPIO21 | GPIO22 | GPIO2 |
| ESP32-C3 | GPIO6 | GPIO7 | GPIO8 (acceso basso) |

BME280 a 3,3 V, indirizzo 0x76 o 0x77 (li prova entrambi).

Se il sensore manca o smette di rispondere il firmware non invia misure (meglio un buco nel
grafico che un valore falso) e controlla solo il collegamento con il Pi:

- se all'avvio non c'è, lo cerca a ogni ciclo: si può collegare anche dopo;
- dopo 3 letture fallite di fila lo cerca di nuovo da capo e rilegge la calibrazione;
- ogni ricerca comincia con il comando di reset del BME280 (0xB6 in 0xE0): un chip rimasto
  in uno stato strano, per esempio dopo una corrente tornata a scatti, riparte come appena
  acceso. Non basta se il chip non risponde proprio: allora va tolta l'alimentazione;
- le letture con valori impossibili (fuori da -40…85 °C o 300…1100 hPa) contano come errori;
- se il bus I²C resta bloccato, esp-hal lo sblocca dopo il timeout (9 impulsi su SCL e STOP);
- la pagina web mostra "non risponde da N minuti".

Riavvii automatici (src/watchdog.rs), dopo il blackout del 23/12/2026 che ha lasciato la
Cantina muta finché non è stata spenta e riaccesa:

- **watchdog hardware** (RWDT): se il programma si blocca per 60 s il chip si riavvia. È
  acceso subito dopo `esp_hal::init` (che spegne quello del bootloader), quindi copre anche
  l'avvio;
- **nessun invio riuscito al Pi per 15 minuti** (anche dall'accensione): riavvio software,
  che riparte da capo con Wi-Fi, rete, I²C e sensore. Succede anche con il Pi spento o il
  sensore scollegato (un riavvio ogni 15 minuti, senza danni); non succede se manca
  l'indirizzo del server, per non interrompere chi lo corregge dalla pagina;
- la pagina web mostra il motivo dell'ultimo riavvio (accensione, calo di tensione,
  watchdog, nessun invio, aggiornamento o parametri).

Registro dei riavvii (src/bootlog.rs), nel terzo settore della partizione `nvs`: resta anche
dopo uno spegni-e-riaccendi. Per gli ultimi 10 avvii tiene numero, motivo, versione del
firmware, ora dell'avvio e fino a quando ha funzionato (un segno di vita ogni 10 minuti e
prima di ogni riavvio voluto, con l'ultimo invio riuscito). L'ora viene dall'intestazione
`Date` delle risposte del Pi. Si vede nella pagina web ("Ultimi avvii") e in `GET /boots`.
Se dopo l'ultimo segno di vita di un avvio non c'è niente fino all'avvio dopo, il firmware non
è proprio partito: corrente mancata, oppure blocco all'accensione (bootloader, alimentatore).

## Compilare e flashare

```sh
# ESP32-C3 (RISC-V): toolchain stable
rustup target add riscv32imc-unknown-none-elf
cargo c3                      # compila, flasha e apre il monitor seriale

# ESP32 (Xtensa): toolchain `esp` di espup
espup install --targets esp32
source ~/export-esp.sh
cargo +esp esp32
```

Solo compilazione: `cargo build-c3` / `cargo +esp build-esp32` (alias in `.cargo/config.toml`).

Il flash via USB scrive anche `partitions.csv` (due slot, `ota_0` e `ota_1`) e azzera
`otadata`, quindi il firmware riparte da `ota_0`.

## Pagina dei parametri

Apri `http://<ip-del-sensore>/` (per Cantina `http://192.168.1.85/`):

- **Stato:** firmware e slot, rete Wi-Fi e IP, sensore, ultima misura, esito dell'ultimo invio
  al Pi, da quanto è acceso.
- **Parametri modificabili:** zona, server, nomi delle colonne, intervallo, correzione della
  temperatura, due reti Wi-Fi.
  Le password lasciate vuote restano invariate. Per salvare serve il token (`OTA_TOKEN` di
  `device.env`); il sensore controlla i valori, li salva in flash (partizione `nvs`) e si
  riavvia.
- **Ripristino:** cancella i parametri salvati e torna a quelli di fabbrica.

I parametri salvati restano anche dopo un aggiornamento OTA. Le reti Wi-Fi di `device.env`
vengono comunque provate se quelle della pagina non funzionano, quindi una rete sbagliata non
rende il sensore irraggiungibile.

## Aggiornamento via rete (OTA)

Lo stesso server sulla porta 80:

- `GET /version` restituisce `cronotermo-sensore <versione> <zona> <slot> <chip> <intervallo>`,
  per esempio `cronotermo-sensore 0.1.9 Cantina Ota0 esp32 60`;
- `POST /ota?token=<OTA_TOKEN>` riceve l'immagine dell'app;
- `POST /rollback?token=<OTA_TOKEN>` torna al firmware dell'altro slot (quello di prima),
  dopo averlo controllato.

```sh
tools/ota.sh esp32 192.168.1.85    # compila, crea l'immagine e la invia
tools/ota.sh c3 <ip>               # per un ESP32-C3
```

Il firmware scrive l'immagine nello slot libero e la rilegge per controllarla: magic `0xE9`,
chip giusto, segmenti, checksum e SHA-256. Solo se è tutto a posto la attiva e si riavvia;
altrimenti risponde con l'errore e resta sulla versione di prima. Dopo il riavvio
`GET /version` mostra l'altro slot.

Il firmware nuovo si segna come valido appena ottiene un indirizzo IP, cioè appena può
ricevere un altro aggiornamento. Il token (`OTA_TOKEN` in `device.env`) impedisce ad altri
dispositivi della rete di caricare firmware. Senza token l'OTA è disabilitato.

La prima volta, o se la tabella delle partizioni è quella vecchia senza slot OTA, serve un
flash via USB: il log mostra `OTA non disponibile`.
