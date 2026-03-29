# Aether Proxy 🚀

Aether Proxy è un API Gateway (Reverse Proxy) ad alte prestazioni ed estremamente customizzabile, scritto in **Rust**. Sfrutta un'architettura **completamente asincrona** governata dall'ecosistema `tokio` e `hyper`, ed estende le sue capacità di routing nativo introducendo un sofisticato ambiente di esecuzione per plugin scritto in **WebAssembly (WASM)**.

Questo permette agli sviluppatori di intercettare velocemente il traffico e manipolare intestazioni o payload caricando script isolati pre-compilati senza dover riavviare o ricompilare il blocco proxy nativo.

## ✨ Funzionalità Chiave

- ⚡ **Architettura Asincrona & Non-Bloccante**: Costruito sopra `tokio`, non teme il traffico parallelo massivo.
- 🧩 **Motore WebAssembly Integrato**: Esecuzione dei plugin a velocità quasi nativa grazie al runtime `Wasmtime`, ottimizzato tramite `PoolingAllocationStrategy` per ridurre virtualmente a 0 l'overhead dei cold-start per ogni richiesta.
- 📡 **Proxy L7 Trasparente (RFC 7239)**: Inietta nativamente e popola dinamicamente gli header del traffico inoltrato (`X-Forwarded-For`, `X-Real-IP`, ecc.).
- 🛡️ **Graceful Shutdown**: Gestione corretta dei segnali `ctrl-c` ed espulsione pacifica delle sessioni attive HTTP prima che il socket venga chiuso.
- 📊 **Log per Sistemi Cloud**: Esporta su console nativamente tracce strutturate (`JSON`) adatte alla delivery su framework come Datadog, ELK o fluentd, sfruttando lo standard `tracing`.

## 🏗️ Architettura

Il reverse proxy agisce esaminando le chiamate HTTP sul listener associato. Prima che il traffico raggiunga il target finale originario, la Request passa da un handler intermedio: il demone isola momentaneamente il worker dal nodo Wasm in `spawn_blocking`, inietta nei byte di input una snapshot della memoria della Request e il plugin WASM applica in-place le alterazioni logiche prima di consentire formalmente l'inoltro di rete verso la destinazione configurata.

---

## 🛠️ Prerequisiti

Per compilare ed eseguire Aether Proxy localmente sono richiesti:

* [Rust](https://www.rust-lang.org/tools/install) (Edizione 2021) e `cargo` installati sul tuo sistema.
* Un compilatore o SDK per WebAssembly se intendi compilare plugin `.wasm` sorgenti separatamente.

---

## 🚀 Guida all'avvio (Getting Started)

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
All'avvio dovrai specificare non solo la posizione del file di configurazione, ma anche il puntatore assoluto al demone plugin `.wasm` compilato pre-assegnato che il proxy incamerà.

Avvia Aether Proxy definendo gli argomenti `config` e `wasm`:

```bash
# Esempio usando cargo
cargo run --release -- --config config.yaml --wasm path/to/plugin.wasm

# Ovvero direttamente dal binary
./target/release/aether-proxy --config config.yaml --wasm path/to/plugin.wasm
```

A questo punto il proxy sarà up & running sulla porta impostata, reindirizzando coerentemente i flussi di dati verso il parametro di targeting!

---

## 🧠 Scrivere un Plugin per Wasmtime
Affinché il plugin `.wasm` sia supportato fluidamente, l'ABI del progetto prevede l'esportazione verso l'host di due funzioni per la gestione della memoria ospitata (`alloc` e `dealloc`) e di una entry function chiamata `filter`.

In futuro verranno implementate le specifiche complete WASI per estendere l'I/O tra file stream nativi e isolamento proxy!
