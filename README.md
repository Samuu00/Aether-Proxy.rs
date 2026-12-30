# Aether Proxy 

Aether Proxy è un API Gateway (Reverse Proxy) ad alte prestazioni ed estremamente customizzabile, scritto in **Rust**. Sfrutta un'architettura **completamente asincrona** governata dall'ecosistema `tokio` e `hyper`, ed estende le sue capacità di routing nativo introducendo un sofisticato ambiente di esecuzione per plugin scritto in **WebAssembly (WASM)**.

Questo permette agli sviluppatori di intercettare il traffico e manipolarlo caricando plugin isolati pre-compilati senza dover ricompilare il proxy nativo (il plugin viene caricato all'avvio: per cambiarlo serve un riavvio).

## Funzionalità Chiave

- **Architettura Asincrona & Non-Bloccante**: Costruito sopra `tokio`, non teme il traffico parallelo massivo.
- **Motore WebAssembly Integrato**: Esecuzione dei plugin a velocità quasi nativa grazie al runtime `Wasmtime`, ottimizzato tramite `PoolingAllocationStrategy` per ridurre virtualmente a 0 l'overhead dei cold-start per ogni richiesta.
- **Proxy L7 Trasparente**: Inietta gli header `X-Forwarded-For`, `X-Real-IP`, `X-Forwarded-Proto` e `X-Forwarded-Host` (scartando `Forwarded` e ogni `X-Forwarded-*` inviato dal client, per evitare spoofing) e rimuove gli header hop-by-hop (RFC 9110 §7.6.1) in entrambe le direzioni.
- **Sandbox con limiti**: ogni esecuzione del plugin ha un budget di istruzioni (fuel) e memoria limitata dal pooling allocator; un plugin in loop o malevolo produce un errore 500, non blocca il proxy.
- **Richieste non inoltrabili rifiutate**: segmenti `..` nel path (400), `CONNECT` (405), WebSocket (501, non supportato). Il listener accetta solo HTTP/1.1.
- **Timeout ovunque**: 10 s per gli header in ingresso e le connessioni inattive, 30 s per la risposta del backend, 60 s di inattività sui body. I trasferimenti lunghi ma attivi non vengono interrotti.
- **Graceful Shutdown**: con `ctrl-c` le richieste in corso hanno 10 s per terminare, poi le connessioni vengono chiuse.
- **Log per Sistemi Cloud**: Esporta su console nativamente tracce strutturate (`JSON`) adatte alla delivery su framework come Datadog, ELK o fluentd, sfruttando lo standard `tracing`.

## Architettura

Il reverse proxy agisce esaminando le chiamate HTTP sul listener associato. Prima che il traffico raggiunga il target finale originario, la Request passa da un handler intermedio: il plugin WASM viene eseguito in `spawn_blocking`, riceve i byte dello `User-Agent` della richiesta, li trasforma in-place e il risultato viene inoltrato al backend nell'header `X-Wasm-Processed`.

---

## Prerequisiti

Per compilare ed eseguire Aether Proxy localmente sono richiesti:

* [Rust](https://www.rust-lang.org/tools/install) (Edizione 2021) e `cargo` installati sul tuo sistema.
* Un compilatore o SDK per WebAssembly se intendi compilare plugin `.wasm` sorgenti separatamente.

---

## Guida all'avvio (Getting Started)

### 1. Clonazione e Compilazione
Clona la repository ed entra nella cartella principale del progetto:

```bash
git clone https://github.com/tuo-user/aether-proxy.git
cd aether-proxy
```

Quindi, avvia la build per compilarlo (usa `--release` per abilitare le ottimizzazioni performanti):

```bash
cargo build --release
```

### 2. Configurazione
Il proxy necessita di un file di configurazione (`config.yaml` di base) che indichi l'indirizzo da ascoltare e il server di destinazione su cui inoltrare le richieste.

**Esempio di `config.yaml`**:
```yaml
target_url: "https://httpbin.org" # Il Backend nascosto
listen_addr: "127.0.0.1:8080"     # Porta esposta all'utente
```

### 3. Esecuzione
Avvia Aether Proxy indicando il file di configurazione (`--config`, predefinito `config.yaml`) e, se serve, un plugin `.wasm` compilato (`--wasm`, facoltativo). Senza plugin il proxy inoltra normalmente e l'header `X-Wasm-Processed` non viene aggiunto.

```bash
# Senza plugin
cargo run --release -- --config config.yaml

# Con un plugin
cargo run --release -- --config config.yaml --wasm path/to/plugin.wasm

# Ovvero direttamente dal binary
./target/release/aether-proxy --config config.yaml --wasm path/to/plugin.wasm
```

A questo punto il proxy sarà up & running sulla porta impostata, reindirizzando coerentemente i flussi di dati verso il parametro di targeting!

---

## Scrivere un Plugin per Wasmtime
Affinché il plugin `.wasm` sia supportato, l'ABI del progetto prevede l'esportazione della memoria `memory`, di due funzioni per la gestione della memoria ospitata (`alloc(len) -> ptr` e `dealloc(ptr, len)`) e di una entry function `filter(ptr, len) -> new_len`, che trasforma il buffer in-place. `new_len` non può superare `len`.

Un plugin di esempio (identità) si trova in `plugin/`:

```bash
cd plugin
cargo build --release --target wasm32-unknown-unknown
# -> plugin/target/wasm32-unknown-unknown/release/plugin.wasm
```

## Test

```bash
cargo test
```

> **Windows + Git Bash**: se la build fallisce con `gcc.exe ... exit code: 1` senza altri messaggi, metti la toolchain MSYS2 prima nel PATH: `export PATH=/c/msys64/mingw64/bin:$PATH`.

In futuro verranno implementate le specifiche complete WASI per estendere l'I/O tra file stream nativi e isolamento proxy!
