//! Port of site/wgpu_worker.js: a single owner executes the D3D command ring.
//! Producers never touch GPU objects; completion words use full memory64 addresses.
pub mod bc_decode;
pub mod formats;
pub mod pipeline;
mod presentation;
mod protocol;
pub mod proxies;
pub mod resources;
pub mod shaders;
pub mod state;
use crate::engine::Runtime;
use anyhow::{Result, ensure};
use pipeline::DrawEngine;
use presentation::Presentation;
use resources::Resources;
use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
static SUSPENDED: AtomicBool = AtomicBool::new(false);
static SURFACE: Mutex<Option<SurfaceRequest>> = Mutex::new(None);
static SURFACE_VERSION: AtomicU64 = AtomicU64::new(0);
#[derive(Clone)]
enum SurfaceRequest {
    #[cfg(feature = "window")]
    Window(Arc<winit::window::Window>),
    Native {
        handle: usize,
        width: u32,
        height: u32,
    },
}
/// One wgpu instance for the process: the window's surface is made with it on the main thread, the device on the GPU thread.
pub(crate) fn instance() -> &'static wgpu::Instance {
    static INSTANCE: std::sync::OnceLock<wgpu::Instance> = std::sync::OnceLock::new();
    INSTANCE.get_or_init(|| {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: if cfg!(any(target_os = "macos", target_os = "ios")) {
                wgpu::Backends::METAL
            } else {
                wgpu::Backends::VULKAN
            },
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        })
    })
}
/// The surface of the window given to set_window, until the GPU thread takes it.
#[cfg(feature = "window")]
pub(crate) static WINDOW_SURFACE: Mutex<Option<wgpu::Surface<'static>>> = Mutex::new(None);
/// Call on the thread that created the window (the main thread on Apple platforms): AppKit gives out the view, and
/// lets a Metal layer be attached to it, on that thread only.
#[cfg(feature = "window")]
pub fn set_window(window: Arc<winit::window::Window>) -> Result<()> {
    *WINDOW_SURFACE.lock().unwrap() = Some(instance().create_surface(window.clone())?);
    *SURFACE.lock().unwrap() = Some(SurfaceRequest::Window(window));
    SURFACE_VERSION.fetch_add(1, Ordering::Release);
    Ok(())
}
/// The caller owns the native surface and keeps it alive until the runtime stops.
/// # Safety
/// handle must be a live CAMetalLayer (Apple) or ANativeWindow (Android).
pub unsafe fn attach_surface(handle: *mut std::ffi::c_void, width: u32, height: u32) -> Result<()> {
    ensure!(
        !handle.is_null() && width > 0 && height > 0,
        "invalid native surface"
    );
    ensure!(
        cfg!(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "android"
        )),
        "unsupported native surface platform"
    );
    *SURFACE.lock().unwrap() = Some(SurfaceRequest::Native {
        handle: handle as usize,
        width,
        height,
    });
    SURFACE_VERSION.fetch_add(1, Ordering::Release);
    Ok(())
}
pub fn set_suspended(value: bool) {
    SUSPENDED.store(value, Ordering::Release);
}
pub fn surface_size() -> Option<(u32, u32)> {
    match SURFACE.lock().unwrap().as_ref() {
        #[cfg(feature = "window")]
        Some(SurfaceRequest::Window(w)) => {
            let s = w.inner_size();
            Some((s.width.max(1), s.height.max(1)))
        }
        Some(SurfaceRequest::Native { width, height, .. }) => Some((*width, *height)),
        None => None,
    }
}
pub fn is_suspended() -> bool {
    SUSPENDED.load(Ordering::Acquire)
}
pub fn detach_surface() {
    *SURFACE.lock().unwrap() = None;
    SURFACE_VERSION.fetch_add(1, Ordering::Release);
}
pub fn start(r: &Arc<Runtime>, ring: u64, size: u32) -> Result<()> {
    let mut handles = r.handles.lock().unwrap();
    ensure!(!r.stop.load(Ordering::Acquire), "runtime stopping");
    if r.gpu_started.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let rt = r.clone();
    let h = std::thread::Builder::new()
        .name("pg-gpu".into())
        .spawn(move || {
            if let Err(e) = run(&rt, ring, size) {
                let _ = rt.memory.store(ring + 8, 2);
                let _ = rt.memory.notify(ring + 8);
                rt.crash(&e);
            }
        })?;
    handles.push(h);
    Ok(())
}
fn run(rt: &Arc<Runtime>, ring: u64, size: u32) -> Result<()> {
    rt.memory.ptr(ring, size as usize)?;
    let initialized = (|| -> Result<_> {
        let instance = instance().clone();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))?;
        let wanted = wgpu::Features::TEXTURE_COMPRESSION_BC
            | wgpu::Features::DEPTH32FLOAT_STENCIL8
            | wgpu::Features::FLOAT32_FILTERABLE
            | wgpu::Features::INDIRECT_FIRST_INSTANCE
            | wgpu::Features::BGRA8UNORM_STORAGE
            | wgpu::Features::DEPTH_CLIP_CONTROL
            | wgpu::Features::DUAL_SOURCE_BLENDING
            | wgpu::Features::CLIP_DISTANCES
            // as site/wgpu_worker.js initDevice: the HDR targets are rg11b10ufloat render targets
            | wgpu::Features::RG11B10UFLOAT_RENDERABLE
            | wgpu::Features::TEXTURE_COMPRESSION_BC_SLICED_3D;
        let features = adapter.features() & wanted;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("pg-runtime"),
                required_features: features,
                required_limits: adapter.limits(),
                ..Default::default()
            }))?;
        Ok((instance, adapter, device, queue, features))
    })();
    let (instance, adapter, device, queue, features) = match initialized {
        Ok(gpu) => gpu,
        Err(error) => {
            let message = format!("{error:#}");
            rt.status.lock().unwrap().gpu_error = message.clone();
            crate::emit(&format!(
                "[gpu] initialization failed: {message}; draining commands in failed-device state"
            ));
            rt.memory.store(ring + 8, 2)?;
            rt.memory.notify(ring + 8)?;
            let mut first = true;
            while !rt.stop.load(Ordering::Acquire) {
                let head = rt.memory.load(ring)?;
                if head != rt.memory.load(ring + 4)? {
                    if first {
                        let ms = rt.started.elapsed().as_millis() as u64;
                        rt.status.lock().unwrap().first_gpu_ms = Some(ms);
                        crate::emit(&format!("[gpu] FIRST COMMAND at {ms} ms (device failed)"));
                        first = false;
                    }
                    rt.memory.store(ring + 4, head)?;
                    rt.memory.notify(ring + 4)?;
                }
                rt.memory
                    .0
                    .atomic_wait32(ring, head, Some(Duration::from_millis(10)))?;
            }
            return Ok(());
        }
    };
    let errors = Arc::new(AtomicU64::new(0));
    let error_copy = errors.clone();
    let mem = rt.memory.clone();
    let distinct = Mutex::new(HashSet::new());
    device.on_uncaptured_error(Arc::new(move |e| {
        error_copy.fetch_add(1, Ordering::Relaxed);
        if let Ok(w) = mem.word(ring + 16) {
            w.fetch_add(1, Ordering::Relaxed);
        }
        let message = e.to_string();
        if distinct.lock().unwrap().insert(message.clone()) {
            crate::emit(&format!("[gpu] validation: {message}"));
        }
    }));
    let bc_decode = !features.contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
        || std::env::var("PG_BCDECODE").is_ok_and(|v| v == "1");
    crate::emit(&format!(
        "[gpu] adapter {:?}; BC CPU decode {bc_decode}; features {features:?}",
        adapter.get_info()
    ));
    let mut resources = Resources::new(&device, &queue, bc_decode);
    let mut draws = DrawEngine::new(&device, &queue, &rt.config)?;
    let mut presentation = Presentation::new(instance, adapter);
    let mut encoder = None;
    let m = &rt.memory;
    let mut tail = 64;
    let mut executed = 0u32;
    m.ptr(ring, size as usize)?;
    m.store(ring + 4, tail)?;
    m.store(ring + 8, 1)?;
    m.notify(ring + 8)?;
    let mut first = true;
    let mut frames = 0u64;
    let mut frame_draws = 0;
    let mut last_draws = 0;
    let mut stats_t = Instant::now();
    let mut stats_frames = 0;
    let mut stats_draws = 0;
    let mut shot_t = Instant::now() - Duration::from_secs(10);
    let shot_dir = std::env::var_os("PG_SHOT_DIR").map(std::path::PathBuf::from);
    while !rt.stop.load(Ordering::Acquire) {
        let head = m.load(ring)?;
        if head == tail {
            // nothing more is coming for now: an engine thread may be waiting for a query result
            if resources::has_pending_queries() {
                draws.end_pass(&queue);
                presentation::flush(&queue, &mut encoder);
            }
            device.poll(wgpu::PollType::Poll)?;
            m.store(ring + 20, 1)?;
            if m.load(ring)? == tail {
                m.0.atomic_wait32(ring, head, Some(Duration::from_millis(10)))?;
            }
            m.store(ring + 20, 0)?;
            continue;
        }
        if first {
            let ms = rt.started.elapsed().as_millis() as u64;
            rt.status.lock().unwrap().first_gpu_ms = Some(ms);
            crate::emit(&format!("[gpu] FIRST COMMAND at {ms} ms"));
            first = false;
        }
        let (op, p, next) = protocol::read_command(m, ring, size, tail)?;
        if op == 1 {
            tail = 64;
            continue;
        }
        // Only draws and commands that record nothing (state, object descriptions, the start of a query) leave the render
        // pass open. Everything else uses the encoder or the queue: uploads in particular must not land in a
        // submission that still holds earlier draws reading the old contents.
        resources::CURRENT_OP.with(|o| o.set(op));
        let keeps_pass = match op {
            0 | 2 | 14..=33 | 45 | 46 => true,
            // An upload interrupts only when a recorded draw uses that object (resources::is_used): the constant
            // buffers the game rewrites before almost every draw never do (they are copied into the uniform ring).
            12 | 13 => !resources::is_used(p[0]),
            47 => true,
            _ => false,
        };
        if !keeps_pass {
            draws.end_pass(&queue);
        }
        match op {
            0 | 2 => {}
            5 => {
                presentation::clear_rt(&resources, &device, &mut encoder, &p)?;
                if let Some(t) = resources.textures.get_mut(&p[0]) {
                    t.generation += 1;
                }
            }
            6 => {
                presentation::clear_ds(&resources, &device, &mut encoder, &p)?;
                if let Some(t) = resources.textures.get_mut(&p[0]) {
                    t.generation += 1;
                }
            }
            7 => {
                if !SUSPENDED.load(Ordering::Acquire) {
                    presentation.present(p[0], &resources, &device, &queue, &mut encoder)?;
                }
                presentation::flush(&queue, &mut encoder);
                draws.present();
                if SUSPENDED.load(Ordering::Acquire) {
                    rt.status.lock().unwrap().fps = 0.;
                    last_draws = draws.draws;
                    stats_t = Instant::now();
                    stats_frames = frames;
                    stats_draws = draws.draws;
                } else {
                    frames += 1;
                    frame_draws = draws.draws - last_draws;
                    last_draws = draws.draws;
                    if frames == 1 {
                        stats_t = Instant::now();
                        stats_frames = frames;
                        stats_draws = draws.draws;
                        let ms = rt.started.elapsed().as_millis() as u64;
                        rt.status.lock().unwrap().first_present_ms = Some(ms);
                        crate::emit(&format!(
                            "[gpu] FIRST PRESENT at {ms} ms; {frame_draws} draws"
                        ));
                    }
                    if !SUSPENDED.load(Ordering::Acquire)
                        && let Some(dir) = &shot_dir
                        && (frames == 1 || shot_t.elapsed() >= Duration::from_secs(5))
                    {
                        std::fs::create_dir_all(dir)?;
                        presentation::screenshot(
                            p[0],
                            &dir.join(format!("frame-{frames:06}.png")),
                            &resources,
                            &device,
                            &queue,
                            &mut encoder,
                        )?;
                        shot_t = Instant::now();
                    }
                    let secs = stats_t.elapsed().as_secs_f64();
                    if secs >= 3. {
                        let n = frames - stats_frames;
                        let fps = n as f64 / secs;
                        let d = (draws.draws - stats_draws) as f64 / n.max(1) as f64;
                        let validation = errors.load(Ordering::Relaxed);
                        let mut status = rt.status.lock().unwrap();
                        status.fps = fps;
                        status.draws_per_frame = d;
                        status.validation_errors = validation;
                        let (submits, passes) = resources::take_stats();
                        crate::emit(&format!(
                            "[gpu] fps {fps:.1}, {d:.0} draws/frame, {:.0} passes/frame, submits by opcode [{submits}] over {n} frames; frames {frames}, skipped {}; validation errors {validation}; footprint {} MB; heap {} MB",
                            passes as f64 / n.max(1) as f64,
                            draws.skipped,
                            crate::footprint_mb(),
                            m.0.data_size() / 1048576
                        ));
                        stats_t = Instant::now();
                        stats_frames = frames;
                        stats_draws = draws.draws;
                    }
                }
            }
            8 => {
                presentation::flush(&queue, &mut encoder);
                device.poll(wgpu::PollType::wait_indefinitely())?;
                let addr = p[0] as u64 | ((p[1] as u64) << 32);
                m.store(addr, p[2])?;
                m.notify(addr)?;
            }
            9 => {
                let bytes = protocol::payload_bytes(&p[2..]);
                let name = String::from_utf8_lossy(&bytes[..p[1] as usize]);
                let dir = shot_dir.clone().unwrap_or_else(std::env::temp_dir);
                std::fs::create_dir_all(&dir)?;
                let file = std::path::Path::new(name.as_ref())
                    .file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new("screenshot.png"));
                presentation::screenshot(
                    p[0],
                    &dir.join(file),
                    &resources,
                    &device,
                    &queue,
                    &mut encoder,
                )?;
            }
            10 => {
                let bytes = protocol::payload_bytes(&p[1..]);
                crate::emit(&format!(
                    "[gpu] {}",
                    String::from_utf8_lossy(&bytes[..p[0] as usize])
                ));
            }
            _ => {
                if !draws.execute(op, &p, m, &mut resources, &device, &queue, &mut encoder)?
                    && !resources.execute(op, &p, m, &device, &queue, &mut encoder)?
                {
                    anyhow::bail!("GPU opcode {op} not implemented");
                }
            }
        }
        tail = next;
        executed = executed.wrapping_add(1);
        if executed % 128 == 0 || tail == head {
            m.store(ring + 4, tail)?;
            m.notify(ring + 4)?;
            m.word(ring + 12)?.fetch_add(executed, Ordering::Relaxed);
            executed = 0;
            device.poll(wgpu::PollType::Poll)?;
        }
    }
    draws.end_pass(&queue);
    presentation::flush(&queue, &mut encoder);
    device.poll(wgpu::PollType::wait_indefinitely())?;
    let validation = errors.load(Ordering::Relaxed);
    rt.status.lock().unwrap().validation_errors = validation;
    crate::emit(&format!(
        "[gpu] stopped: {frames} frames, last {frame_draws} draws/frame, {validation} validation errors"
    ));
    Ok(())
}
