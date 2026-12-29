# Aether Inspector: piano operativo

Stato: **proposta da approvare** (29/12/2026). Nessuna parte della GUI è ancora scritta.

## Obiettivo

Un'app desktop nativa in Rust per osservare e mettere alla prova il traffico tra l'app GeoSentinel e il suo backend. Deve essere utile nel lavoro quotidiano e presentabile come progetto da portfolio.

**Vincolo principale:** Aether Proxy resta un reverse proxy estendibile in WASM, usabile da riga di comando. La GUI è un'aggiunta opzionale sopra lo stesso motore:

- `aether-proxy --config … --wasm …` continua a funzionare come oggi;
- `cargo build` non compila nessuna dipendenza grafica;
- senza inspector collegato, il proxy non copia né conserva alcun body.

**Fuori dallo scopo:** intercettare HTTPS di terzi (niente CA locale), sostituire mitmproxy, dashboard web o remota, salvare il traffico in un database.

## Approcci valutati

| Scelta | Alternative | Motivo |
|---|---|---|
| **Stesso processo**: la GUI avvia il motore come libreria | Processo separato con API di amministrazione | L'API aggiungerebbe un protocollo, autenticazione e una superficie d'attacco. Ha senso solo per osservare un proxy remoto, che oggi non serve. |
| **egui / eframe 0.35** | Slint, iced, gpui | Licenza MIT/Apache, tabella virtualizzata in `egui_extras`, aggiornamento continuo naturale per dati in tempo reale. Già compilata con la toolchain di questo PC (Rust 1.94, windows-gnu). Slint è GPL o royalty-free con condizioni; iced e gpui non sono stati provati qui. |
| **Feature Cargo `gui`** nello stesso package | Workspace con più crate | Un solo confine da mantenere. Si passa al workspace se la GUI cresce molto. |

Il costo di egui è l'aspetto predefinito, che sa di strumento interno: per questo il tema è un lavoro esplicito della fase 2.

## Architettura

```
 App GeoSentinel ──► :8080 ┌────────────── motore (tokio) ─────────────┐ ──► :8081 backend
                           │ controlli → guasti simulati → WASM → client│
                           └───────────┬───────────────────▲───────────┘
                         eventi        │ canale limitato   │ comandi
                         (try_send)    ▼                   │ (avvia, ferma, regole, rinvia)
                           ┌──────────────── GUI (egui) ───────────────┐
                           │ archivio in memoria → lista → dettaglio    │
                           └────────────────────────────────────────────┘
```

- **Il traffico non aspetta mai la GUI.** Gli eventi passano da un canale limitato con `try_send`; se è pieno l'evento si perde e la GUI mostra quanti ne ha persi.
- **La cattura** si innesta in `IdleTimeoutBody` (`src/core/body.rs`), da cui passano già tutti i body: copia fino a 256 KB per direzione, poi segna "troncato". Lo streaming verso il client non cambia.
- **L'archivio** è un buffer circolare: massimo 2.000 scambi o 64 MB, solo in memoria.

File previsti:

```
src/lib.rs            espone i moduli; main.rs diventa un client della libreria
src/core/capture.rs   eventi, copia limitata, oscuramento
src/core/faults.rs    regole dei guasti simulati
src/bin/inspector/    main.rs, store.rs, theme.rs, views/ (feature "gui")
```

## Uso con GeoSentinel

1. Nel `.env` del backend: `SERVER_PORT=8081`. Vale sia per il compose sia per l'avvio dall'IDE, se l'IDE carica quel file.
2. Aether: `listen_addr: "127.0.0.1:8080"`, `target_url: "http://127.0.0.1:8081"`.
3. L'app di debug non cambia: punta già a `http://10.0.2.2:8080`, dove il traffico in chiaro è permesso.

Cosa sapere, verificato nel codice di GeoSentinel:

- **Foto fuori dalla vista.** Upload e download vanno direttamente a MinIO (`:9000`) con URL firmati. La firma copre l'header `Host`, che oggi il proxy riscrive: per ispezionarli serve prima l'opzione della fase 6.
- **Rate limit condiviso.** Il backend usa `getRemoteAddr()`, quindi dietro il proxy tutti i telefoni contano come un solo client. Il limite generale è 60 richieste al minuto: con più dispositivi, o rinviando richieste, i 429 possono dipendere da questo.
- **Risposte compresse.** Il backend comprime i JSON oltre 1 KB: il visualizzatore deve decomprimere una copia, senza alterare ciò che arriva all'app.
- **iPhone o telefono reale** richiedono l'ascolto sulla rete locale: la GUI lo permette solo con un avviso esplicito.

## Schermata

