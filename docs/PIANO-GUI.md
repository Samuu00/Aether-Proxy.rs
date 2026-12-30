# Aether Studio: piano operativo

Stato: **approvato, interfaccia in egui** (30/12/2026). Nessuna parte della GUI è ancora scritta. "Aether Studio" è un nome provvisorio.

## Obiettivo

Un'app desktop **locale** per usare Aether Proxy con qualsiasi backend HTTP: configurare rotte e plugin, vedere il traffico, simulare guasti e risposte. È pensata per lo sviluppo quotidiano e per il portfolio. GeoSentinel è il primo profilo d'esempio, non il perimetro del progetto.

**Vincolo principale:** Aether resta un reverse proxy estendibile in WASM, usabile da riga di comando. La GUI è un'aggiunta opzionale sopra lo stesso motore:

- `aether-proxy --config … --wasm …` continua a funzionare, con i `config.yaml` e i plugin di oggi;
- ciò che si configura nella GUI funziona anche dalla CLI, con lo stesso file;
- `cargo build` non compila nessuna dipendenza grafica;
- senza GUI collegata, il proxy non copia né conserva alcun body.

**Fuori dallo scopo:** gestione di gateway remoti, intercettazione HTTPS di terzi (niente CA locale), modifica dei body, plugin sulle risposte, bilanciamento del carico, cache, WebSocket, traffico salvato in un database.

## Casi d'uso

| Caso d'uso | Oggi | Con il piano | Fase |
|---|---|---|---|
| Inoltro a un backend | Sì | Avvio e arresto anche dalla GUI | 1-2 |
| Debug del traffico | Solo log | Lista in tempo reale, header, body, tempi | 2 |
| Controllo accessi (API key, IP, path) | No | Plugin d'esempio | 3 |
| Rate limit | No | Plugin d'esempio con contatori | 3 |
| Riscrittura di header e path | Solo `X-Wasm-Processed` | Plugin d'esempio, confronto prima/dopo | 3 |
| Sviluppo di plugin | Base, serve un riavvio | Ricarica, errori, durata, fuel | 3 |
| Più servizi su una porta | No | Rotte per prefisso | 4 |
| Test di resistenza | No | Plugin "guasti" | 5 |
| Mock di un backend non pronto | No | Plugin "mock" | 5 |
| Ripetere o condividere una chiamata | No | Rinvio, cURL, HAR | 6 |

## Approcci valutati

| Scelta | Alternative | Motivo |
|---|---|---|
| **Stesso processo**: la GUI avvia il motore come libreria | Processo separato con API di amministrazione | L'uso è solo locale. L'API aggiungerebbe protocollo, autenticazione e superficie d'attacco. |
| **Guasti e mock come plugin WASM** | Regole native nel motore | Un solo meccanismo da mantenere, e dimostra che l'ABI è davvero utile. Arrivano però dopo i plugin. |
| **egui / eframe 0.35** | BamboUI, Slint, iced, gpui | Vedi sotto. |
| **Feature Cargo `gui`** nello stesso package | Workspace con più crate | Un solo confine da mantenere. Si passa al workspace se la GUI cresce molto. |

### Interfaccia: egui o BamboUI

