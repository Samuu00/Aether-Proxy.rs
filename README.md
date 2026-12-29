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
