# Specifica: sensori su bus CAN e antifurto

Stato: **bozza**. Raccoglie le decisioni prese finora per portare i sensori dal Wi-Fi a un
bus CAN cablato e aggiungere un antifurto. Ogni decisione ha il suo motivo, così si capisce
anche più avanti perché non si è scelta un'alternativa. Le parti ancora da decidere sono
nell'ultima sezione.

## 1. Obiettivi e vincoli

- **Sensori cablati:** le misure e gli eventi dell'antifurto viaggiano su un bus CAN, non
  sul Wi-Fi. Un antifurto senza fili si può disturbare apposta con un jammer, un bus
  cablato no.
- **Wi-Fi solo per gli aggiornamenti** del firmware (OTA, come oggi) e per la pagina dei
  parametri del sensore. Se il Wi-Fi è disturbato, al massimo salta un aggiornamento.
- **Un unico tipo di scheda** per tutti i nodi: temperatura, presenza, ingressi
  dell'antifurto, due relè.
- **Alimentazione centrale con batteria:** un alimentatore da antifurto a 13,8 V con
  batteria tampone alimenta bus, nodi, Raspberry Pi e rete (§2.1): l'impianto continua a
  funzionare per ore senza corrente.
- **Avvisi anche senza internet:** un nodo comunicatore con modem cellulare manda SMS e
  chiama, anche se il Pi è fermo (§6.1).
- **La logica non dipende da Home Assistant** (vedi §2).
- I CSV delle zone restano quelli di oggi: grafici e storico non cambiano.

## 2. Architettura

```
 230 V ─ alimentatore antifurto 13,8 V ─┬─ batteria 17–18 Ah (o più)
         uscite "rete assente",         ├─ convertitore 12 → 5 V 3 A ─ Raspberry Pi + HAT CAN
         "batteria bassa"               ├─ router, switch, ONT (se a 12 V)
                                        └─ bus CAN + 12 V ─┬─ nodo 1 … nodo N
                                                           └─ nodo comunicatore (modem LTE)
```

- **Centrale: Raspberry Pi con il software di questo repository.** Basta il Pi 3: il
  server usa pochi MB di RAM. Se un giorno va sostituito, un Pi 4 o Pi 5 da 1 GB (nel 2026
  le versioni con più RAM sono rincarate per il costo delle memorie; le schede di altre
  marche con connettore compatibile costano di più e hanno driver meno sicuri).
- **Alimentazione: §2.1.**
- **Memoria affidabile obbligatoria:** avvio da SSD su USB invece della scheda SD, log in
  RAM, backup periodico dei CSV (vedi §9).
- **Home Assistant (Green) non fa da centrale:** non ha GPIO né connettore per gli HAT, il
  software custom ci girerebbe solo come add-on, e gli aggiornamenti mensili di Home
  Assistant non devono poter toccare antifurto e caldaia. Se servirà, il Pi pubblicherà gli
  stati via MQTT (con MQTT discovery) e Home Assistant sarà solo un'interfaccia in più.

### 2.1 Alimentazione in continua da 13,8 V

Scelta al posto di un UPS classico a 230 V per centrale, rete e antifurto:

- **Più efficiente:** niente doppia conversione (batteria → 230 V → continua), che in un
  UPS classico spreca il 20–30%.
- **Autonomia lunga:** consumo stimato ~35–40 W (Pi con SSD ~5 W, router e ONT ~10–15 W,
  switch ~5 W, nodi ~10 W, rilevatori e radar ~5 W). Una batteria da 18 Ah (~215 Wh) dura
  4–5 ore; per una notte intera due batterie o una più grande. Gli antifurto certificati
  devono reggere 12–30 ore.
- **Alimentatore:** switching per antifurto, 13,8 V 3–5 A, con alloggiamento per la
  batteria e uscite di segnalazione "rete assente" e "batteria bassa" (produttori di
  centrali di allarme). Le due uscite vanno a due ingressi del nodo comunicatore, che sta
  nel quadro (§6.1): il Pi sa subito quando manca la corrente.
- **Raspberry Pi:** da un convertitore 12 → 5 V 3 A di qualità (il Pi 3B+ con SSD su USB
  ne assorbe fino a ~1,5 A).
