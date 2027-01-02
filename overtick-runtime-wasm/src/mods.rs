use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use overtick_engine::ModCode;
use overtick_types::{ModInput, ModOutput, constants::BOT_MEMORY_MB};
use wasmtime::{
    Config, Engine, Error, InstancePre, Linker, Memory, Module, Store, StoreLimits,
    StoreLimitsBuilder, TypedFunc,
};

use crate::WasmError;

/// Of one turn. Instructions, not time: a mod stops at the same place on every machine.
const FUEL: u64 = 1_000_000_000;
/// To decode the input takes about 100.
const FUEL_PER_BYTE: u64 = 200;

/// A mod made with `overtick_sdk::export_mod!`.
#[derive(Clone)]
pub struct WasmMod {
    instance: InstancePre<StoreLimits>,
    has_failed: Arc<AtomicBool>,
}

struct Guest {
    store: Store<StoreLimits>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    turn: TypedFunc<(), i64>,
}

impl std::fmt::Debug for WasmMod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmMod").finish_non_exhaustive()
    }
}

impl WasmMod {
    pub fn new(wasm: &[u8]) -> Result<Self, WasmError> {
        let mut config = Config::new();
        config.consume_fuel(true);
        config.cranelift_nan_canonicalization(true);
        config.relaxed_simd_deterministic(true);
        let engine = Engine::new(&config).map_err(|e| WasmError::EngineInit(e.to_string()))?;
        let module =
            Module::new(&engine, wasm).map_err(|e| WasmError::Compile(format!("{e:#}")))?;
        let broken = |e: Error| WasmError::Instantiate(format!("{e:#}"));
        // Without imports there is no clock and no randomness to read.
        let instance = Linker::new(&engine).instantiate_pre(&module).map_err(broken)?;
        let this = Self { instance, has_failed: Arc::default() };
        this.start(FUEL).map_err(broken)?;
        Ok(this)
    }

    fn start(&self, fuel: u64) -> Result<Guest, Error> {
        let limits =
            StoreLimitsBuilder::new().memory_size(BOT_MEMORY_MB as usize * 1024 * 1024).build();
        let mut store = Store::new(self.instance.module().engine(), limits);
        store.limiter(|limits| limits);
        store.set_fuel(fuel)?;
        let instance = self.instance.instantiate(&mut store)?;
        let memory =
            instance.get_memory(&mut store, "memory").ok_or_else(|| Error::msg("no memory"))?;
        let alloc = instance.get_typed_func(&mut store, "overtick_mod_alloc")?;
        let turn = instance.get_typed_func(&mut store, "overtick_mod_turn")?;
        Ok(Guest { store, memory, alloc, turn })
    }

    fn try_turn(&self, input: &ModInput<'_>) -> Result<ModOutput, Error> {
        let input = postcard::to_allocvec(input).map_err(Error::msg)?;
        let Guest { mut store, memory, alloc, turn } =
            self.start(FUEL + FUEL_PER_BYTE * input.len() as u64)?;
        let at = alloc.call(&mut store, i32::try_from(input.len())?)?;
        memory.write(&mut store, at.cast_unsigned() as usize, &input)?;
        let output = turn.call(&mut store, ())?.cast_unsigned();
        let (at, len) = ((output >> 32) as usize, (output & 0xFFFF_FFFF) as usize);
        let bytes = memory.data(&store).get(at..at.saturating_add(len)).unwrap_or_default();
        match postcard::take_from_bytes(bytes) {
            Ok((output, [])) => Ok(output),
            _ => Err(Error::msg("it was built with another version of the SDK")),
        }
    }
}

impl ModCode for WasmMod {
    fn turn(&self, input: &ModInput<'_>) -> Option<ModOutput> {
        let result = self.try_turn(input);
        let had_failed = self.has_failed.swap(result.is_err(), Ordering::Relaxed);
        match result {
            Ok(output) => {
                if had_failed {
                    eprintln!("mod, tick {}: works again", input.time);
                }
                for line in &output.logs {
                    eprintln!("mod, tick {}: {line}", input.time);
                }
                Some(output)
            }
            Err(e) => {
                if !had_failed {
                    eprintln!("mod, tick {}: failed: {}", input.time, e.root_cause());
                }
                None
            }
        }
    }
}
