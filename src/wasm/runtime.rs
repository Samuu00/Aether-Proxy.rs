use anyhow::{Context, Result};
use std::path::PathBuf;
use wasmtime::*;

pub struct WasmRuntime {
    engine: Engine,
    instance_pre: InstancePre<()>,
}

impl WasmRuntime {
    pub fn new(path: PathBuf) -> Result<Self> {
        let mut config = Config::new();
        config.allocation_strategy(InstanceAllocationStrategy::Pooling(PoolingAllocationConfig::default()));
        let engine = Engine::new(&config).unwrap_or_else(|_| Engine::default());
        // Carica il modulo WASM dal percorso specificato
        let module = Module::from_file(&engine, &path)
            .with_context(|| format!("Errore nel caricamento del file wasm da {:?}", path))?;

        let linker = Linker::new(&engine);
        let instance_pre = linker.instantiate_pre(&module)
            .context("Error creating pre-instantiated module")?;

        Ok(Self { engine, instance_pre })
    }

    pub fn execute_plugin(&self, input: &[u8]) -> Result<Vec<u8>> {
    // 1. Creiamo lo Store: l'ambiente isolato per questa esecuzione
    let mut store = Store::new(&self.engine, ());
    let instance = self.instance_pre.instantiate(&mut store)
        .context("Failed to spawn instance from instance_pre")?;

    // 2. Recuperiamo la memoria e le funzioni esportate dal plugin (ABI)
    let memory = instance
        .get_memory(&mut store, "memory")
        .context("Il plugin non esporta la memoria 'memory'")?;

    // Otteniamo i puntatori alle funzioni con tipizzazione forte
    let alloc_fn = instance.get_typed_func::<u32, u32>(&mut store, "alloc")?;
    let filter_fn = instance.get_typed_func::<(u32, u32), u32>(&mut store, "filter")?;
    let dealloc_fn = instance.get_typed_func::<(u32, u32), ()>(&mut store, "dealloc")?;

    // 3. Allocazione nel Guest
    let len = input.len() as u32;
    let ptr = alloc_fn.call(&mut store, len)
        .context("Fallita l'allocazione di memoria nel modulo Wasm")?;

    let result = (|| -> Result<Vec<u8>> {
        // 4. Scrittura dei dati nella memoria lineare del Guest
        memory.write(&mut store, ptr as usize, input)
            .context("Fallita la scrittura nella memoria Wasm")?;

        // 5. Invocazione della logica (il plugin trasforma i dati in-place)
        let new_len = filter_fn.call(&mut store, (ptr, len))
            .context("Errore durante l'esecuzione della funzione filter nel Wasm")?;

        // 6. Lettura del risultato (stesso puntatore, nuova lunghezza se necessario)
        let mut result = vec![0u8; new_len as usize];
        memory.read(&mut store, ptr as usize, &mut result)
            .context("Fallita la lettura del risultato dalla memoria Wasm")?;

        Ok(result)
    })();

    // 7. Cleanup incodizionato: Liberiamo la memoria nel Guest per evitare memory leak
    let _ = dealloc_fn.call(&mut store, (ptr, len));

    result
}
}
