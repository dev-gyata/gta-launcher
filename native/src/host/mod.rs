pub mod eh;
pub mod emscripten;
pub mod syscalls;
use crate::engine::{Host, Runtime};
use anyhow::{Context, Result, bail, ensure};
use std::sync::{Arc, atomic::Ordering};
use wasmtime::{Caller, ExternType, Linker, Store, Val};
const KNOWN: &str = "wasm_now_ms wasm_hang_line_js wasm_audio_publish_js wasm_httpfs_io_start_js wasm_httpfs_manifest_js wasm_userdata_page_js wasm_userdata_put_js wasm_userdata_delete_js wgpu_start_worker wasm_has_page_js wasm_input_publish_js wasm_module_int_js emscripten_get_now wasm_print_line_js emscripten_stack_snapshot emscripten_stack_unwind_buffer emscripten_asm_const_int emscripten_get_heap_max exit invoke_vjj invoke_ij invoke_vj invoke_vjij invoke_jjij invoke_vjii invoke_iji invoke_vjjii invoke_jjiiijij invoke_ijji invoke_ijjiii emscripten_asm_const_int_sync_on_main_thread proc_exit _tzset_js _abort_js clock_time_get fd_close emscripten_date_now _emscripten_thread_set_strongref emscripten_exit_with_live_runtime __syscall_fcntl64 __syscall_openat __syscall_ioctl fd_write fd_read __syscall_fstat64 __syscall_stat64 __syscall_newfstatat __syscall_lstat64 __syscall_ftruncate64 __syscall_getcwd environ_sizes_get environ_get _emscripten_init_main_thread_js _emscripten_thread_mailbox_await fd_seek __syscall_mkdirat _mktime_js _localtime_js _gmtime_js fd_pread _emscripten_receive_on_main_thread_js emscripten_check_blocking_allowed __pthread_create_js _emscripten_thread_cleanup fd_pwrite __syscall_getdents64 __syscall_unlinkat __syscall_rmdir __syscall_renameat __syscall_poll __syscall_statfs64 emscripten_num_logical_cores _emscripten_system _emscripten_notify_mailbox_postmessage emscripten_resize_heap _emscripten_throw_longjmp __syscall_accept4 __syscall_connect __syscall_getsockname __syscall_getsockopt __syscall_recvfrom __syscall_sendto __syscall_setsockopt __syscall_shutdown __syscall_socket";
const SOCKETS: &str = "__syscall_accept4 __syscall_connect __syscall_getsockname __syscall_getsockopt __syscall_recvfrom __syscall_sendto __syscall_setsockopt __syscall_shutdown __syscall_socket __syscall_bind __syscall_listen";
/// Calls per import since start (all threads), for `PG_PROFILE=1` in pg-run: which host calls are worth a fast path.
static COUNTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::BTreeMap<String, Arc<std::sync::atomic::AtomicU64>>>,
> = std::sync::LazyLock::new(Default::default);
pub fn profile_report() -> String {
    let mut v: Vec<(String, u64)> = COUNTS
        .lock()
        .unwrap()
        .iter()
        .map(|(k, c)| (k.clone(), c.load(Ordering::Relaxed)))
        .filter(|(_, n)| *n > 0)
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1));
    v.iter()
        .take(20)
        .map(|(k, n)| format!("{k} {n}"))
        .collect::<Vec<_>>()
        .join(" | ")
}
pub fn linker(r: &Arc<Runtime>, store: &Store<Host>) -> Result<Linker<Host>> {
    let mut l = Linker::new(&r.engine);
    let mut unknown = Vec::new();
    for i in r.module.imports() {
        if i.module() == "env" && i.name() == "memory" {
            l.define(store, "env", "memory", r.memory.0.clone())?;
            continue;
        }
        if !["env", "wasi_snapshot_preview1"].contains(&i.module())
            || !KNOWN.split_whitespace().any(|n| n == i.name())
        {
            unknown.push(format!("{}.{}", i.module(), i.name()));
            continue;
        }
        let ExternType::Func(ty) = i.ty() else {
            bail!("unexpected import type")
        };
        let name = i.name().to_owned();
        // The clocks are by far the hottest imports (the engine's spin waits read wasm_now_ms ~650,000 times a second while
        // booting, measured with PG_PROFILE=1): typed closures with no name lookup and no allocation.
        if matches!(
            i.name(),
            "wasm_now_ms" | "emscripten_date_now" | "emscripten_get_now"
        ) {
            let count = COUNTS
                .lock()
                .unwrap()
                .entry(name.clone())
                .or_default()
                .clone();
            let monotonic = i.name() == "emscripten_get_now";
            let (origin, started) = (r.wall_start_ms, r.started);
            l.func_wrap(
                i.module(),
                i.name(),
                move |mut c: Caller<'_, Host>| -> wasmtime::Result<f64> {
                    count.fetch_add(1, Ordering::Relaxed);
                    crate::threads::check(&mut c).map_err(wasmtime::Error::from_anyhow)?;
                    Ok(if monotonic {
                        origin + started.elapsed().as_secs_f64() * 1000.
                    } else {
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0., |d| d.as_secs_f64() * 1000.)
                    })
                },
            )?;
            continue;
        }
        let count = COUNTS
            .lock()
            .unwrap()
            .entry(name.clone())
            .or_default()
            .clone();
        let result_types = ty.results().collect::<Vec<_>>();
        l.func_new(i.module(), i.name(), ty, move |mut c, a, out| {
            count.fetch_add(1, Ordering::Relaxed);
            (|| -> anyhow::Result<()> {
                for (slot, ty) in out.iter_mut().zip(&result_types) {
                    *slot = Val::default_for_ty(ty).context("unsupported host result type")?;
                }
                if name.starts_with("invoke_") {
                    return eh::invoke(&mut c, a, out);
                }
                // JS event-loop mailbox work is serviced at host boundaries on this Store.
                if name != "_emscripten_receive_on_main_thread_js" {
                    crate::threads::check(&mut c)?;
                }
                let value = dispatch(&mut c, &name, a).with_context(|| format!("host {name}"))?;
                if let Some(v) = out.first_mut() {
                    *v = match v {
                        Val::I32(_) => Val::I32(value as i32),
                        Val::I64(_) => Val::I64(value as i64),
                        Val::F64(_) => Val::F64(value.to_bits()),
                        _ => bail!("unsupported host return"),
                    };
                }
                Ok(())
            })()
            .map_err(wasmtime::Error::from_anyhow)
        })?;
    }
    ensure!(
        unknown.is_empty(),
        "unknown imports: {}",
        unknown.join(", ")
    );
    Ok(l)
}
fn number(v: &Val) -> f64 {
    match v {
        Val::I32(x) => *x as f64,
        Val::I64(x) => *x as f64,
        Val::F64(x) => f64::from_bits(*x),
        _ => 0.,
    }
}
fn integer(v: &Val) -> i64 {
    match v {
        Val::I32(x) => *x as i64,
        Val::I64(x) => *x,
        Val::F64(x) => f64::from_bits(*x) as i64,
        _ => 0,
    }
}
fn asm(c: &mut Caller<'_, Host>, code: u64, args: &[u64]) -> Result<i32> {
    if code == 7980558 {
        ensure!(args.len() >= 2, "locale args missing");
        let n = args[1].min(6) as usize;
        let mut bytes = vec![0; n];
        let local = [0, n as u64];
        let ret = emscripten::asm_const(code, &local, &mut bytes)?;
        c.data().runtime.memory.write(args[0], &bytes)?;
        Ok(ret)
    } else {
        emscripten::asm_const(code, args, &mut [])
    }
}
fn asm_args(c: &Caller<'_, Host>, sig: u64, mut buf: u64) -> Result<Vec<u64>> {
    let m = &c.data().runtime.memory;
    let sig = m.cstr(sig)?;
    let mut out = Vec::new();
    for ch in sig.bytes() {
        let wide = ch != b'i';
        if wide && buf % 8 != 0 {
            buf += 4
        }
        let val = match ch {
            b'i' => m.load(buf)? as i32 as i64 as u64,
            b'p' | b'j' => m.u64(buf)?,
            b'd' | b'f' => f64::from_bits(m.u64(buf)?) as u64,
            _ => bail!("unknown asm signature"),
        };
        out.push(val);
        buf += if wide { 8 } else { 4 };
    }
    Ok(out)
}
pub fn dispatch(c: &mut Caller<'_, Host>, name: &str, args: &[Val]) -> Result<f64> {
    let a: Vec<i64> = args.iter().map(integer).collect();
    let u = |i: usize| a[i] as u64;
    let r = c.data().runtime.clone();
    let m = r.memory.clone();
    Ok(match name {
        "wasm_now_ms" | "emscripten_date_now" => {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs_f64()
                * 1000.
        }
        "emscripten_get_now" => r.wall_start_ms + r.started.elapsed().as_secs_f64() * 1000.,
        "wasm_print_line_js" | "wasm_hang_line_js" => {
            let line = m.cstr(u(0))?;
            crate::threads::observe_log(&line);
            crate::emit(&line);
            0.
        }
        "clock_time_get" => {
            if !(0..=3).contains(&a[0]) {
                return Ok(28.);
            }
            let ns = if a[0] == 0 {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos()
            } else {
                ((r.wall_start_ms + r.started.elapsed().as_secs_f64() * 1000.) * 1e6).round()
                    as u128
            };
            m.put64(u(2), ns as u64)?;
            0.
        }
        "wasm_httpfs_manifest_js" => {
            if a[1] as usize > r.data.manifest.len() {
                m.write(u(0), &r.data.manifest)?;
                m.write(u(0) + r.data.manifest.len() as u64, &[0])?;
            }
            r.data.manifest.len() as f64
        }
        "wasm_httpfs_io_start_js" => {
            let mut registry = r.handles.lock().unwrap();
            ensure!(!r.stop.load(Ordering::Acquire), "runtime stopping");
            if !r.io_started.swap(true, Ordering::AcqRel) {
                let handles = crate::io::start(
                    m,
                    u(0),
                    r.data.backend.clone(),
                    r.stop.clone(),
                    r.data.bootset.clone(),
                )?;
                registry.extend(handles);
            }
            0.
        }
        "wasm_has_page_js" | "wasm_userdata_page_js" => 1.,
        "wasm_userdata_put_js" => {
            crate::userdata::put(
                &r.config.support_dir,
                &m.cstr(u(0))?,
                &m.read(u(1), u(2) as usize)?,
                number(&args[3]),
            )?;
            0.
        }
        "wasm_userdata_delete_js" => {
            crate::userdata::delete(&r.config.support_dir, &m.cstr(u(0))?)?;
            0.
        }
        "wgpu_start_worker" => {
            crate::gpu::start(&r, u(0), u(1) as u32)?;
            0.
        }
        "wasm_audio_publish_js" => {
            crate::audio::publish(u(0), a[1] as u32);
            0.
        }
        "wasm_input_publish_js" => {
            r.input_block.store(u(0), Ordering::Release);
            let get = |prefix: &str, default: u32| {
                r.config
                    .args
                    .iter()
                    .rev()
                    .find_map(|s| s.strip_prefix(prefix)?.parse().ok())
                    .unwrap_or(default)
            };
            let (width, height) =
                crate::gpu::surface_size().unwrap_or((get("-width=", 1280), get("-height=", 720)));
            // a choice made in the launcher before this point wins over the configured mode
            let chosen = crate::ffi::START_MODE_CHOICE.load(Ordering::Acquire);
            let mode = if chosen != 0 {
                chosen
            } else {
                r.config.start_mode
            };
            crate::input::publish(&m, u(0), width, height, mode)?;
            if crate::gpu::is_suspended() {
                m.store(u(0) + 280, 0)?;
            }
            0.
        }
        "wasm_module_int_js" => *r
            .config
            .module_ints
            .get(&m.cstr(u(0))?)
            .unwrap_or(&(a[1] as i32)) as f64,
        "emscripten_get_heap_max" => (r.config.heap_cap_gb * 1024 * 1024 * 1024) as f64,
        "emscripten_resize_heap" => {
            let old = m.0.data_size() as u64;
            let max = r.config.heap_cap_gb * 1024 * 1024 * 1024;
            let mut ok = 0.;
            for n in emscripten::growth_candidates(old, u(0), max) {
                if m.0.grow((n - old) / 65536).is_ok() {
                    crate::emit(&format!("[heap] {} -> {} MB", old / 1048576, n / 1048576));
                    ok = 1.;
                    break;
                }
            }
            ok
        }
        "emscripten_stack_snapshot"
        | "emscripten_stack_unwind_buffer"
        | "emscripten_check_blocking_allowed"
        | "_emscripten_thread_set_strongref" => 0.,
        "emscripten_num_logical_cores" => {
            if r.config.args.iter().any(|s| s == "-numCores=2") {
                2.
            } else {
                std::thread::available_parallelism()?.get() as f64
            }
        }
        "_emscripten_system" => -1.,
        "exit" | "proc_exit" => return Err(eh::Exit(a[0] as i32).into()),
        "_abort_js" => bail!("Aborted()"),
        "_emscripten_throw_longjmp" => return Err(eh::EmscriptenEh.into()),
        "emscripten_exit_with_live_runtime" => {
            c.data_mut().keepalive = true;
            return Err(eh::Unwind.into());
        }
        "emscripten_asm_const_int" | "emscripten_asm_const_int_sync_on_main_thread" => {
            let values = asm_args(c, u(1), u(2))?;
            asm(c, u(0), &values)? as f64
        }
        "_emscripten_init_main_thread_js" => {
            let tb = u(0);
            r.main_thread.store(tb, Ordering::Release);
            c.data_mut().pthread = tb;
            r.mailboxes
                .lock()
                .unwrap()
                .insert(tb, c.data().pending_mailbox.clone());
            // loader.js runs in a Worker: !ENVIRONMENT_IS_WORKER = false, can_block=true.
            eh::call(
                c,
                "_emscripten_thread_init",
                &[
                    Val::I64(tb as i64),
                    Val::I32(0),
                    Val::I32(1),
                    Val::I32(1),
                    Val::I32(1048576),
                    Val::I32(0),
                ],
            )?;
            eh::call(c, "_emscripten_tls_init", &[])?;
            0.
        }
        "__pthread_create_js" => match crate::threads::spawn(&r, u(0), u(2), u(3)) {
            Ok(()) => 0.,
            Err(e) => {
                crate::emit(&format!("[pthread] create failed: {e:#}"));
                6.
            }
        },
        "_emscripten_thread_mailbox_await" => {
            crate::threads::await_mailbox(c, u(0))?;
            0.
        }
        "_emscripten_notify_mailbox_postmessage" => {
            crate::threads::notify(c, u(0))?;
            0.
        }
        "_emscripten_thread_cleanup" => {
            r.mailboxes.lock().unwrap().remove(&u(0));
            m.notify(u(0))?;
            eh::call(c, "_emscripten_thread_free_data", &[Val::I64(a[0])])?;
            0.
        }
        "_emscripten_receive_on_main_thread_js" => receive(c, &a)?,
        "_gmtime_js" | "_localtime_js" => {
            write_time(&m, a[0], u(1), name == "_gmtime_js")?;
            0.
        }
        "_mktime_js" => {
            let mut tm: libc::tm = unsafe { std::mem::zeroed() };
            tm.tm_sec = m.load(u(0))? as i32;
            tm.tm_min = m.load(u(0) + 4)? as i32;
            tm.tm_hour = m.load(u(0) + 8)? as i32;
            tm.tm_mday = m.load(u(0) + 12)? as i32;
            tm.tm_mon = m.load(u(0) + 16)? as i32;
            tm.tm_year = m.load(u(0) + 20)? as i32;
            tm.tm_isdst = m.load(u(0) + 32)? as i32;
            let t = unsafe { libc::mktime(&mut tm) };
            write_time(&m, t, u(0), false)?;
            t as f64
        }
        "_tzset_js" => {
            tzset(&m, &a)?;
            0.
        }
        n if SOCKETS.split_whitespace().any(|s| s == n) => -52.,
        n if n.starts_with("__syscall_") || n.starts_with("fd_") || n.starts_with("environ_") => {
            syscalls::dispatch(n, &a, &m, &mut r.fs.lock().unwrap())? as f64
        }
        _ => bail!("unknown host function {name}"),
    })
}
fn write_time(m: &crate::memory::Memory, time: i64, p: u64, utc: bool) -> Result<()> {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let t = time as libc::time_t;
    let result = unsafe {
        if utc {
            libc::gmtime_r(&t, &mut tm)
        } else {
            libc::localtime_r(&t, &mut tm)
        }
    };
    ensure!(!result.is_null(), "invalid calendar time");
    for (i, v) in [
        tm.tm_sec,
        tm.tm_min,
        tm.tm_hour,
        tm.tm_mday,
        tm.tm_mon,
        tm.tm_year,
        tm.tm_wday,
        tm.tm_yday,
        tm.tm_isdst,
    ]
    .iter()
    .enumerate()
    {
        m.store(p + i as u64 * 4, *v as u32)?;
    }
    m.put64(p + 40, tm.tm_gmtoff as u64)?;
    Ok(())
}
fn receive(c: &mut Caller<'_, Host>, a: &[i64]) -> Result<f64> {
    const PROXY: [&str; 38] = [
        "proc_exit",
        "exit",
        "__pthread_create_js",
        "__syscall_accept4",
        "__syscall_bind",
        "__syscall_connect",
        "__syscall_fcntl64",
        "__syscall_fstat64",
        "__syscall_ftruncate64",
        "__syscall_getcwd",
        "__syscall_getdents64",
        "__syscall_getsockname",
        "__syscall_getsockopt",
        "__syscall_ioctl",
        "__syscall_listen",
        "__syscall_lstat64",
        "__syscall_mkdirat",
        "__syscall_newfstatat",
        "__syscall_openat",
        "__syscall_poll",
        "__syscall_recvfrom",
        "__syscall_renameat",
        "__syscall_rmdir",
        "__syscall_sendto",
        "__syscall_setsockopt",
        "__syscall_shutdown",
        "__syscall_socket",
        "__syscall_stat64",
        "__syscall_statfs64",
        "__syscall_unlinkat",
        "environ_get",
        "environ_sizes_get",
        "fd_close",
        "fd_pread",
        "fd_pwrite",
        "fd_read",
        "fd_seek",
        "fd_write",
    ];
    let m = c.data().runtime.memory.clone();
    let mut p = a[4] as u64;
    let end = p + a[3] as u64;
    let mut values = Vec::new();
    while p < end {
        let tag = m.u64(p)?;
        let bits = m.u64(p + 8)?;
        values.push(if tag != 0 {
            Val::I64(bits as i64)
        } else {
            Val::F64(bits)
        });
        p += 16;
    }
    let result = if a[1] != 0 {
        let v = values
            .iter()
            .map(integer)
            .map(|v| v as u64)
            .collect::<Vec<_>>();
        asm(c, a[1] as u64, &v)? as f64
    } else {
        let name = *PROXY
            .get(a[0] as usize)
            .context("invalid proxied function index")?;
        // Number arguments in the JS proxy are doubles; bigint arguments stay integers.
        dispatch(c, name, &values)?
    };
    if a[5] != 0 {
        eh::call(
            c,
            "_emscripten_run_js_on_main_thread_done",
            &[Val::I64(a[5]), Val::I64(a[6]), Val::F64(result.to_bits())],
        )?;
    }
    Ok(result)
}

fn tzset(m: &crate::memory::Memory, a: &[i64]) -> Result<()> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs() as libc::time_t;
    let mut current: libc::tm = unsafe { std::mem::zeroed() };
    ensure!(
        !unsafe { libc::localtime_r(&now, &mut current) }.is_null(),
        "local time unavailable"
    );
    let offset = |month: i32| -> i64 {
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = current.tm_year;
        tm.tm_mon = month;
        tm.tm_mday = 1;
        tm.tm_isdst = -1;
        unsafe { libc::mktime(&mut tm) };
        -tm.tm_gmtoff as i64
    };
    let (winter, summer) = (offset(0), offset(6));
    let std = winter.max(summer);
    let dst = winter.min(summer);
    m.put64(a[0] as u64, std as u64)?;
    m.store(a[1] as u64, u32::from(winter != summer))?;
    let zone = |offset: i64| {
        format!(
            "UTC{}{:02}{:02}\0",
            if offset >= 0 { "-" } else { "+" },
            offset.abs() / 3600,
            (offset.abs() % 3600) / 60
        )
    };
    m.write(a[2] as u64, zone(std).as_bytes())?;
    m.write(a[3] as u64, zone(dst).as_bytes())?;
    Ok(())
}