- **Router, switch, ONT della fibra:** alimentati a 12 V dallo stesso alimentatore, se la
  loro tensione lo permette (da verificare sull'etichetta); altrimenti un convertitore.
- **SSD e spegnimento improvviso:** con la batteria lo spegnimento improvviso diventa raro;
  quando la tensione scende sotto una soglia (batteria quasi scarica) il Pi si spegne in
  modo ordinato.
- Un UPS classico resta utile per il resto della casa (PC, NAS), separato da questo.

## 3. Scheda base del nodo

Prima un prototipo con moduli commerciali (§10), poi un PCB custom: nessuna scheda in
commercio ha insieme CAN, ingressi bilanciati, tamper, alimentazione a 12 V con protezioni e
relè.

**Una sola scheda base per tutti i nodi**, montata in modo diverso a seconda dell'uso
(§3.11), più una **piccola schedina del modem** solo per il comunicatore (§3.12). Un unico
progetto da mantenere, un solo ordine di PCB, una scheda di scorta che va bene ovunque, un
solo firmware.

```
 Nodo di stanza                         Comunicatore (nel quadro)
 ┌──────────────────────────┐           ┌──────────────────────────┐
 │ SCHEDA BASE              │           │ SCHEDA BASE (identica)   │
 │ ESP32, CAN, alimentaz.,  │           │ ESP32, CAN, alimentaz.,  │
 │ 4 ingressi, tamper,      │           │ 4 ingressi ← rete assente│
 │ 2 relè, temperatura      │           │   e batteria bassa       │
 │                          │           │ (relè e temperatura      │
 │ [connettore espansione]  │           │  si possono non montare) │
 └───────────┬──────────────┘           │ [connettore espansione]  │
             │                          └───────────┬──────────────┘
      radar LD2410C                       schedina modem LTE + antenna
```

### 3.1 Schema a blocchi

```
 Bus (12 V + CAN) ─┬─ protezioni ─ buck 5 V ─┬─ LDO 3,3 V ─ ESP32-WROOM-32E ── Wi-Fi (aggiornamenti)
                   │                         └─ connettore di espansione (5 V)
                   ├─ connettore di espansione (12 V)
                   ├─ +12 V AUX (fusibile) ──── alimentazione dei rilevatori
                   └─ CANH/CANL ─ TVS ─ transceiver ─ ESP32 (TWAI)

 ESP32 ── I²C ──── cavetto 20–30 cm ── TMP117 (fuori dalla scatola)
       ── UART ─── connettore di espansione: radar LD2410C o schedina del modem
       ── 2 MOSFET ─ relè 1 (caldaia) / relè 2 (sirena)
       ── 4 ADC ─── ingressi a doppio bilanciamento
       ── ADC ───── tensione del bus
       ── GPIO ──── tamper della scatola
```

### 3.2 Microcontrollore

**ESP32-WROOM-32E** (o ESP32-S3), non l'ESP32-C3: servono più pin e più canali ADC.
L'antenna sta sul bordo della scheda, senza rame sotto, in una scatola di plastica.

| Funzione | GPIO | Nota |
|---|---|---|
| CAN TX / RX | 26 / 27 | controller TWAI interno |
| I²C SDA / SCL | 21 / 22 | come il firmware attuale |
| Espansione: UART RX / TX | 16 / 17 | radar o modem (§3.10) |
| Espansione: controllo 1 | 25 | uscita del radar o accensione del modem |
| Relè 1 (caldaia) | 18 | spento all'avvio |
| Relè 2 (sirena) | 19 | spento all'avvio |
| Ingressi 1–4 | 36, 39, 34, 35 | ADC1 (l'ADC2 non funziona con il Wi-Fi attivo) |
| Tensione del bus | 32 | ADC1, partitore 120 kΩ / 10 kΩ |
| Espansione: controllo 2 | 33 | ADC1; stato del modem, libero con il radar |
| Tamper | 13 | pull-up |
| LED di stato | 2 | come il firmware attuale |
| BOOT / RESET | 0 / EN | pulsanti |

Evitati i pin letti all'accensione (0, 2, 5, 12, 15) per i relè e gli ingressi, e quelli
della flash (6–11).

### 3.3 Alimentazione

- Ingresso 12 V nominali (13,8 V con la batteria), accettato da 9 a 36 V.
- Fusibile ripristinabile, protezione dall'inversione di polarità (MOSFET P), TVS SMBJ33A.
- Buck 5 V 1 A, poi LDO 3,3 V 600 mA a bassa caduta (i picchi del Wi-Fi).
- Morsetto **+12 V AUX** con fusibile da 500 mA per i rilevatori dell'antifurto.
- Lettura della tensione del bus: avviso quando la batteria si scarica.
- **Sulla scheda niente 230 V.**

12 V invece di 24 V perché rilevatori, sirene e alimentatori con batteria tampone degli
antifurto sono tutti a 12 V, e con un cavo per nodo la caduta di tensione è piccola.

### 3.4 CAN

- Transceiver **SN65HVD230** (SOIC-8, 3,3 V). Per una topologia a stella (§5) lo stesso
  footprint accetta un transceiver CAN SIC (TCAN1462, TJA1462), che vuole 5 V e 3,3 V sul
  pin 5: il PCB prevede i ponticelli per tutti e due.
- Protezione del bus: NUP2105L o PESD2CAN.
- Terminazione "split" (2 × 60 Ω + 4,7 nF verso massa) inseribile con un jumper.
- Morsetti di ingresso e uscita per CANH, CANL, GND (e schermo, non collegato al nodo).

### 3.5 Temperatura

- **TMP117** (±0,1 °C) su una schedina separata, collegata con un cavetto a 4 fili
  (JST-SH / Qwiic), **fuori dalla scatola** o in un vano con feritoie.
- Motivo: il BME280 montato vicino all'ESP32 di Cantina segnava circa 2 °C in più di un
  termometro di riferimento; il calore della scheda falsa la misura. La correzione
  `TEMP_OFFSET` del firmware resta per la taratura fine.
- Serve solo la temperatura. Se un giorno servirà anche l'umidità, sullo stesso connettore
  va un SHT41.

### 3.6 Presenza

- Radar mmWave **HLK-LD2410C**: rileva anche chi sta fermo (seduto, a letto), a differenza
  del PIR. Serve al termostato per sapere se la stanza è occupata.
- Distanza massima e sensibilità si regolano per zona via UART, per non vedere oltre la
  stanza.
- Non è un rilevatore dell'antifurto: per quello §3.8.

### 3.7 Relè

- Due relè di segnale, bobina a 12 V comandata dal bus tramite MOSFET con diodo di
  protezione; contatti C/NA/NC su morsetti, 2–5 A a 30 V in continua.
- **Relè 1: caldaia.** La caldaia ha un ingresso termostato (TA) a contatto pulito. Si usa
  il contatto **NA**: se il nodo si spegne o si blocca, la caldaia si spegne. Verificare che
  la caldaia abbia la sua protezione antigelo.
- **Relè 2: sirena.** Sirena autoalimentata (con la sua batteria), che suona anche se i fili
  vengono tagliati. Molte si comandano togliendo il positivo: per questo ci sono C, NA e NC.

### 3.8 Ingressi dell'antifurto

- 4 ingressi a **doppio bilanciamento**, letti con l'ADC.
- Rilevatori: commerciali, **a 360° da soffitto**, a 12 V (dal morsetto AUX del nodo), con
  contatto di allarme e contatto tamper.
- Sulla scheda: pull-up da 4,7 kΩ a 3,3 V, 1 kΩ in serie, 100 nF verso massa, diodo di
  protezione verso 3,3 V.
- Nel rilevatore: tamper in serie alla linea, 2,2 kΩ di fine linea in serie, 2,2 kΩ in
  parallelo al contatto di allarme.

```
nodo IN ──[tamper NC]──[2,2 kΩ fine linea]──┬──[contatto allarme NC]──┬── nodo GND
                                             └──────[2,2 kΩ]───────────┘
```

| Stato | Tensione all'ADC | Significato |
|---|---|---|
| Cortocircuito | 0 V | sabotaggio |
| Riposo | ~1,05 V | tutto a posto |
| Allarme | ~1,6 V | contatto aperto |
| Linea aperta | 3,3 V | filo tagliato o tamper aperto: sabotaggio |

Motivo del doppio bilanciamento: un rilevatore al centro della stanza vede l'intruso prima
che lo raggiunga, ma la linea si può manomettere quando l'impianto è disinserito (di
giorno, da chi entra in casa) o in un punto lontano dal rilevatore, e anche un guasto
(filo schiacciato, morsetto ossidato) senza bilanciamento passa inosservato. Il nodo
controlla le linee 24 ore su 24. Costa due resistenze per ingresso.

Un ingresso può anche essere usato con un contatto semplice: il firmware legge due stati
invece di quattro, la scheda non cambia.

### 3.9 Tamper e programmazione

- Microinterruttore sul coperchio della scatola del nodo, su GPIO 13.
- USB-C con CH340C per la prima programmazione e il monitor seriale; poi aggiornamenti via
  Wi-Fi come oggi.

### 3.10 Connettore di espansione

Un connettore a 8 poli (tipo e passo da decidere, §11) per il modulo che cambia da nodo a
nodo:

| Polo | Segnale |
|---|---|
| 1 | +12 V (dopo le protezioni, con fusibile) |
| 2 | +5 V |
| 3 | +3,3 V |
| 4 | GND |
| 5 | UART TX dell'ESP32 (GPIO 17) |
| 6 | UART RX dell'ESP32 (GPIO 16) |
| 7 | controllo 1 (GPIO 25) |
| 8 | controllo 2 (GPIO 33) |

- **Nodo di stanza:** radar LD2410C (5 V, UART, uscita di presenza sul controllo 1).
- **Comunicatore:** schedina del modem (12 V, UART, accensione sul controllo 1, stato sul
  controllo 2).

### 3.11 Varianti di montaggio

In KiCad i componenti che non servono sono segnati come "non montare" nella variante; la
lista per l'assemblaggio cambia da sola.

| Blocco | Nodo di stanza | Comunicatore |
|---|---|---|
| ESP32, alimentazione, CAN, tamper | sì | sì |
| 4 ingressi bilanciati | sì (rilevatori) | sì ("rete assente", "batteria bassa", 2 liberi) |
| 2 relè | sì (caldaia, sirena) | facoltativi |
| Connettore temperatura | sì | facoltativo |
| Connettore di espansione | radar | schedina del modem |

### 3.12 Schedina del modem

Usata solo nel comunicatore (§6.1). Sta su una schedina separata perché il modem è grande e
costoso, vuole un'alimentazione robusta e un'antenna, e ne serve uno solo: sulla scheda base
ingrandirebbe tutti i nodi.

- Modulo **LTE Cat-1** con ripiego sul 2G (es. SIMCom A7670E), slot per nano-SIM.
- Convertitore 12 V → ~4 V 2–3 A per i picchi di trasmissione, con condensatori di riserva
  vicino al modulo.
- Adattamento dei livelli della UART se il modulo non lavora a 3,3 V.
- Accensione del modem (PWRKEY) comandata dal controllo 1, stato letto dal controllo 2.
- Connettore per l'antenna esterna (SMA o u.FL), da portare fuori da contenitori metallici.

## 4. Cablaggio

- **Cavo a 4 coppie, schermato, per posa promiscua.** Le canaline sono condivise con i cavi
  a 230 V: la norma impiantistica (CEI 64-8) ammette circuiti a tensioni diverse nella
  stessa canalina solo se ogni cavo è isolato per la tensione più alta presente (almeno
  300/500 V, scritto nella scheda tecnica). Un Cat5e/Cat6 normale in genere non lo è. Vale
  allo stesso modo per il PoE. L'installazione va confermata dall'elettricista che firma la
  dichiarazione di conformità.
- Se il cavo deve servire anche per un eventuale PoE, deve essere dichiarato anche come cavo
  di rete (Cat5e o Cat6).
- **Schermo** continuo per tutta la linea, collegato a terra **in un solo punto**, vicino al
  Pi. Al nodo lo schermo passa dal cavo in ingresso a quello in uscita senza toccare la
  massa della scheda.
- **CANH e CANL sempre nella stessa coppia intrecciata.**
- Dal nodo al rilevatore: cavo da allarme a 4 fili (+12 V, GND, i due fili della linea).

## 5. Topologia (da decidere)

Ogni nodo sta in fondo a una sua canalina: dal punto centrale parte un cavo per nodo. Le
opzioni valutate:

**A. Andata e ritorno su coppie diverse (consigliata).** In ogni cavo una coppia porta il
CAN al nodo e un'altra lo riporta al centro; nel quadro il ritorno di un cavo si collega
all'andata del successivo. Per il CAN è un'unica linea continua, a norma.

| Coppia | Uso |
|---|---|
| blu | CAN andata (CANH / CANL) |
| arancio | CAN ritorno (CANH / CANL) |
| verde, marrone | +12 V / GND |

- Entrambe le terminazioni da 120 Ω stanno nel quadro (sul HAT e sul ritorno dell'ultimo
  cavo): i nodi sono tutti uguali, senza jumper.
- La lunghezza del bus è la somma di 2 × ogni cavo: fino a ~500 m a 125 kbit/s, oltre si
  scende a 50 kbit/s.
- Un cavo tagliato ferma tutto il bus (l'heartbeat lo rileva subito).

**B. Stella.** Non prevista dallo standard ma funzionante a bassa velocità (50 kbit/s):
resistenze distribuite (in parallelo ~60 Ω), transceiver CAN SIC, collaudo con i contatori
degli errori. Usa una sola coppia per il CAN.

**C. Hub CAN attivo** ("CAN star coupler"): ogni ramo è un segmento a norma e un ramo in
corto o tagliato non ferma gli altri. Più costoso; utile per l'antifurto se un cavo tagliato
non deve mettere fuori uso tutti i nodi.

**D. PoE.** Lo stesso cablaggio a stella va bene anche per il PoE (switch 802.3af/at; i
dispositivi non PoE sullo stesso switch non ricevono tensione). Software già pronto
(HTTP, OTA, pagina web), ma nodi più costosi e Ethernet da verificare in esp-hal (servirebbe
un W5500 via SPI). Il cavo da posare è lo stesso, quindi la scelta si può rimandare.

## 6. Protocollo CAN

**CAN 2.0 con un protocollo nostro, non CANopen.** CANopen serve a far lavorare insieme
dispositivi di produttori diversi (dizionario degli oggetti, NMT, SDO/PDO, file EDS); qui i
nodi sono tutti nostri e i messaggi pochi, e non c'è uno stack CANopen maturo per esp-hal
in Rust no_std. Da CANopen si prendono alcune idee:

- **ID a 11 bit = funzione (4 bit alti) + nodo (7 bit bassi).** Il CAN fa vincere l'ID più
  basso, quindi le funzioni urgenti hanno i codici più bassi.
- **Heartbeat** periodico di ogni nodo: se manca, il Pi segnala "nodo perso".
- **Messaggio di avvio** con versione del firmware e MAC: il Pi sa che il nodo si è
  riavviato e gli rimanda lo stato dei relè.
- **Eventi subito, stato completo a intervalli:** un messaggio perso si recupera al giro
  dopo.
- I tipi dei messaggi stanno in un **crate condiviso** tra firmware e server, così le due
  parti non possono interpretare i byte in modo diverso.

Bozza dei codici di funzione (da dettagliare con formati e intervalli):

| Funzione | Direzione | Contenuto |
|---|---|---|
| 0x1 | nodo → Pi | evento antifurto: allarme, sabotaggio, tamper |
| 0x2 | Pi → nodo | comando: relè, stato dell'impianto |
| 0x4 | nodo → Pi | stato degli ingressi (periodico) |
| 0x6 | nodo → Pi | presenza |
| 0x8 | nodo → Pi | temperatura, tensione del bus |
| 0xC | nodo → Pi | avvio: versione del firmware, MAC |
| 0xE | nodo → Pi | heartbeat |
| 0xF | entrambe | riservato: configurazione e assegnazione dell'ID |

Codici aggiunti per il comunicatore (§6.1):

| Funzione | Direzione | Contenuto |
|---|---|---|
| 0x3 | Pi → comunicatore | richiesta di avviso: codice evento, zona, SMS e/o chiamata |
| 0xA | comunicatore → Pi | stato: segnale, registrazione in rete, esito dell'ultimo avviso |

Un messaggio CAN porta al massimo 8 byte: il testo degli SMS non viaggia sul bus. Il
comunicatore compone il testo da un codice evento e dal numero della zona, con i nomi delle
zone e i numeri di telefono salvati nella sua configurazione.

Velocità: 125 kbit/s (50 kbit/s per bus lunghi o a stella).

Il CAN non ha autenticazione: chi si collega fisicamente al bus può inviare messaggi. Per un
bus dentro casa è accettato; in futuro si può aggiungere un contatore e una firma breve ai
comandi più delicati (disinserimento, sirena).

### 6.1 Comunicatore cellulare

Serve quando manca la corrente e il router si spegne, o quando qualcuno taglia la linea
internet fuori casa.

- **Nodo dedicato sul bus CAN**, nel quadro accanto al Pi: la stessa scheda base dei nodi
  con la **schedina del modem** (§3.12) sul connettore di espansione. Modem **LTE Cat-1**
  (es. SIMCom A7670E, Quectel EC25/EG25) con SMS, chiamate vocali e dati. **Niente moduli
  solo 2G** (es. SIM800L): le reti 2G e 3G vengono spente (in Italia il 3G lo è già).
- **Perché sul bus e non sul Pi:** sul CAN ogni nodo vede tutti i messaggi, quindi il
  comunicatore ascolta direttamente gli eventi dei nodi e avvisa anche se il Pi è bloccato.
- **Funzionamento normale:** il Pi gli chiede SMS o chiamata per gli eventi importanti
  (allarme, sabotaggio, corrente assente, batteria bassa); le notifiche Telegram continuano
  a passare da internet quando c'è.
- **Senza Pi:** con l'impianto inserito, se vede un allarme sul bus o non riceve più
  l'heartbeat del Pi, chiama e manda l'SMS da solo.
- **Chiamata vocale** ai numeri impostati per gli allarmi: più difficile da ignorare di una
  notifica.
- **Ingressi:** le uscite "rete assente" e "batteria bassa" dell'alimentatore (§2.1).
- **Alimentazione:** il modem ha picchi di 2 A; il convertitore 12 V → ~4 V 2–3 A sta sulla
  schedina del modem, alimentata dal 13,8 V con batteria tampone.
- **Antenna** fuori da scatole metalliche, nel punto con il segnale migliore (verificato
  prima con il telefono).
- **SIM:** fisica, ricaricabile **a consumo senza canone**, di un operatore normale con SMS
  e voce verso numeri di telefono (le SIM "IoT" spesso non mandano SMS a numeri normali e non
  fanno chiamate; le eSIM non si caricano su questi moduli). PIN disattivato, così il modem
  riparte da solo dopo un blackout.
- **Niente traffico dati:** il firmware non apre mai connessioni dati (a consumo costano
  caro); se l'operatore lo permette, blocco dei dati sulla SIM.
- **Prova periodica:** chiamata senza risposta (gratuita con le tariffe senza scatto alla
  risposta) per verificare la registrazione in rete; SMS di prova una volta al mese.
- **Credito:** letto con il codice USSD dell'operatore; avviso al Pi sotto una soglia e
  promemoria della ricarica annuale (le ricaricabili senza ricariche per circa un anno
  possono essere disattivate).
- **Chiamate su 4G:** richiedono il VoLTE, che alcuni operatori abilitano solo sui telefoni
  certificati. Modulo con ripiego sul 2G finché il 2G esiste, e prova di SMS e chiamate con
  la SIM scelta prima di contarci. Gli SMS sono il canale principale, la chiamata un rinforzo.
- **Disturbo del segnale:** anche il cellulare si può disturbare. Il comunicatore segnala
  sul bus la perdita del segnale; con l'impianto inserito la sirena locale suona comunque.
  Tre canali indipendenti: internet, cellulare, sirena.
- In futuro, facoltativo: connessione dati di riserva per il Pi (Telegram senza router).

## 7. Configurazione dei nodi

- **`NODE_ID` (1–126) via software**, in `device.env` e nella pagina dei parametri del
  sensore, accanto a `DEVICE_ID` e `TEMP_OFFSET`. Niente DIP switch: occuperebbe pin che non
  ci sono.
- Un nodo senza `NODE_ID` **non trasmette** sul bus.
- **Firmware unico** per tutti i nodi, come il firmware generico di oggi. All'avvio la
  scheda riconosce cosa c'è sul connettore di espansione: se un modem risponde ai comandi AT
  è un comunicatore, se arrivano i dati del radar è un nodo di stanza. Il parametro `RUOLO`
  nella pagina dei parametri può forzarlo (`auto`, `stanza`, `comunicatore`).
- **Duplicati:** se il Pi vede due MAC diversi con lo stesso `NODE_ID` segnala "ID
  duplicato" (intercetta anche un nodo estraneo).
- Sul Pi la tabella delle zone collega `NODE_ID`, nome della zona e colonne del CSV.
- In futuro: assegnazione dell'ID dalla pagina del Pi (un nodo nuovo si annuncia con il MAC;
  l'ID 127 è riservato ai nodi non configurati).

## 8. Comportamento in caso di guasto

- **Nodo perso** (manca l'heartbeat): allarme "nodo perso" se l'impianto è inserito,
  avviso se è disinserito.
- **Pi che non risponde:** la caldaia passa a un termostato locale semplice sul nodo dopo N
  minuti senza comandi (oppure si spegne).
- **Nodo spento o bloccato:** caldaia spenta (contatto NA), sirena autoalimentata comandata
  in modo che suoni se la linea viene tolta.
- **Sirena indipendente dal Pi:** un nodo fa suonare la sirena se manca l'heartbeat del Pi
  con l'impianto inserito.
- **Mancanza di rete elettrica:** tutto resta acceso dalla batteria dell'alimentatore
  (§2.1); l'uscita "rete assente" arriva al comunicatore, che avvisa via SMS; la tensione del
  bus è letta da ogni nodo; con la batteria quasi scarica il Pi si spegne in modo ordinato.
- **Internet assente** (router spento o linea tagliata): avvisi via SMS e chiamata dal
  comunicatore.

## 9. Raspberry Pi

- HAT CAN con MCP2515 (PiCAN2 o Waveshare RS485 CAN HAT), terminazione inserita.
- In `config.txt`, `dtoverlay=mcp2515-can0,oscillator=...` con la frequenza del quarzo
  dell'HAT (8, 12 o 16 MHz, scritta sul quarzo): se è sbagliata il bus non funziona.
- Il server legge `can0` (SocketCAN, crate `socketcan`) e scrive gli stessi CSV di oggi.
- Avvio da SSD su USB (es. Crucial BX500 o Samsung 870 EVO con un cavo USB–SATA di marca:
  il Pi 3B+ non ha connettore M.2), log in RAM, backup periodico dei dati, watchdog hardware
  attivo.

## 10. Prototipo

Moduli per scrivere e provare il firmware prima del PCB, collegati con i pin di §3.2:

- ESP32-DevKitC (WROOM-32E)
- modulo SN65HVD230
- modulo con 2 relè comandabile a 3,3 V
- radar HLK-LD2410C
- schedina TMP117 (o SHT41)
- modulo buck 12 V → 5 V
- resistenze da 2,2 kΩ e 4,7 kΩ per provare gli ingressi bilanciati
- per il Pi: HAT CAN MCP2515
- comunicatore: un secondo ESP32-DevKitC con modulo SN65HVD230, un modulo A7670E con i pin
  della UART al posto della schedina del modem, un convertitore 12 V → 4 V 3 A, SIM fisica.
  In alternativa una scheda con ESP32 e modem già montati (es. LilyGO T-A7670E), ma è meno
  vicina alla scheda definitiva
- alimentatore da antifurto 13,8 V con batteria e uscite di segnalazione, convertitore
  12 → 5 V 3 A per il Pi

## 11. Decisioni aperte

- Topologia della rete (§5).
- Formati, intervalli e dettagli del protocollo (§6).
- Scatola del nodo e posizione di radar e sensore di temperatura; dimensioni della scheda
  base adatte sia a una scatola da parete sia a un contenitore DIN nel quadro.
- Tipo e passo del connettore di espansione (§3.10).
- Comportamento della caldaia senza Pi: termostato locale o spegnimento (§8).
- Tensione di alimentazione di router, switch e ONT (12 V diretti o convertitore, §2.1).
- Elenco degli eventi che generano SMS e chiamata, e numeri da avvisare (§6.1).
