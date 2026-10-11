use crate::{host::syscalls::Fs, io::Data, memory::Memory};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    io::Read,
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
    #[serde(default = "default_http_cache_mb")]
    pub http_cache_mb: u64,
    #[serde(default = "default_jit")]
    pub jit: String,
    /// 0 the start menu asks, 1 Story Mode, 2 Sandbox Mode, 3 Sandbox Mode on env_test (the page's ?mode= and ?map=).
    #[serde(default)]
    pub start_mode: u32,
    /// Run a game.wasm other than the build this runtime was written for (its imports and asm constants may differ).
    #[serde(default)]
    pub allow_unknown_module: bool,
    /// Opt-in bounded native GPU metadata trace, exported only on a crash.
    #[serde(default)]
    pub gpu_diagnostics: bool,
}
/// SHA-256 of b/8b0b5899ed/game.wasm, the only build the host imports were ported for. The module runs with the heap
/// Spectre mitigations off (speed; one trusted program per process), so it is not a sandbox for arbitrary code: anything
/// else, such as a module a mirror server substituted, is refused unless the caller opts in.
pub const GAME_WASM_SHA256: &str =
    "11ca8d2c04c5e843d18ff4aea4899d72c86973c6b031df334e67c446b2ae83e0";
fn default_cap() -> u64 {
    if cfg!(target_os = "ios") { 6 } else { 16 }
}
fn default_http_cache_mb() -> u64 {
    48
}
fn http_cache_limit(mb: u64) -> Result<usize> {
    ensure!(mb <= 1024, "HTTP cache budget must be 0..1024 MiB");
    Ok((mb * 1048576) as usize)
}
fn hash_reader(mut reader: impl Read) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
fn validate_module_digest(digest: &str, allow_unknown: bool) -> Result<()> {
    ensure!(
        digest == GAME_WASM_SHA256 || allow_unknown,
        "game.wasm is not build 8b0b5899ed (SHA-256 {digest}); refusing to run it"
    );
    Ok(())
}
fn default_jit() -> String {
    "auto".into()
}
#[derive(Clone, Serialize)]
pub struct Status {
    pub state: String,
    pub fps: f64,
    pub footprint_mb: u64,
    pub peak_footprint_mb: u64,
    pub http_cache_bytes: u64,
    /// Estimates of live GPU allocations, not additive to process footprint.
    pub estimated_gpu_texture_bytes: u64,
    pub estimated_gpu_buffer_bytes: u64,
    pub peak_texture_conversion_scratch_bytes: u64,
    pub presented_frames: u64,
    pub render_width: u32,
    pub render_height: u32,
    pub world_ready: bool,
    pub heap_mb: u64,
    pub crash: String,
    pub first_gpu_ms: Option<u64>,
    pub first_present_ms: Option<u64>,
    pub validation_errors: u64,
    pub gpu_error: String,
    pub gpu_diagnostics: Vec<crate::gpu::diagnostics::Event>,
    pub draws_per_frame: f64,
}
pub struct Runtime {
    pub engine: Engine,
    pub module: Module,
    pub memory: Memory,
    pub data: Data,
    pub config: RunConfig,
    pub stop: Arc<AtomicBool>,
    pub crashed: AtomicBool,
    pub fs: Mutex<Fs>,
    pub handles: Mutex<Vec<std::thread::JoinHandle<()>>>,
    pub started: Instant,
    pub wall_start_ms: f64,
    pub status: Mutex<Status>,
    pub trim_requested: AtomicBool,
    pub io_started: AtomicBool,
    pub gpu_started: AtomicBool,
    pub main_thread: AtomicU64,
    pub input_block: AtomicU64,
    pub audio: crate::audio::Audio,
    pub pad: crate::pad::Pad,
    pub trusted_engine: bool,
    pub gpu_diagnostic_recorder: crate::gpu::diagnostics::Recorder,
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
        let http_cache_bytes = http_cache_limit(config.http_cache_mb)?;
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
        // Check iOS execution permission before reading/compiling the module or reserving its large heap.
        let pulley = use_pulley(&config.jit, cfg!(target_os = "ios"), jit_available)?;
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
            std::fs::create_dir_all(&config.build_dir)?;
            let temp = config.build_dir.join("game.wasm.tmp");
            if let Err(error) = crate::io::http::get_to_file(
                &format!("{}/b/8b0b5899ed/game.wasm", url.trim_end_matches('/')),
                &temp,
            ) {
                let _ = std::fs::remove_file(&temp);
                return Err(error);
            }
            std::fs::rename(temp, &module_path)?;
        }
        let digest = hash_reader(
            std::fs::File::open(&module_path)
                .with_context(|| format!("reading {}", module_path.display()))?,
        )?;
        validate_module_digest(&digest, config.allow_unknown_module)?;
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
            let wasm = std::fs::read(&module_path)?;
            // Recheck the exact bytes compiled in case a source changed during cache lookup.
            let compiled_digest = format!("{:x}", Sha256::digest(&wasm));
            validate_module_digest(&compiled_digest, config.allow_unknown_module)?;
            ensure!(compiled_digest == digest, "game.wasm changed while loading");
            let module = Module::new(&engine, &wasm)?;
            drop(wasm); // Release source bytes before serialization or shared-heap allocation.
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
            http_cache_bytes,
        )?;
        crate::io::disk::raise_file_limit();
        let fs = Mutex::new(Fs::new(config.support_dir.clone())?);
        let heap_mb = memory.0.data_size() as u64 / 1048576;
        let gpu_diagnostic_recorder =
            crate::gpu::diagnostics::Recorder::new(config.gpu_diagnostics);
        Ok(Arc::new(Self {
            engine,
            module,
            memory,
            data,
            config,
            stop: Arc::new(AtomicBool::new(false)),
            crashed: AtomicBool::new(false),
            fs,
            handles: Mutex::new(vec![]),
            started,
            wall_start_ms,
            status: Mutex::new(Status {
                state: "running".into(),
                fps: 0.,
                footprint_mb: crate::footprint_mb(),
                peak_footprint_mb: crate::footprint_mb(),
                http_cache_bytes: 0,
                estimated_gpu_texture_bytes: 0,
                estimated_gpu_buffer_bytes: 0,
                peak_texture_conversion_scratch_bytes: 0,
                presented_frames: 0,
                render_width: 0,
                render_height: 0,
                world_ready: false,
                heap_mb,
                crash: String::new(),
                first_gpu_ms: None,
                first_present_ms: None,
                validation_errors: 0,
                gpu_error: String::new(),
                gpu_diagnostics: Vec::new(),
                draws_per_frame: 0.,
            }),
            trim_requested: AtomicBool::new(false),
            io_started: AtomicBool::new(false),
            gpu_started: AtomicBool::new(false),
            main_thread: AtomicU64::new(0),
            input_block: AtomicU64::new(0),
            audio: crate::audio::Audio::default(),
            pad: crate::pad::Pad::default(),
            trusted_engine: digest == GAME_WASM_SHA256,
            gpu_diagnostic_recorder,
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
        crate::pad::start(self.clone())?;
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
            });
        let h = match h {
            Ok(h) => h,
            Err(e) => {
                // The pad worker already owns this runtime. A failed main spawn must release it
                // even on phones, where stopping a running guest is otherwise unsupported.
                self.stop.store(true, Ordering::Release);
                for worker in handles.drain(..) {
                    let _ = worker.join();
                }
                return Err(e.into());
            }
        };
        handles.push(h);
        let r = self.clone();
        let monitor = std::thread::Builder::new()
            .name("pg-status".into())
            .spawn(move || {
                while !r.stop.load(Ordering::Acquire) {
                    for _ in 0..30 {
                        if r.stop.load(Ordering::Acquire) {
                            return;
                        }
                        if r.trim_requested.swap(false, Ordering::AcqRel) {
                            r.data.backend.trim_cache();
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    let mut status = r.status.lock().unwrap();
                    if status.state != "running" {
                        return;
                    }
                    status.heap_mb = r.memory.0.data_size() as u64 / 1048576;
                    status.footprint_mb = crate::footprint_mb();
                    status.peak_footprint_mb = status.peak_footprint_mb.max(status.footprint_mb);
                    status.http_cache_bytes = r.data.backend.cache_bytes();
                    let line = format!(
                        "[status] {} fps={:.1} heap={} MB footprint={} MB peak={} MB http_cache={} bytes gpu_texture_est={} bytes gpu_buffer_est={} bytes conversion_scratch_peak={} bytes first_gpu={:?}",
                        status.state,
                        status.fps,
                        status.heap_mb,
                        status.footprint_mb,
                        status.peak_footprint_mb,
                        status.http_cache_bytes,
                        status.estimated_gpu_texture_bytes,
                        status.estimated_gpu_buffer_bytes,
                        status.peak_texture_conversion_scratch_bytes,
                        status.first_gpu_ms
                    );
                    drop(status);
                    crate::emit(&line);
                    let audio = r.audio.status();
                    crate::emit(&format!("[audio] running={} suspended={} rate={} callbacks={} underrun_frames={} peak={} errors={} last_error={:?}",
                        audio.running, audio.suspended, audio.sample_rate, audio.callbacks,
                        audio.underrun_frames, audio.peak, audio.device_errors, audio.last_error));
                }
            });
        match monitor {
            Ok(monitor) => handles.push(monitor),
            Err(e) => crate::emit(&format!("[runtime] status monitor unavailable: {e}")),
        }
        Ok(())
    }
    pub fn crash(&self, e: &anyhow::Error) {
        // Other guest threads can fail during teardown. Retain the initiating
        // trap and its snapshot instead of replacing them with secondary errors.
        if self.crashed.swap(true, Ordering::AcqRel) {
            return;
        }
        crate::ffi::apply_activity(self);
        crate::emit(&format!("[runtime] CRASH: {e:#}"));
        self.gpu_diagnostic_recorder
            .record("runtime_crash", Default::default());
        let snapshot = self.gpu_diagnostic_recorder.snapshot();
        let mut s = self.status.lock().unwrap();
        s.state = "crashed".into();
        s.crash = format!("{e:#}");
        s.gpu_diagnostics = snapshot.clone();
        drop(s);
        if !snapshot.is_empty() {
            match serde_json::to_string(&snapshot) {
                Ok(json) => crate::emit(&format!("[gpu] diagnostic crash snapshot: {json}")),
                Err(error) => crate::emit(&format!(
                    "[gpu] diagnostic snapshot serialization failed: {error}"
                )),
            }
        }
    }
    pub fn stop(&self) -> Result<()> {
        let stopping = Instant::now();
        ensure!(
            !cfg!(any(target_os = "ios", target_os = "android")),
            "stop unsupported on phones"
        );
        self.audio.stop();
        self.pad.set_focused(false);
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
fn use_pulley(mode: &str, ios: bool, jit_available: impl FnOnce() -> bool) -> Result<bool> {
    ensure!(["auto", "on", "off"].contains(&mode), "invalid jit mode");
    if ios {
        ensure!(
            mode != "off",
            "jit=off cannot run this game on iOS: its shared memory and threads require JIT execution; \
             the Pulley interpreter cannot run them. Select automatic JIT and launch a development build \
             with JIT access enabled, or use the native runtime on macOS or Android."
        );
        ensure!(
            jit_available(),
            "JIT is unavailable in this iOS process. Launch a development build with JIT access enabled \
             (for example, with an Xcode debugger attached), then retry, or use the native runtime on \
             macOS or Android. This game requires shared memory and threads, which the Pulley interpreter \
             cannot run; an interpreter fallback is unavailable."
        );
    }
    Ok(mode == "off")
}

fn jit_available() -> bool {
    unsafe {
        // Wasmtime publishes code by changing writable pages to executable.
        // Simultaneous RWX is forbidden on Apple Silicon even when this W^X
        // transition is permitted, so probing RWX rejects usable Simulators.
        let page_size = libc::sysconf(libc::_SC_PAGESIZE);
        if page_size <= 0 {
            return false;
        }
        let size = page_size as usize;
        let p = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        );
        if p == libc::MAP_FAILED {
            false
        } else {
            let executable = libc::mprotect(p, size, libc::PROT_READ | libc::PROT_EXEC) == 0;
            libc::munmap(p, size);
            executable
        }
    }
}

#[cfg(test)]
mod jit_policy_tests {
    use super::use_pulley;

    #[test]
    fn ios_without_jit_reports_actionable_error_in_auto_and_on_modes() {
        for mode in ["auto", "on"] {
            let error = use_pulley(mode, true, || false).unwrap_err().to_string();
            assert!(error.contains("JIT"));
            assert!(error.contains("Xcode"));
            assert!(error.contains("threads"));
        }
    }

    #[test]
    fn ios_explicit_off_rejects_incompatible_interpreter_without_probing() {
        let error = use_pulley("off", true, || panic!("must not probe"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("jit=off"));
        assert!(error.contains("threads"));
    }

    #[test]
    fn ios_with_jit_selects_native_execution() {
        for mode in ["auto", "on"] {
            assert!(!use_pulley(mode, true, || true).unwrap());
        }
    }

    #[test]
    fn other_platforms_keep_native_auto_and_on_and_explicit_interpreter() {
        for mode in ["auto", "on"] {
            assert!(!use_pulley(mode, false, || panic!("must not probe")).unwrap());
        }
        assert!(use_pulley("off", false, || panic!("must not probe")).unwrap());
        assert!(use_pulley("invalid", true, || panic!("must not probe")).is_err());
    }
}

#[cfg(test)]
mod memory_optimization_tests {
    use super::*;
    #[test]
    fn streaming_hash_matches_full_digest_across_chunk_boundaries() {
        let bytes = vec![0xa5; 196_613];
        assert_eq!(
            hash_reader(std::io::Cursor::new(&bytes)).unwrap(),
            format!("{:x}", Sha256::digest(&bytes))
        );
    }
    #[test]
    fn module_validation_rejects_unknown_digest_by_default() {
        assert!(validate_module_digest("unknown", false).is_err());
        assert!(validate_module_digest(GAME_WASM_SHA256, false).is_ok());
        assert!(validate_module_digest("unknown", true).is_ok());
    }
    #[test]
    fn cache_configuration_defaults_and_rejects_excessive_limits() {
        let value = serde_json::json!({"build_dir":"build","data":{"dir":"data"},"cache_dir":"cache","support_dir":"support"});
        let config: RunConfig = serde_json::from_value(value).unwrap();
        assert_eq!(config.http_cache_mb, 48);
        assert_eq!(http_cache_limit(8).unwrap(), 8 * 1048576);
        assert_eq!(http_cache_limit(0).unwrap(), 0);
        assert!(http_cache_limit(1025).is_err());
    }
}