[BamboUI](https://github.com/Scrakk-Team/bamboui) è un framework C++20 con renderer WebGPU, licenza Apache-2.0. Situazione al 30/12/2026:

| | egui | BamboUI |
|---|---|---|
| Maturità | Consolidato | Repository creato il 23/12/2026, unica release v0.0.1 |
| Windows | Già compilato su questo PC | Supportato, ma lo script di build ha un problema aperto (#4) con correzione non ancora integrata (#5) |
| Integrazione | Rust, nessun confine | C++ con MSVC, CMake, vcpkg e Dawn, più un'interfaccia C verso il motore |
| Tabella per migliaia di righe | `egui_extras` | Nessun componente tabella nell'elenco del README: da costruire |
| Scelta di file | Libreria `rfd` | `pick_file()` non apre nulla (#9) |
| RAM, animazione a 60 Hz* | 139 MiB | **39,6 MiB** |
| Primo render* | 139 ms | **33 ms** |
| CPU, animazione a 60 Hz* | **~14%** | ~26% |

\* Misure pubblicate da BamboUI, su Linux e un solo PC; nessuna verifica indipendente.

**Rust e C++ insieme si possono usare:** il motore diventerebbe una DLL con poche funzioni C (avvia, ferma, leggi evento, invia comando, in JSON) e la GUI un eseguibile C++. L'interfaccia C già offerta da BamboUI non basta per scrivere la GUI in Rust: crea solo testo e contenitori.

**Scelta: egui.** I vantaggi misurati riguardano avvio e memoria, mentre qui contano lista lunga, build affidabile su Windows e un solo linguaggio. Per non chiudere la porta, il motore non dipende da egui e comunica solo con comandi ed eventi. L'interfaccia C si scrive soltanto se si sceglie BamboUI.

**Quando riconsiderarla:** se BamboUI matura (build Windows affidabile, tabella virtualizzata), riscrivendo solo l'interfaccia.

## Architettura

```
 Client ──► :8080 ┌──────────────── motore (tokio) ────────────────┐ ──► backend A
                  │ controlli → rotta → plugin 1..n → controlli     │ ──► backend B
                  └───────────┬────────────────────────▲───────────┘
                eventi        │ canale limitato        │ comandi
                (try_send)    ▼                        │ (avvia, ferma, applica, rinvia)
                  ┌──────────────────── GUI ───────────────────────┐
                  │ Traffico │ Rotte │ Plugin │ Profili            │
                  └────────────────────────────────────────────────┘
```

- **Il traffico non aspetta mai la GUI.** Gli eventi usano `try_send`; se il canale è pieno l'evento si perde e la GUI mostra quanti ne ha persi.
- **La cattura** avvolge i body in `respond` (`src/core/server.rs`), così registra anche gli errori e le risposte generate dal proxy: copia fino a 256 KB per direzione, poi segna "troncato". Lo streaming non cambia.
- **L'archivio** è un buffer circolare: massimo 2.000 scambi o 64 MB, solo in memoria.
- **Applicare una modifica** costruisce e valida la nuova configurazione, poi la sostituisce in un colpo solo. Le richieste in corso finiscono con la vecchia; se la nuova non è valida, resta attiva la vecchia. Cambiare indirizzo di ascolto richiede arresto e riavvio del listener.

File previsti:

```
src/lib.rs            espone i moduli; main.rs diventa un client della libreria
src/core/capture.rs   eventi, copia limitata, oscuramento
src/wasm/             ABI v1 e v2, contatori condivisi
src/bin/studio/       main.rs, store.rs, theme.rs, views/ (feature "gui")
plugins/              api-key, rate-limit, headers, faults, mock
profiles/             geosentinel.yaml, demo.yaml
```

## Profilo

Un profilo è un `config.yaml`. I file attuali restano validi: `routes` e `plugins` sono facoltativi.

```yaml
listen_addr: "127.0.0.1:8080"
target_url: "http://127.0.0.1:8081"   # usato se nessuna rotta corrisponde
routes:
  - prefix: /auth
    target_url: "http://127.0.0.1:9001"
plugins:                              # eseguiti in quest'ordine
  - path: plugins/api-key.wasm
    routes: [/auth]                   # assente = tutte
    params: { header: x-api-key, key: "env:DEMO_API_KEY" }
  - path: plugins/rate-limit.wasm
    params: { max: 60, window_secs: 60 }
```

- Vince il prefisso più lungo, confrontato per segmenti interi (`/api` non cattura `/apiary`). Il path arriva intero al backend.
- `target_url` diventa facoltativo solo se ci sono rotte; una richiesta senza destinazione riceve 404.
- `env:NOME` legge una variabile d'ambiente, così i segreti non finiscono nel file. Se manca, l'avvio fallisce.
- `--wasm` diventa facoltativo e aggiunge il plugin in coda alla catena.
- I path dei plugin sono relativi al file del profilo.
- Salvare dalla GUI riscrive il file e perde i commenti: la GUI lo segnala prima.

## Plugin: ABI v2

Oggi un plugin riceve solo lo `User-Agent` e ogni richiesta parte da un ambiente nuovo, quindi non può ricordare nulla. La v2 aggiunge:

- **Ingresso** in JSON: metodo, path, query, header, IP del client, rotta e `params`. Niente body.
- **Decisione** in JSON: prosegui (con modifiche facoltative a path e header), rispondi (stato, header, body), interrompi la connessione. Ogni decisione può avere un ritardo, applicato dal proxy fino a 30 s senza occupare un thread.
- **Due funzioni offerte dal proxy:** `counter_add(chiave, secondi)`, che conta gli eventi in una finestra di tempo, e `random()`. I contatori sono separati per plugin, limitati in numero e azzerati al riavvio.

Regole:

- La v1 resta supportata: la versione si riconosce dalla funzione esportata (`filter` o `on_request`).
- Fuel e memoria restano limitati per esecuzione; anche la dimensione della decisione ha un limite.
- Un plugin in errore blocca la richiesta con 500, come oggi: un controllo accessi rotto non deve lasciare passare.
- Dopo i plugin il proxy ripete i controlli su path e header: un plugin non può reintrodurre `..`, header hop-by-hop o `X-Forwarded-*` falsi. La rotta è già scelta e non cambia.

## Schermata

```
┌ Aether │ Profilo: [GeoSentinel ▾] ── ● :8080 → 2 backend ── [Ferma] ┐
│ Traffico │ Rotte │ Plugin │ Profili                                 │
├─────────────────────────────────────────────────────────────────────┤
│ [Filtra per path, metodo, stato…]  [Solo errori] [Pausa] [Svuota]   │
├───────┬──────┬───────────────────────────┬──────┬───────┬───────────┤
│ Ora   │ Met. │ Path                      │ Stato│ Durata│ Dimensione│
│ 17:02 │ GET  │ /api/v1/items             │ 304  │ 12 ms │ 0 B       │
│ 17:02 │ POST │ /api/v1/orders         ⚡ │ 503  │ 2,0 s │ 312 B     │
├───────┴──────┴───────────────────────────┴──────┴───────┴───────────┤
│ Richiesta │ Risposta │ Tempi │ Plugin                               │
│ authorization: Bearer ••••••            [Mostra]  [Copia come cURL] │
│ { "item": 42, … }                                                   │
└─────────────────────────────────────────────────────────────────────┘
  ⚡ = risposta decisa da un plugin, non dal backend
```

- **Traffico:** lista, dettaglio e, per ogni plugin, decisione, durata e differenze introdotte.
- **Rotte:** tabella prefisso → backend, con prova di un path per vedere quale rotta vince.
- **Plugin:** attiva, ordina, modifica i parametri, ricarica; fuel e ultimo errore.
- **Profili:** nuovo, duplica, apri, salva.

Tema chiaro e scuro; lo stato non è mai indicato dal solo colore; lista usabile da tastiera.

## Fasi

Ogni fase finisce con qualcosa di utilizzabile e con test verdi.

### 0. Base solida (completata)
Bug, sicurezza e dipendenze corretti; vedi "Stato della base".

### 1. Motore osservabile (completata)
- `lib.rs`, `capture.rs`, plugin facoltativo, avvio e arresto ripetibili.
- **Fatto quando:** la CLI si comporta come prima; un body da 10 MB arriva identico con cattura attiva; con canale pieno le richieste non rallentano; un client che si disconnette produce uno scambio "interrotto".

### 2. Inspector (grande): prima versione utile
- Lista in tempo reale, filtri, dettaglio con JSON formattato (gzip incluso), tempi, avvio/arresto, scelta del file di configurazione, tema curato.
- Oscuramento attivo da subito (vedi "Sicurezza").
- **Fatto quando:** una sessione reale su GeoSentinel e una su un'API demo si seguono per intero; con 2.000 scambi lo scorrimento resta fluido; una porta occupata mostra un errore chiaro.

### 3. Plugin veri (grande): il pezzo da portfolio
- ABI v2, catena di plugin, contatori, sezione Plugin, ricarica senza riavvio.
- Plugin d'esempio: API key, rate limit, riscrittura header e path.
- **Fatto quando:** i tre esempi funzionano dalla CLI e dalla GUI; i plugin v1 passano gli stessi test di oggi; il rate limit regge richieste concorrenti; un plugin difettoso non sostituisce quello funzionante.

### 4. Rotte e profili (media)
- `routes` nel config, sezioni Rotte e Profili.
- **Fatto quando:** due backend rispondono dalla stessa porta; un profilo salvato nella GUI parte dalla CLI senza modifiche; il `config.yaml` di oggi si carica ancora.

### 5. Guasti e mock (media)
- Plugin "guasti": ritardo, errore fisso, `Retry-After`, connessione interrotta, probabilità. Plugin "mock": risposta fissa per metodo e path.
- Interruttore generale sempre visibile.
- **Fatto quando:** si attivano senza riavviare il proxy e un client riceve risposte finte con il backend spento.

### 6. Rinvio ed esportazione (media)
- Copia come cURL, esportazione HAR, modifica e rinvio, confronto tra due risposte.
- Conferma per ogni metodo diverso da GET/HEAD. Rinvio disabilitato se il body catturato è troncato.
- **Fatto quando:** un rinvio passa dallo stesso percorso del traffico normale ed è riconoscibile nella lista.

### 7. Pubblicazione (media)
- CI (test, clippy, `cargo audit`, build Windows), eseguibile di release, icona, guida per scrivere plugin, README con schermate e GIF.

**Se il tempo stringe:** fasi 1-3 più il README della fase 7 formano già un progetto completo.

## Profilo d'esempio: GeoSentinel

1. Nel `.env` del backend: `SERVER_PORT=8081`. Vale sia per il compose sia per l'avvio dall'IDE, se l'IDE carica quel file.
2. Aether: `listen_addr: "127.0.0.1:8080"`, `target_url: "http://127.0.0.1:8081"`.
3. L'app di debug non cambia: punta già a `http://10.0.2.2:8080`, dove il traffico in chiaro è permesso.

Scenari pronti dalla fase 5: 503 sugli SOS per provare outbox e `Idempotency-Key`, 401 per il refresh, rete lenta.

Cosa sapere, verificato nel codice di GeoSentinel:

- **Foto fuori dalla vista.** Upload e download vanno direttamente a MinIO (`:9000`) con URL firmati. La firma copre l'header `Host`, che il proxy riscrive: ispezionarli richiederebbe un'opzione per preservarlo, non prevista.
- **Rate limit condiviso.** Il backend usa `getRemoteAddr()`, quindi dietro il proxy tutti i telefoni contano come un solo client, con un limite generale di 60 richieste al minuto.
- **Risposte compresse.** Il backend comprime i JSON oltre 1 KB: il visualizzatore decomprime una copia, senza alterare ciò che arriva all'app.
- **Refresh token.** Rinviare un refresh attiva la reuse detection e può chiudere la sessione.
- **iPhone o telefono reale** richiedono l'ascolto sulla rete locale: la GUI lo permette solo con un avviso esplicito.

## Sicurezza

- `Authorization`, `Cookie`, `Set-Cookie`, gli header usati come API key e i campi JSON o query di password, token, codici 2FA e segreti sono oscurati di default. "Mostra" vale per il singolo valore.
- Niente traffico su disco. cURL e HAR escono oscurati; includere i segreti richiede una scelta esplicita.
- I dati personali nei body non sono riconoscibili in automatico in modo affidabile: usare dati di prova, soprattutto per schermate e GIF.
- I plugin non hanno accesso a rete, file o ambiente, ma vedono gli header in chiaro e possono copiarli in una risposta: caricare solo plugin fidati.
- Ascolto solo su loopback, salvo conferma.
- I body sono contenuto non fidato: limite di dimensione anche **dopo** la decompressione e nessuna interpretazione come HTML.

## Verifica

- Motore, rotte e plugin: test con socket reali, come quelli in `src/core/proxy.rs`.
- Oscuramento, filtri, scelta della rotta, contatori e buffer: test unitari senza interfaccia.
- GUI: test dei flussi principali con `egui_kittest`, più una prova manuale con GeoSentinel e l'API demo a fine fase.

## Stato della base

| Problema trovato | Ora |
|---|---|
| Body troncato in silenzio con `Content-Length` + `chunked` (10 byte inviati, 4 arrivati, 200 OK) | Inoltrato intero, `Content-Length` scartato |
| Backend bloccato a metà risposta: attesa senza limite | Interrotta dopo 60 s senza dati |
| Upload più lunghi di 30 s interrotti anche se attivi | Il limite conta solo l'inattività |
| HTTPS verso siti validi rifiutato su Windows (`UnknownIssuer`) | Verifica affidata al sistema operativo |
| HTTP/2 in chiaro accettato, con `h2` vulnerabile | Solo HTTP/1.1 |
| Header falsificabili: `Forwarded`, `X-Forwarded-Host/Port`, `X-Wasm-Processed` | Rimossi o riscritti dal proxy |
| `..` poteva uscire dal path base di `target_url` | 400 |
| `CONNECT` inoltrato; WebSocket trasformato in una GET | 405 e 501 |
| Connessioni inattive e spegnimento senza limite | 10 s |
| Dipendenze con advisory RustSec (`wasmtime` 16, `rustls` 0.21, `h2` 0.3…) | Aggiornate, nessun advisory aperto al 29/12/2026 |

Limiti noti: niente WebSocket, upstream solo HTTP/1.1, `Location` assoluti non riscritti (l'app GeoSentinel non segue i redirect).
