use anyhow::Result;
use pg_runtime::engine::{DataConfig, RunConfig, Runtime, call};
use std::sync::Arc;
use wasmtime::Val;
fn fixture(wat: &str) -> Result<Arc<Runtime>> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("pg-wasm-test-{}-{id}", std::process::id()));
    std::fs::create_dir_all(dir.join("data"))?;
    std::fs::write(dir.join("game.wasm"), wat::parse_str(wat)?)?;
    std::fs::write(dir.join("data/manifest.json"), br#"{"files":[]}"#)?;
    Runtime::prepare(RunConfig {
        build_dir: dir.clone(),
        data: DataConfig {
            dir: Some(dir.join("data")),
            url: None,
        },
        cache_dir: dir.join("cache"),
        support_dir: dir.join("support"),
        args: vec![],
        module_ints: Default::default(),
        heap_cap_gb: 3,
        http_cache_mb: 48,
        jit: "on".into(),
        allow_unknown_module: true,
        gpu_diagnostics: false,
        start_mode: 0,
    })
}

#[test]
fn first_runtime_failure_is_retained_and_audio_stays_suspended() -> Result<()> {
    let r = fixture(r#"(module (import "env" "memory" (memory i64 1 49152 shared)))"#)?;
    r.crash(&anyhow::anyhow!("first render failure"));
    r.crash(&anyhow::anyhow!("secondary worker failure"));
    assert_eq!(r.status.lock().unwrap().crash, "first render failure");
    assert!(r.crashed.load(std::sync::atomic::Ordering::Acquire));
    assert!(r.audio.status().suspended);
    std::fs::remove_dir_all(&r.config.build_dir)?;
    Ok(())
}

#[test]
fn a_module_other_than_the_known_build_is_refused() -> anyhow::Result<()> {
    let dir = std::env::temp_dir().join(format!("pg-refuse-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("data"))?;
    std::fs::write(dir.join("game.wasm"), wat::parse_str("(module)")?)?;
    std::fs::write(dir.join("data/manifest.json"), br#"{"files":[]}"#)?;
    let result = Runtime::prepare(RunConfig {
        build_dir: dir.clone(),
        data: DataConfig {
            dir: Some(dir.join("data")),
            url: None,
        },
        cache_dir: dir.join("cache"),
        support_dir: dir.join("support"),
        args: vec![],
        module_ints: Default::default(),
        heap_cap_gb: 3,
        http_cache_mb: 48,
        jit: "on".into(),
        allow_unknown_module: false,
        gpu_diagnostics: false,
        start_mode: 0,
    });
    let message = format!(
        "{:#}",
        result.err().expect("an unknown module must be refused")
    );
    assert!(message.contains("refusing to run it"), "{message}");
    std::fs::remove_dir_all(dir).ok();
    Ok(())
}
#[test]
fn invoke_longjmp_restores_stack_and_sets_threw_but_preserves_other_traps() -> Result<()> {
    let r = fixture(
        r#"(module
    (import "env" "memory" (memory i64 1 49152 shared))
    (import "env" "_emscripten_throw_longjmp" (func $throw))
    (import "env" "invoke_ij" (func $invoke (param i64 i64) (result i32)))
    (import "env" "wasm_now_ms" (func $now (result f64)))
    (table (export "__indirect_function_table") i64 2 funcref)
    (global $sp (mut i64) (i64.const 1234))
    (global $threw (mut i64) (i64.const 0))
    (func (export "emscripten_stack_get_current") (result i64) global.get $sp)
    (func (export "_emscripten_stack_restore") (param i64) local.get 0 global.set $sp)
    (func (export "setThrew") (param i64 i32) local.get 0 global.set $threw)
    (func (export "get_threw") (result i64) global.get $threw)
    (func $callee (param i64) (result i32)
      i64.const 555 global.set $sp
      local.get 0 i64.eqz if call $throw else unreachable end i32.const 9)
    (elem (i64.const 1) func $callee)
    (func (export "run") (param i64) (result i32) i64.const 1 local.get 0 call $invoke)
    (func (export "now") (result f64) call $now)
 )"#,
    )?;
    let (mut s, i) = r.instance(0)?;
    assert_eq!(call(&mut s, i, "run", &[Val::I64(0)])?[0].i32(), Some(0));
    assert_eq!(
        call(&mut s, i, "emscripten_stack_get_current", &[])?[0].i64(),
        Some(1234)
    );
    assert_eq!(call(&mut s, i, "get_threw", &[])?[0].i64(), Some(1));
    let error = call(&mut s, i, "run", &[Val::I64(1)]).unwrap_err();
    assert!(error.downcast_ref::<wasmtime::Trap>().is_some());
    assert_eq!(
        call(&mut s, i, "emscripten_stack_get_current", &[])?[0].i64(),
        Some(1234)
    );
    assert!(call(&mut s, i, "now", &[])?[0].f64().unwrap() > 1_000_000.);
    std::fs::remove_dir_all(&r.config.build_dir)?;
    Ok(())
}
#[test]
fn unknown_imports_are_rejected() -> Result<()> {
    let r = fixture(
        r#"(module (import "env" "memory" (memory i64 1 49152 shared)) (import "env" "unrecognized" (func)))"#,
    )?;
    let error = r.instance(0).err().unwrap();
    assert!(error.to_string().contains("env.unrecognized"));
    std::fs::remove_dir_all(&r.config.build_dir)?;
    Ok(())
}

#[test]
fn stop_wakes_a_thread_in_an_indefinite_atomic_wait() -> Result<()> {
    let r = fixture(r#"(module (import "env" "memory" (memory i64 1 49152 shared)))"#)?;
    let m = r.memory.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        tx.send(()).unwrap();
        m.0.atomic_wait32(4096, 0, None).unwrap();
    });
    r.handles.lock().unwrap().push(h);
    rx.recv()?;
    r.stop()?;
    assert!(r.stop.load(std::sync::atomic::Ordering::Acquire));
    std::fs::remove_dir_all(&r.config.build_dir)?;
    Ok(())
}

#[test]
fn pthread_start_follows_stack_init_tls_mailbox_entry_exit_order() -> Result<()> {
    let r = fixture(
        r#"(module
    (import "env" "memory" (memory i64 1 49152 shared))
    (table (export "__indirect_function_table") i64 2 funcref)
    (global $stage (mut i32) (i32.const 0))
    (global $thread (mut i64) (i64.const 0))
    (func $require (param i32) local.get 0 i32.eqz if unreachable end)
    (func (export "emscripten_stack_set_limits") (param i64 i64)
       global.get $stage i32.eqz call $require
       local.get 0 i64.const 32768 i64.eq call $require
       local.get 1 i64.const 28672 i64.eq call $require
       i32.const 1 global.set $stage)
    (func (export "_emscripten_stack_restore") (param i64)
       global.get $stage i32.const 1 i32.eq call $require
       local.get 0 i64.const 32768 i64.eq call $require
       i32.const 2 global.set $stage)
    (func (export "_emscripten_thread_init") (param i64 i32 i32 i32 i32 i32)
       global.get $stage i32.const 2 i32.eq call $require
       local.get 0 global.set $thread
       local.get 1 i32.eqz call $require local.get 2 i32.eqz call $require
       local.get 3 i32.const 1 i32.eq call $require
       local.get 4 i32.eqz call $require local.get 5 i32.eqz call $require
       i32.const 3 global.set $stage)
    (func (export "_emscripten_tls_init") (result i64)
       global.get $stage i32.const 3 i32.eq call $require
       i32.const 4 global.set $stage i64.const 0)
    (func $entry (param i64) (result i64)
       global.get $stage i32.const 4 i32.eq call $require
       global.get $thread i64.const 204 i64.add i32.atomic.load i32.const 1 i32.eq call $require
       local.get 0 i64.const 123 i64.eq call $require
       i32.const 5 global.set $stage i64.const 7)
    (func (export "_emscripten_thread_exit") (param i64)
       global.get $stage i32.const 5 i32.eq call $require
       local.get 0 i64.const 7 i64.eq call $require
       i64.const 8192 i32.const 7 i32.atomic.store)
    (elem (i64.const 1) func $entry)
 )"#,
    )?;
    r.memory.put64(1024 + 80, 32768)?;
    r.memory.put64(1024 + 88, 4096)?;
    pg_runtime::threads::spawn(&r, 1024, 1, 123)?;
    let t = std::time::Instant::now();
    while r.memory.load(8192)? != 7 {
        assert!(
            t.elapsed().as_secs() < 5,
            "pthread never reached exit: {}",
            r.status.lock().unwrap().crash
        );
        std::thread::yield_now();
    }
    r.stop()?;
    std::fs::remove_dir_all(&r.config.build_dir)?;
    Ok(())
}

#[test]
fn live_runtime_keeps_store_for_mailbox_notifications() -> Result<()> {
    let r = fixture(
        r#"(module
    (import "env" "memory" (memory i64 1 49152 shared))
    (import "env" "emscripten_exit_with_live_runtime" (func $unwind))
    (table (export "__indirect_function_table") i64 2 funcref)
    (func (export "emscripten_stack_set_limits") (param i64 i64))
    (func (export "_emscripten_stack_restore") (param i64))
    (func (export "_emscripten_thread_init") (param i64 i32 i32 i32 i32 i32))
    (func (export "_emscripten_tls_init") (result i64) i64.const 0)
    (func $entry (param i64) (result i64)
       i64.const 8192 i32.const 1 i32.atomic.store call $unwind i64.const 0)
    (func (export "_emscripten_check_mailbox")
       i64.const 9000 i32.atomic.load
       if i64.const 9000 i32.const 0 i32.atomic.store
          i64.const 9004 i32.const 1 i32.atomic.store end)
    (elem (i64.const 1) func $entry)
 )"#,
    )?;
    r.memory.put64(1024, 1024)?;
    r.memory.put64(1024 + 80, 32768)?;
    r.memory.put64(1024 + 88, 4096)?;
    pg_runtime::threads::spawn(&r, 1024, 1, 0)?;
    let started = std::time::Instant::now();
    while r.memory.load(8192)? == 0 {
        assert!(started.elapsed().as_secs() < 5);
        std::thread::yield_now();
    }
    r.memory.store(9000, 1)?;
    r.memory.notify(1024)?;
    while r.memory.load(9004)? == 0 {
        assert!(started.elapsed().as_secs() < 5, "mailbox never consumed");
        std::thread::yield_now();
    }
    assert_eq!(r.memory.load(9000)?, 0);
    assert_eq!(r.memory.load(1024 + 204)?, 1);
    r.stop()?;
    std::fs::remove_dir_all(&r.config.build_dir)?;
    Ok(())
}

#[test]
fn stopping_rejects_new_stores_and_pthreads() -> Result<()> {
    let r = fixture(r#"(module (import "env" "memory" (memory i64 1 49152 shared)))"#)?;
    r.stop()?;
    assert!(r.instance(0).is_err());
    assert!(pg_runtime::threads::spawn(&r, 1024, 1, 0).is_err());
    assert!(r.handles.lock().unwrap().is_empty());
    std::fs::remove_dir_all(&r.config.build_dir)?;
    Ok(())
}
