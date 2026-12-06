use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use wasmtime::*;

/// Budget di istruzioni per singola esecuzione: un plugin in loop infinito
/// viene interrotto invece di bloccare per sempre un thread del pool.
const FUEL_PER_CALL: u64 = 10_000_000;

pub struct WasmRuntime {
    engine: Engine,
    instance_pre: InstancePre<()>,
}

impl WasmRuntime {
    pub fn new(path: PathBuf) -> Result<Self> {
        let mut config = Config::new();
        config.consume_fuel(true);
        config.allocation_strategy(InstanceAllocationStrategy::Pooling(PoolingAllocationConfig::default()));
        // Il pooling allocator limita anche la memoria per istanza: se non è disponibile
        // falliamo all'avvio invece di ripiegare in silenzio su un engine senza limiti.
        let engine = Engine::new(&config).context("Impossibile creare l'engine Wasm")?;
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
        store.set_fuel(FUEL_PER_CALL)?;
        let instance = self.instance_pre.instantiate(&mut store)
            .context("Failed to spawn instance from instance_pre")?;

        // 2. Recuperiamo la memoria e le funzioni esportate dal plugin (ABI)
        let memory = instance
            .get_memory(&mut store, "memory")
            .context("Il plugin non esporta la memoria 'memory'")?;

        let alloc_fn = instance.get_typed_func::<u32, u32>(&mut store, "alloc")?;
        let filter_fn = instance.get_typed_func::<(u32, u32), u32>(&mut store, "filter")?;
        let dealloc_fn = instance.get_typed_func::<(u32, u32), ()>(&mut store, "dealloc")?;

        // 3. Allocazione nel Guest
        let len = u32::try_from(input.len()).context("Input troppo grande per il plugin")?;
        let ptr = alloc_fn.call(&mut store, len)
            .context("Fallita l'allocazione di memoria nel modulo Wasm")?;

        // 4. Scrittura, esecuzione (trasformazione in-place) e lettura del risultato
        memory.write(&mut store, ptr as usize, input)
            .context("Fallita la scrittura nella memoria Wasm")?;

        let new_len = filter_fn.call(&mut store, (ptr, len))
            .context("Errore durante l'esecuzione della funzione filter nel Wasm")?;

        // L'ABI è in-place: il risultato non può superare il buffer allocato.
        // Senza questo controllo un plugin potrebbe far allocare all'host fino a 4 GiB.
        if new_len > len {
            bail!("Il plugin ha restituito una lunghezza ({new_len}) maggiore dell'input ({len})");
        }

        let start = ptr as usize;
        let result = memory.data(&store)
            .get(start..start + new_len as usize)
            .context("Il risultato del plugin è fuori dalla memoria Wasm")?
            .to_vec();

        // Lo Store viene distrutto a fine funzione (insieme a tutta la memoria guest):
        // dealloc è solo cortesia verso il plugin, un suo errore non è rilevante.
        let _ = dealloc_fn.call(&mut store, (ptr, len));

        Ok(result)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Scrive un modulo WAT su file temporaneo e lo carica.
    pub(crate) fn runtime_from_wat(name: &str, filter_body: &str) -> WasmRuntime {
        let wat = format!(
            r#"(module
                (memory (export "memory") 1)
                (func (export "alloc") (param i32) (result i32) i32.const 1024)
                (func (export "dealloc") (param i32 i32))
                (func (export "filter") (param $ptr i32) (param $len i32) (result i32) {filter_body}))"#
        );
        let path = std::env::temp_dir().join(format!("aether_test_{}_{name}.wat", std::process::id()));
        std::fs::write(&path, wat).unwrap();
        let rt = WasmRuntime::new(path.clone()).unwrap();
        let _ = std::fs::remove_file(path);
        rt
    }

    pub(crate) const ECHO: &str = "local.get $len";

    #[test]
    fn echo_roundtrip() {
        let rt = runtime_from_wat("echo", ECHO);
        assert_eq!(rt.execute_plugin(b"curl/8.0").unwrap(), b"curl/8.0");
        assert_eq!(rt.execute_plugin(b"").unwrap(), b"");
    }

    #[test]
    fn shrinking_is_allowed() {
        let rt = runtime_from_wat("shrink", "i32.const 4");
        assert_eq!(rt.execute_plugin(b"curl/8.0").unwrap(), b"curl");
    }

    #[test]
    fn infinite_loop_is_interrupted() {
        let rt = runtime_from_wat("loop", "(loop br 0) i32.const 0");
        assert!(rt.execute_plugin(b"x").is_err());
    }

    #[test]
    fn oversized_length_is_rejected() {
        let rt = runtime_from_wat("huge", "i32.const -1");
        assert!(rt.execute_plugin(b"x").is_err());
    }
}