```
┌ Aether ───────────── ● In ascolto 127.0.0.1:8080 → :8081 ── [Ferma] ┐
│ [Filtra per path, metodo, stato…]  [Solo errori] [Pausa] [Svuota]   │
├───────┬──────┬───────────────────────────┬──────┬───────┬───────────┤
│ Ora   │ Met. │ Path                      │ Stato│ Durata│ Dimensione│
│ 17:02 │ GET  │ /api/v1/trails            │ 304  │ 12 ms │ 0 B       │
│ 17:02 │ POST │ /api/v1/sos            ⚡ │ 503  │ 2,0 s │ 312 B     │
├───────┴──────┴───────────────────────────┴──────┴───────┴───────────┤
│ Richiesta │ Risposta │ Tempi │ Plugin                               │
│ authorization: Bearer ••••••            [Mostra]  [Copia come cURL] │
│ { "latitude": 39.36, … }                                            │
└─────────────────────────────────────────────────────────────────────┘
  ⚡ = guasto simulato da Aether, non un errore del backend
```

I path sono illustrativi. Tema chiaro e scuro; lo stato non è mai indicato dal solo colore; lista usabile da tastiera.

## Fasi

Ogni fase finisce con qualcosa di utilizzabile e con test verdi.

### 0. Base solida — completata
Bug, sicurezza e dipendenze corretti; vedi "Stato della base".

### 1. Motore osservabile (media)
- `lib.rs`, `capture.rs`, plugin WASM facoltativo (`--wasm` resta valido), avvio e arresto ripetibili.
- **Fatto quando:** la CLI si comporta come prima; un body da 10 MB arriva identico con cattura attiva; con canale pieno le richieste non rallentano; un client che si disconnette produce uno scambio "interrotto".

### 2. Inspector di base (grande) — prima versione utile
- Lista in tempo reale, filtri, dettaglio con header e JSON formattato (gzip incluso), tempi, avvio/arresto, scelta di config e plugin, tema curato.
- Oscuramento attivo da subito (vedi "Sicurezza").
- **Fatto quando:** una sessione reale login → sentieri → prenotazione si segue per intero; con 2.000 scambi lo scorrimento resta fluido; una porta occupata mostra un errore chiaro.

### 3. Guasti simulati (media) — la funzione distintiva
- Regole per metodo e path: ritardo, risposta fissa (503, 429 con `Retry-After`), connessione interrotta, probabilità.
- Interruttore generale sempre visibile e risposte simulate marcate nella lista.
- Scenari pronti per GeoSentinel: 503 sugli SOS per provare outbox e `Idempotency-Key`, 401 per il refresh, rete lenta.
- **Fatto quando:** gli scenari si attivano senza riavviare il proxy e l'app reagisce come previsto dalla sua politica di retry.

### 4. Plugin WASM veri (grande) — il pezzo da portfolio
- Oggi un plugin vede solo lo `User-Agent`. Una ABI v2 gli passa metodo, path e header in JSON e riceve una decisione: prosegui, modifica header, rispondi, ritarda.
- La ABI attuale resta supportata: si sceglie in base alle funzioni esportate.
- Pannello Plugin: ricarica senza riavvio, durata, fuel consumato, errori. Un plugin difettoso non sostituisce quello funzionante.
- **Fatto quando:** uno scenario della fase 3 è riscritto come plugin d'esempio e i plugin v1 passano gli stessi test di oggi.

### 5. Rinvio ed esportazione (media)
- Copia come cURL, esportazione HAR, modifica e rinvio, confronto tra due risposte.
- Conferma per ogni metodo diverso da GET/HEAD. Avviso specifico sul refresh: riusare un refresh token attiva la reuse detection e può chiudere la sessione.
- **Fatto quando:** un rinvio passa dallo stesso percorso del traffico normale ed è riconoscibile nella lista.

### 6. Rifinitura e pubblicazione (media)
- CI (test, clippy, `cargo audit`, build Windows), eseguibile di release, icona, README con schermate e GIF.
- Opzionale: secondo listener per MinIO con `Host` originale preservato; WebSocket.

**Ordine consigliato:** 1 → 2 → 3, uso reale con GeoSentinel, poi 4 → 5 → 6. Se il tempo stringe, 1-3 più il README della fase 6 formano già un progetto completo.

## Sicurezza

- `Authorization`, `Cookie`, `Set-Cookie` e i campi JSON o query di password, token, codici 2FA e segreti sono oscurati di default. "Mostra" vale per il singolo valore.
- Niente traffico su disco. cURL e HAR escono oscurati; includere i segreti richiede una scelta esplicita.
- I dati di posizione degli SOS non sono riconoscibili in automatico in modo affidabile: usare dati di prova, soprattutto per schermate e GIF.
- Ascolto solo su loopback, salvo conferma.
- I body sono contenuto non fidato: limite di dimensione anche **dopo** la decompressione e nessuna interpretazione come HTML.

## Verifica

- Motore: test con socket reali, come quelli in `src/core/proxy.rs`.
- Oscuramento, filtri, regole e buffer: test unitari senza interfaccia.
- GUI: test dei flussi principali con `egui_kittest`, più una prova manuale con GeoSentinel a fine fase.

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
