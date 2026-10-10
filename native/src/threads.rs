//! Startup follows game.js handleMessage(cmd==2), establishStackSpace and invokeEntryPoint.
use crate::{
    engine::{Host, Runtime, call},
    host::eh,
};
use anyhow::{Context, Result};
use std::sync::{Arc, atomic::Ordering};
use wasmtime::{Caller, Val};
pub fn spawn(runtime: &Arc<Runtime>, pthread: u64, start: u64, arg: u64) -> Result<()> {
    let mut handles = runtime.handles.lock().unwrap();
    anyhow::ensure!(!runtime.stop.load(Ordering::Acquire), "runtime stopping");
    // JS spawnThread registers the target before posting cmd=2 to its worker.
    runtime
        .mailboxes
        .lock()
        .unwrap()
        .entry(pthread)
        .or_insert_with(|| Arc::new(std::sync::atomic::AtomicBool::new(false)));
    // The creator prints the new thread's name right after creating it (see observe_log): keep its promotion flag at hand.
    let promote = Arc::new(std::sync::atomic::AtomicBool::new(false));
    LAST_SPAWNED.with(|l| *l.borrow_mut() = Some(promote.clone()));
    let r = runtime.clone();
    let h = std::thread::Builder::new()
        .name(format!("pg-pthread-{pthread:x}"))
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            if let Err(e) = run(&r, pthread, start, arg, promote) {
                if e.downcast_ref::<eh::Exit>().is_none() && !r.stop.load(Ordering::Acquire) {
                    r.crash(&e);
                }
            }
        })?;
    handles.push(h);
    Ok(())
}
fn run(
    r: &Arc<Runtime>,
    pthread: u64,
    start: u64,
    arg: u64,
    promote: Arc<std::sync::atomic::AtomicBool>,
) -> Result<()> {
    let (mut s, i) = r.instance(pthread)?;
    s.data_mut().promote = promote;
    // initRuntime on a pthread marks initialized, but does NOT call ctors or FS.init.
    let high = r.memory.u64(pthread + 80)?;
    let size = r.memory.u64(pthread + 88)?;
    call(
        &mut s,
        i,
        "emscripten_stack_set_limits",
        &[Val::I64(high as i64), Val::I64((high - size) as i64)],
    )?;
    call(
        &mut s,
        i,
        "_emscripten_stack_restore",
        &[Val::I64(high as i64)],
    )?;
    call(
        &mut s,
        i,
        "_emscripten_thread_init",
        &[
            Val::I64(pthread as i64),
            Val::I32(0),
            Val::I32(0),
            Val::I32(1),
            Val::I32(0),
            Val::I32(0),
        ],
    )?;
    call(&mut s, i, "_emscripten_tls_init", &[])?;
    r.memory.store(pthread + 204, 1)?; // thread_mailbox_await: waitingAsync flag.
    set_priority(false);
    let table = i
        .get_table(&mut s, "__indirect_function_table")
        .context("missing function table")?;
    let f = table
        .get(&mut s, start)
        .and_then(|e| match e {
            wasmtime::Ref::Func(f) => f,
            _ => None,
        })
        .context("pthread start routine missing")?;
    let mut out = [Val::I64(0)];
    match f.call(&mut s, &[Val::I64(arg as i64)], &mut out) {
        Ok(()) => {
            if !s.data().keepalive {
                call(&mut s, i, "_emscripten_thread_exit", &out)?;
            }
        }
        Err(e) if e.downcast_ref::<eh::Unwind>().is_some() => {}
        Err(e) => {
            if !r.stop.load(Ordering::Acquire) {
                let _ = call(&mut s, i, "_emscripten_thread_crashed", &[]);
            }
            return Err(e.into());
        }
    }
    // JS workers return to their event loop; retain the Store for mailbox callbacks.
    // Emscripten wakes a thread that waits in its event loop by notifying the pthread address from wasm (no host call
    // when waiting_async is set), so every wake checks the mailbox. A notify that arrives during the check is not seen by
    // the next wait: the short timeout picks it up. Only threads parked in their event loop come here (the main thread).
    while s.data().keepalive && !r.stop.load(Ordering::Acquire) {
        r.memory
            .0
            .atomic_wait32(pthread, pthread as u32, Some(IDLE_WAIT))?;
        s.data().pending_mailbox.store(false, Ordering::Release);
        r.memory.store(pthread + 204, 1)?;
        call(&mut s, i, "_emscripten_check_mailbox", &[])?;
    }
    Ok(())
}
pub const IDLE_WAIT: std::time::Duration = std::time::Duration::from_millis(20);
pub fn await_mailbox(c: &mut Caller<'_, Host>, pthread: u64) -> Result<()> {
    c.data().runtime.memory.store(pthread + 204, 1)?;
    Ok(())
}
pub fn notify(c: &mut Caller<'_, Host>, target: u64) -> Result<()> {
    let r = &c.data().runtime;
    if let Some(pending) = r.mailboxes.lock().unwrap().get(&target) {
        pending.store(true, Ordering::Release);
        r.memory.notify(target)?;
    }
    Ok(())
}
pub fn check(c: &mut Caller<'_, Host>) -> Result<()> {
    if c.data().promote.load(Ordering::Relaxed) && c.data().promote.swap(false, Ordering::AcqRel) {
        set_priority(true);
    }
    if c.data().pending_mailbox.swap(false, Ordering::AcqRel) && c.data().pthread != 0 {
        let p = c.data().pthread;
        await_mailbox(c, p)?;
        eh::call(c, "_emscripten_check_mailbox", &[])?;
    }
    Ok(())
}
#[cfg(target_vendor = "apple")]
fn set_priority(interactive: bool) {
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    }
    unsafe {
        pthread_set_qos_class_self_np(if interactive { 0x21 } else { 0x19 }, 0);
    }
}
#[cfg(not(target_vendor = "apple"))]
fn set_priority(interactive: bool) {
    // Linux and Android: a nice value per thread (PRIO_PROCESS with a thread id). Refused without the privilege: ignored.
    unsafe {
        libc::setpriority(
            libc::PRIO_PROCESS,
            libc::gettid() as libc::id_t,
            if interactive { -8 } else { 0 },
        );
    }
}

thread_local! {
    /// Promotion flag of the thread this thread created last.
    static LAST_SPAWNED: std::cell::RefCell<Option<Arc<std::sync::atomic::AtomicBool>>> = const { std::cell::RefCell::new(None) };
}

/// The engine names each thread right after creating it, from the creating thread ("[wasm] engine thread 17: [RAGE]
/// RenderThread" follows that thread's __pthread_create_js; checked in the boot log). The frame-critical ones (render thread,
/// audio mixer) are flagged and take the interactive class at their next host call (a thread sets only its own class).
/// Other log lines say nothing about threads (channel tags like "<[RAGE Audio]>" come from any thread).
pub fn observe_log(line: &str) {
    let Some(name) = line
        .strip_prefix("[wasm] engine thread ")
        .and_then(|l| l.split_once(": "))
        .map(|(_, n)| n)
    else {
        return;
    };
    if name.contains("RenderThread") || name.contains("mixer") {
        if let Some(flag) = LAST_SPAWNED.with(|l| l.borrow_mut().take()) {
            flag.store(true, Ordering::Release);
            crate::emit(&format!("[threads] interactive priority: {name}"));
        }
    }
}

pub fn init_priority() {
    set_priority(false);
}
