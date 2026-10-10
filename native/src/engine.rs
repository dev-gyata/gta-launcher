use crate::{host::syscalls::Fs, io::Data, memory::Memory};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};
use wasmtime::{Config, Engine, ExternType, Instance, Module, SharedMemory, Store, Val};
#[derive(Clone, Deserialize)]
pub struct DataConfig {
    pub dir: Option<PathBuf>,
    pub url: Option<String>,
}
#[derive(Clone, Deserialize)]
pub struct RunConfig {
    pub build_dir: PathBuf,
    pub data: DataConfig,
    pub cache_dir: PathBuf,
    pub support_dir: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub module_ints: std::collections::HashMap<String, i32>,
    #[serde(default = "default_cap")]
    pub heap_cap_gb: u64,
    #[serde(default = "default_jit")]
    pub jit: String,
    /// 0 the start menu asks, 1 Story Mode, 2 Sandbox Mode, 3 Sandbox Mode on env_test (the page's ?mode= and ?map=).
    #[serde(default)]
    pub start_mode: u32,
    /// Run a game.wasm other than the build this runtime was written for (its imports and asm constants may differ).
    #[serde(default)]
    pub allow_unknown_module: bool,
}
/// SHA-256 of b/8b0b5899ed/game.wasm, the only build the host imports were ported for. The module runs with the heap
/// Spectre mitigations off (speed; one trusted program per process), so it is not a sandbox for arbitrary code: anything
/// else, such as a module a mirror server substituted, is refused unless the caller opts in.
pub const GAME_WASM_SHA256: &str =
    "11ca8d2c04c5e843d18ff4aea4899d72c86973c6b031df334e67c446b2ae83e0";
fn default_cap() -> u64 {
    if cfg!(target_os = "ios") { 6 } else { 16 }
}
fn default_jit() -> String {
    "auto".into()
}
#[derive(Clone, Serialize)]
pub struct Status {
    pub state: String,
    pub fps: f64,
    pub footprint_mb: u64,
    pub heap_mb: u64,
    pub crash: String,
    pub first_gpu_ms: Option<u64>,
    pub first_present_ms: Option<u64>,
    pub validation_errors: u64,
    pub gpu_error: String,
    pub draws_per_frame: f64,
}
pub struct Runtime {
    pub engine: Engine,
    pub module: Module,
    pub memory: Memory,
    pub data: Data,
    pub config: RunConfig,
    pub stop: Arc<AtomicBool>,
    pub fs: Mutex<Fs>,
    pub handles: Mutex<Vec<std::thread::JoinHandle<()>>>,
    pub started: Instant,
    pub wall_start_ms: f64,
    pub status: Mutex<Status>,
    pub io_started: AtomicBool,
    pub gpu_started: AtomicBool,
    pub main_thread: AtomicU64,
    pub input_block: AtomicU64,
    pub mailboxes: Mutex<std::collections::HashMap<u64, Arc<AtomicBool>>>,
}
pub struct Host {
    pub runtime: Arc<Runtime>,
    pub instance: Option<Instance>,
    pub pthread: u64,
    pub pending_mailbox: Arc<AtomicBool>,
    pub keepalive: bool,
    /// Set by the creating thread when the engine names this thread as frame-critical (threads::observe_log).
    pub promote: Arc<AtomicBool>,
}
impl Runtime {
    pub fn prepare(config: RunConfig) -> Result<Arc<Self>> {
        let started = Instant::now();
        let wall_start_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs_f64()
            * 1000.;
        ensure!(
            (3..=16).contains(&config.heap_cap_gb),
            "heap cap must be 3..16 GB"
        );
        ensure!(
            !cfg!(target_os = "ios") || config.heap_cap_gb <= 6,
            "iOS build heap cap is 6 GB"
        );
        let cap = config.heap_cap_gb * 1024 * 1024 * 1024;
        let mut c = Config::new();
        c.wasm_memory64(true)
            .wasm_threads(true)
            .shared_memory(true)
            .wasm_bulk_memory(true)
            .memory_may_move(false)
            .memory_reservation(cap)
            .max_wasm_stack(4 * 1024 * 1024)
            .async_stack_size(8 * 1024 * 1024);
        c.memory_guard_size(if cfg!(target_os = "ios") {
            65536
        } else {
            32 * 1024 * 1024
        });
        c.epoch_interruption(!cfg!(any(target_os = "ios", target_os = "android")));
        unsafe {
            c.cranelift_flag_set("enable_heap_access_spectre_mitigation", "false");
            c.cranelift_flag_set("enable_table_access_spectre_mitigation", "false");
        }
        let pulley = config.jit == "off"
            || (cfg!(target_os = "ios") && config.jit == "auto" && !jit_available());
        ensure!(
            ["auto", "on", "off"].contains(&config.jit.as_str()),
            "invalid jit mode"
        );
        if pulley {
            c.target("pulley64")?;
        }
        let engine = Engine::new(&c)?;
        // A source that is a server, not a folder: the engine is fetched once into the build folder (its hash is
        // checked below like any other copy).
        let module_path = config.build_dir.join("game.wasm");
        if !module_path.exists()
            && let Some(url) = &config.data.url
        {
            crate::emit("[runtime] fetching game.wasm from the mirror server");
            let bytes = crate::io::http::get(&format!(
                "{}/b/8b0b5899ed/game.wasm",
                url.trim_end_matches('/')
            ))?;
            std::fs::create_dir_all(&config.build_dir)?;
            let temp = config.build_dir.join("game.wasm.tmp");
            std::fs::write(&temp, bytes)?;
            std::fs::rename(temp, &module_path)?;
        }
        let wasm = std::fs::read(&module_path)
            .with_context(|| format!("reading {}", module_path.display()))?;
        let digest = format!("{:x}", Sha256::digest(&wasm));
        ensure!(
            digest == GAME_WASM_SHA256 || config.allow_unknown_module,
            "game.wasm is not build 8b0b5899ed (SHA-256 {digest}); refusing to run it"
        );
        let target = if pulley {
            "pulley64"
        } else {
            std::env::consts::ARCH
        };
        std::fs::create_dir_all(&config.cache_dir)?;
        let cache = config.cache_dir.join(format!(
            "{digest}-wasmtime49.0.2-{target}-{}-cap{}-v2.cwasm",
            std::env::consts::OS,
            config.heap_cap_gb
        ));
        let t = Instant::now();
        // Only deserialize runtime-created code from the application's private cache. A cache this build cannot load
        // (another Wasmtime patch version or compiler settings) is compiled again, not an error.
        let cached = if cache.exists() {
            match unsafe { Module::deserialize_file(&engine, &cache) } {
                Ok(module) => Some(module),
                Err(e) => {
                    crate::emit(&format!("[runtime] cache unusable, compiling again: {e:#}"));
                    let _ = std::fs::remove_file(&cache);
                    None
                }
            }
        } else {
            None
        };
        let module = if let Some(module) = cached {
            crate::emit(&format!(
                "[runtime] cache hit: {:.3}s; start elapsed {:.3}s",
                t.elapsed().as_secs_f64(),
                started.elapsed().as_secs_f64()
            ));
            module
        } else {
            crate::emit(&format!("[runtime] compiling {target} (wasmtime 49.0.2)"));
            let module = Module::new(&engine, &wasm)?;
            crate::emit(&format!(
                "[runtime] Cranelift compile: {:.3}s",
                t.elapsed().as_secs_f64()
            ));
            let tmp = cache.with_extension("tmp");
            std::fs::write(&tmp, module.serialize()?)?;
            std::fs::rename(tmp, &cache)?;
            module
        };
        let ty = module
            .imports()
            .find_map(|i| {
                if i.module() == "env" && i.name() == "memory" {
                    match i.ty() {
                        ExternType::Memory(t) => Some(t),
                        _ => None,
                    }
                } else {
                    None
                }
            })
            .context("missing env.memory")?;
        ensure!(
            ty.minimum() * 65536 <= cap,
            "module minimum exceeds heap cap"
        );
        let mut mt = wasmtime::MemoryType::builder();
        mt.memory64(true)
            .shared(true)
            .min(ty.minimum())
            .max(Some(cap / 65536));
        let memory = Memory(SharedMemory::new(&engine, mt.build()?)?);
        let data = Data::open(
            config.data.dir.as_deref(),
            config.data.url.as_deref(),
            config.args.iter().any(|s| s == "-textureQuality=0"),
        )?;
        crate::io::disk::raise_file_limit();
        let fs = Mutex::new(Fs::new(config.support_dir.clone())?);
        let heap_mb = memory.0.data_size() as u64 / 1048576;
        Ok(Arc::new(Self {
            engine,
            module,
            memory,
            data,
            config,
            stop: Arc::new(AtomicBool::new(false)),
            fs,
            handles: Mutex::new(vec![]),
            started,
            wall_start_ms,
            status: Mutex::new(Status {
                state: "running".into(),
                fps: 0.,
                footprint_mb: 0,
                heap_mb,
                crash: String::new(),
                first_gpu_ms: None,
                first_present_ms: None,
                validation_errors: 0,
                gpu_error: String::new(),
                draws_per_frame: 0.,
            }),
            io_started: AtomicBool::new(false),
            gpu_started: AtomicBool::new(false),
            main_thread: AtomicU64::new(0),
            input_block: AtomicU64::new(0),
            mailboxes: Mutex::new(Default::default()),
        }))
    }
    pub fn instance(self: &Arc<Self>, pthread: u64) -> Result<(Store<Host>, Instance)> {
        if self.stop.load(Ordering::Acquire) {
            return Err(crate::host::eh::Exit(0).into());
        }
        let pending = if pthread != 0 {
            self.mailboxes
                .lock()
                .unwrap()
                .entry(pthread)
                .or_insert_with(|| Arc::new(AtomicBool::new(false)))
                .clone()
        } else {
            Arc::new(AtomicBool::new(false))
        };
        let mut store = Store::new(
            &self.engine,
            Host {
                runtime: self.clone(),
                instance: None,
                pthread,
                pending_mailbox: pending,
                keepalive: false,
                promote: Arc::new(AtomicBool::new(false)),
            },
        );
        store.set_epoch_deadline(1);
        // A Store created after shutdown began must not adopt a fresh epoch deadline.
        if self.stop.load(Ordering::Acquire) {
            return Err(crate::host::eh::Exit(0).into());
        }
        let linker = crate::host::linker(self, &store)?;
        if pthread == 0 {
            crate::emit(&format!(
                "[runtime] linked {} function imports and shared env.memory",
                self.module
                    .imports()
                    .filter(|i| matches!(i.ty(), ExternType::Func(_)))
                    .count()
            ));
        }
        let instance = linker.instantiate(&mut store, &self.module)?;
        store.data_mut().instance = Some(instance);
        Ok((store, instance))
    }
    pub fn run_main(self: &Arc<Self>) -> Result<()> {
        crate::threads::init_priority();
        let (mut store, i) = self.instance(0)?;
        crate::emit(&format!(
            "[runtime] instance ready at {:.3}s; heap {} MB",
            self.started.elapsed().as_secs_f64(),
            self.memory.0.data_size() / 1048576
        ));
        call(&mut store, i, "__wasm_call_ctors", &[])?;
        let mut args = vec!["pg-run".to_string()];
        args.extend(self.config.args.clone());
        let mut ptrs = Vec::new();
        for arg in &args {
            let p = call(
                &mut store,
                i,
                "_emscripten_stack_alloc",
                &[Val::I64((arg.len() + 1) as i64)],
            )?[0]
                .i64()
                .unwrap() as u64;
            self.memory.write(p, arg.as_bytes())?;
            self.memory.write(p + arg.len() as u64, &[0])?;
            ptrs.push(p);
        }
        let argv = call(
            &mut store,
            i,
            "_emscripten_stack_alloc",
            &[Val::I64(((ptrs.len() + 1) * 8) as i64)],
        )?[0]
            .i64()
            .unwrap() as u64;
        for (n, p) in ptrs.iter().enumerate() {
            self.memory.put64(argv + n as u64 * 8, *p)?;
        }
        self.memory.put64(argv + ptrs.len() as u64 * 8, 0)?;
        let result = match call(
            &mut store,
            i,
            "__main_argc_argv",
            &[Val::I32(args.len() as i32), Val::I64(argv as i64)],
        ) {
            Ok(v) => {
                crate::emit(&format!("[runtime] main returned {v:?}"));
                Ok(())
            }
            Err(e)
                if e.downcast_ref::<crate::host::eh::Exit>().is_some()
                    || e.downcast_ref::<crate::host::eh::Unwind>().is_some() =>
            {
                Ok(())
            }
            Err(e) => Err(e),
        };
        result?;
        // An Emscripten "unwind" returns to the worker event loop with its Store alive.
        while store.data().keepalive && !self.stop.load(Ordering::Acquire) {
            let pthread = store.data().pthread;
            if pthread != 0 {
                self.memory.0.atomic_wait32(
                    pthread,
                    pthread as u32,
                    Some(crate::threads::IDLE_WAIT),
                )?;
                store.data().pending_mailbox.store(false, Ordering::Release);
                self.memory.store(pthread + 204, 1)?;
                call(&mut store, i, "_emscripten_check_mailbox", &[])?;
            } else {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        Ok(())
    }
    pub fn launch(self: &Arc<Self>) -> Result<()> {
        let mut handles = self.handles.lock().unwrap();
        ensure!(!self.stop.load(Ordering::Acquire), "runtime stopping");
        let r = self.clone();
        let h = std::thread::Builder::new()
            .name("pg-main".into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                if let Err(e) = r.run_main() {
                    if !r.stop.load(Ordering::Acquire) {
                        r.crash(&e);
                    }
                } else {
                    r.status.lock().unwrap().state = "stopped".into();
                }
            })?;
        handles.push(h);
        let r = self.clone();
        let monitor = std::thread::Builder::new()
            .name("pg-status".into())
            .spawn(move || {
                while !r.stop.load(Ordering::Acquire) {
                    for _ in 0..50 {
                        if r.stop.load(Ordering::Acquire) {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    let mut status = r.status.lock().unwrap();
                    if status.state != "running" {
                        return;
                    }
                    status.heap_mb = r.memory.0.data_size() as u64 / 1048576;
                    status.footprint_mb = crate::footprint_mb();
                    let line = format!(
                        "[status] {} fps={:.1} heap={} MB footprint={} MB first_gpu={:?}",
                        status.state,
                        status.fps,
                        status.heap_mb,
                        status.footprint_mb,
                        status.first_gpu_ms
                    );
                    drop(status);
                    crate::emit(&line);
                }
            });
        match monitor {
            Ok(monitor) => handles.push(monitor),
            Err(e) => crate::emit(&format!("[runtime] status monitor unavailable: {e}")),
        }
        Ok(())
    }
    pub fn crash(&self, e: &anyhow::Error) {
        crate::emit(&format!("[runtime] CRASH: {e:#}"));
        let mut s = self.status.lock().unwrap();
        s.state = "crashed".into();
        s.crash = format!("{e:#}");
    }
    pub fn stop(&self) -> Result<()> {
        let stopping = Instant::now();
        ensure!(
            !cfg!(any(target_os = "ios", target_os = "android")),
            "stop unsupported on phones"
        );
        let threads = {
            let mut handles = self.handles.lock().unwrap();
            self.stop.store(true, Ordering::Release);
            self.engine.increment_epoch();
            std::mem::take(&mut *handles)
        };
        // Epoch checks run in guest code, not inside Wasmtime atomic waits.
        // Wake every possible wait address without changing any guest bytes.
        // Stop scanning as soon as all threads have observed the epoch trap.
        while threads.iter().any(|h| !h.is_finished()) {
            for addr in (0..self.memory.0.data_size() as u64).step_by(4) {
                self.memory.0.atomic_notify(addr, u32::MAX)?;
                if addr % 262144 == 0 && threads.iter().all(|h| h.is_finished()) {
                    break;
                }
            }
        }
        for h in threads {
            let _ = h.join();
        }
        self.status.lock().unwrap().state = "stopped".into();
        crate::emit(&format!(
            "[runtime] stopped and joined all workers in {:.3}s",
            stopping.elapsed().as_secs_f64()
        ));
        Ok(())
    }
}
pub fn call(store: &mut Store<Host>, i: Instance, name: &str, args: &[Val]) -> Result<Vec<Val>> {
    let f = i
        .get_func(&mut *store, name)
        .with_context(|| format!("missing export {name}"))?;
    let mut out = f
        .ty(&*store)
        .results()
        .map(|t| Val::default_for_ty(&t).unwrap())
        .collect::<Vec<_>>();
    f.call(store, args, &mut out)?;
    Ok(out)
}
fn jit_available() -> bool {
    unsafe {
        let p = libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        );
        if p == libc::MAP_FAILED {
            false
        } else {
            libc::munmap(p, 4096);
            true
        }
    }
}
