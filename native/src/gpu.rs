//! Port of site/wgpu_worker.js: a single owner executes the D3D command ring.
//! Producers never touch GPU objects; completion words use full memory64 addresses.
pub mod bc_decode;
mod conversion;
pub mod diagnostics;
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
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
// Mirrors the recognized browser worker's world-scene heuristic: loading
// screens draw around ten times; a world frame exceeds 300 draws. Native
// pipelines compile synchronously, so there is no asynchronous warm-up timer.
// This classifies scene readiness, not visual correctness or playable gameplay.
fn classify_world_ready(
    was_ready: bool,
    trusted_engine: bool,
    draws: u64,
    presented: bool,
) -> bool {
    trusted_engine && (was_ready || (presented && draws > 300))
}

static SUSPENDED: AtomicBool = AtomicBool::new(false);
static SURFACE_VERSION: AtomicU64 = AtomicU64::new(0);
static SURFACE_CONTROL: SurfaceControl = SurfaceControl::new();

#[derive(Default)]
struct SurfaceState {
    request: Option<SurfaceRequest>,
    version: u64,
    acknowledged: u64,
    running: bool,
    wake: Option<(crate::memory::Memory, u64)>,
}
struct SurfaceControl {
    state: Mutex<SurfaceState>,
    changed: Condvar,
}
impl SurfaceControl {
    const fn new() -> Self {
        Self {
            state: Mutex::new(SurfaceState {
                request: None,
                version: 0,
                acknowledged: 0,
                running: false,
                wake: None,
            }),
            changed: Condvar::new(),
        }
    }
    fn begin(&self, wake: Option<(crate::memory::Memory, u64)>) -> Result<SurfaceWorker<'_>> {
        let mut state = self.state.lock().unwrap();
        ensure!(!state.running, "GPU surface owner already running");
        state.running = true;
        state.wake = wake;
        Ok(SurfaceWorker(self))
    }
    fn acknowledge(&self, version: u64) {
        let mut state = self.state.lock().unwrap();
        state.acknowledged = state.acknowledged.max(version);
        self.changed.notify_all();
    }
    fn wait(&self, version: u64) {
        let mut state = self.state.lock().unwrap();
        while state.running && state.acknowledged < version {
            state = self.changed.wait(state).unwrap();
        }
    }
}
// The worker closure owns this guard before initialization begins. Its drop runs
// after run() has destroyed Presentation, including on initialization errors.
struct SurfaceWorker<'a>(&'a SurfaceControl);
impl Drop for SurfaceWorker<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.running = false;
        state.wake = None;
        state.acknowledged = state.version;
        self.0.changed.notify_all();
    }
}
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
    let surface = instance().create_surface(window.clone())?;
    let mut state = SURFACE_CONTROL.state.lock().unwrap();
    *WINDOW_SURFACE.lock().unwrap() = Some(surface);
    state.request = Some(SurfaceRequest::Window(window));
    state.version += 1;
    SURFACE_VERSION.store(state.version, Ordering::Release);
    Ok(())
}
/// The caller owns the native surface and keeps it alive until detach_surface returns.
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
    let mut state = SURFACE_CONTROL.state.lock().unwrap();
    state.request = Some(SurfaceRequest::Native {
        handle: handle as usize,
        width,
        height,
    });
    state.version += 1;
    SURFACE_VERSION.store(state.version, Ordering::Release);
    Ok(())
}
pub fn set_suspended(value: bool) {
    SUSPENDED.store(value, Ordering::Release);
}
pub fn surface_size() -> Option<(u32, u32)> {
    match SURFACE_CONTROL.state.lock().unwrap().request.as_ref() {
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
    let (version, wake) = {
        let mut state = SURFACE_CONTROL.state.lock().unwrap();
        state.request = None;
        state.version += 1;
        SURFACE_VERSION.store(state.version, Ordering::Release);
        // A window surface not yet taken by Presentation also has to be dropped.
        #[cfg(feature = "window")]
        {
            *WINDOW_SURFACE.lock().unwrap() = None;
        }
        (state.version, state.wake.clone())
    };
    if let Some((memory, ring)) = wake {
        let _ = memory.notify(ring);
    }
    SURFACE_CONTROL.wait(version);
}
pub fn start(r: &Arc<Runtime>, ring: u64, size: u32) -> Result<()> {
    let mut handles = r.handles.lock().unwrap();
    ensure!(!r.stop.load(Ordering::Acquire), "runtime stopping");
    if r.gpu_started.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let owner = match SURFACE_CONTROL.begin(Some((r.memory.clone(), ring))) {
        Ok(owner) => owner,
        Err(error) => {
            r.gpu_started.store(false, Ordering::Release);
            return Err(error);
        }
    };
    let rt = r.clone();
    let h = std::thread::Builder::new()
        .name("pg-gpu".into())
        .spawn(move || {
            let _owner = owner;
            if let Err(e) = run(&rt, ring, size) {
                let _ = rt.memory.store(ring + 8, 2);
                let _ = rt.memory.notify(ring + 8);
                rt.crash(&e);
            }
        });
    let h = match h {
        Ok(handle) => handle,
        Err(error) => {
            r.gpu_started.store(false, Ordering::Release);
            return Err(error.into());
        }
    };
    handles.push(h);
    Ok(())
}
fn requested_features(supported: wgpu::Features) -> wgpu::Features {
    let wanted = wgpu::Features::TEXTURE_COMPRESSION_BC
        | wgpu::Features::DEPTH32FLOAT_STENCIL8
        | wgpu::Features::FLOAT32_FILTERABLE
        | wgpu::Features::INDIRECT_FIRST_INSTANCE
        | wgpu::Features::BGRA8UNORM_STORAGE
        | wgpu::Features::DEPTH_CLIP_CONTROL
        | wgpu::Features::DUAL_SOURCE_BLENDING
        | wgpu::Features::CLIP_DISTANCES
        | wgpu::Features::RG11B10UFLOAT_RENDERABLE
        // Native Metal supports packed/SNORM render targets even when the corresponding WebGPU feature is absent.
        | wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
        | wgpu::Features::TEXTURE_COMPRESSION_BC_SLICED_3D;
    supported & wanted
}

fn run(rt: &Arc<Runtime>, ring: u64, size: u32) -> Result<()> {
    rt.memory.ptr(ring, size as usize)?;
    let initialized = (|| -> Result<_> {
        let instance = instance().clone();
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))?;
        let features = requested_features(adapter.features());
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
                // There is no surface in failed-device mode, so detach is already safe.
                let version = SURFACE_CONTROL.state.lock().unwrap().version;
                SURFACE_CONTROL.acknowledge(version);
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
    let runtime_weak = Arc::downgrade(rt);
    let diagnostic_errors = rt.gpu_diagnostic_recorder.clone();
    device.on_uncaptured_error(Arc::new(move |e| {
        error_copy.fetch_add(1, Ordering::Relaxed);
        if let Ok(w) = mem.word(ring + 16) {
            w.fetch_add(1, Ordering::Relaxed);
        }
        let message = e.to_string();
        diagnostic_errors.record("uncaptured_gpu_error", Default::default());
        if let Some(runtime) = runtime_weak.upgrade() {
            diagnostics::retain_first_error(
                &mut runtime.status.lock().unwrap().gpu_error,
                &message,
            );
        }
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
    resources.set_diagnostics(rt.gpu_diagnostic_recorder.clone(), rt.trusted_engine);
    let downlevel = adapter.get_downlevel_capabilities();
    resources.indirect_execution = downlevel
        .flags
        .contains(wgpu::DownlevelFlags::INDIRECT_EXECUTION);
    resources.base_vertex_supported = downlevel.flags.contains(wgpu::DownlevelFlags::BASE_VERTEX);
    if !resources.indirect_execution || !resources.base_vertex_supported {
        crate::emit(&format!(
            "[gpu] draw capability fallback: indirect={} base_vertex={}",
            resources.indirect_execution, resources.base_vertex_supported
        ));
    }
    let mut draws = DrawEngine::new(&device, &queue, &rt.config)?;
    let mut presentation = Presentation::new(instance, adapter, device.clone());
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
    let mut memory_stats_t = Instant::now() - Duration::from_secs(3);
    let mut diagnostic_suspended = SUSPENDED.load(Ordering::Acquire);
    let mut stats_frames = 0;
    let mut stats_draws = 0;
    let mut shot_t = Instant::now() - Duration::from_secs(10);
    let shot_dir = std::env::var_os("PG_SHOT_DIR").map(std::path::PathBuf::from);
    while !rt.stop.load(Ordering::Acquire) {
        if memory_stats_t.elapsed() >= Duration::from_secs(3) {
            let (textures, buffers) = resources.memory_bytes();
            let scratch = resources.conversion_scratch_peak_bytes();
            let mut status = rt.status.lock().unwrap();
            status.estimated_gpu_texture_bytes = textures;
            status.estimated_gpu_buffer_bytes = buffers;
            status.peak_texture_conversion_scratch_bytes = scratch;
            memory_stats_t = Instant::now();
        }
        let suspended_now = SUSPENDED.load(Ordering::Acquire);
        if diagnostic_suspended != suspended_now {
            diagnostic_suspended = suspended_now;
            rt.gpu_diagnostic_recorder.record(
                if suspended_now {
                    "suspended"
                } else {
                    "resumed"
                },
                Default::default(),
            );
        }
        // Surface lifecycle is independent of PRESENT commands and suspension.
        presentation.synchronize()?;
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
                let presented = !SUSPENDED.load(Ordering::Acquire)
                    && presentation.present(p[0], &resources, &device, &queue, &mut encoder)?;
                if presented {
                    let current_frame_draws = draws.draws - last_draws;
                    let mut status = rt.status.lock().unwrap();
                    status.presented_frames += 1;
                    if let Some(texture) = resources.textures.get(&p[0]) {
                        status.render_width = texture.width;
                        status.render_height = texture.height;
                    }
                    let world_ready = classify_world_ready(
                        status.world_ready,
                        rt.trusted_engine,
                        current_frame_draws,
                        presented,
                    );
                    if world_ready && !status.world_ready {
                        crate::emit(&format!(
                            "[gpu] world-scene readiness heuristic: {current_frame_draws} draws in a presented frame"
                        ));
                    }
                    status.world_ready = world_ready;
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

#[cfg(test)]
mod surface_tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn world_readiness_requires_trusted_scene_and_successful_present_and_latches() {
        assert!(!classify_world_ready(false, true, 10, true));
        assert!(!classify_world_ready(false, true, 300, true));
        assert!(!classify_world_ready(false, true, 301, false));
        assert!(!classify_world_ready(false, false, 800, true));
        assert!(classify_world_ready(false, true, 301, true));
        // A loading/menu frame or a suspended/occluded surface after the first
        // world frame must not restore launcher chrome.
        assert!(classify_world_ready(true, true, 10, true));
        assert!(classify_world_ready(true, true, 0, false));
        assert!(!classify_world_ready(true, false, 800, true));
    }

    #[test]
    fn detach_without_gpu_or_after_shutdown_does_not_wait() {
        let control = SurfaceControl::new();
        control.wait(1);
        let owner = control.begin(None).unwrap();
        control.state.lock().unwrap().version = 2;
        drop(owner);
        control.wait(3);
        assert_eq!(control.state.lock().unwrap().acknowledged, 2);
    }

    #[test]
    fn old_surface_acknowledgement_cannot_release_a_new_detach() {
        let control = Arc::new(SurfaceControl::new());
        let _owner = control.begin(None).unwrap();
        let waiter = control.clone();
        let (done, completed) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            waiter.wait(2);
            done.send(()).unwrap();
        });
        control.acknowledge(1);
        assert!(completed.recv_timeout(Duration::from_millis(30)).is_err());
        control.acknowledge(2);
        completed.recv_timeout(Duration::from_secs(1)).unwrap();
        thread.join().unwrap();
    }

    #[test]
    fn shutdown_unblocks_detach_only_after_owned_resources_are_destroyed() {
        struct Resource(Arc<AtomicBool>);
        impl Drop for Resource {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let control = Arc::new(SurfaceControl::new());
        let destroyed = Arc::new(AtomicBool::new(false));
        let (ready, started) = mpsc::channel();
        let (exit, exiting) = mpsc::channel();
        let worker_control = control.clone();
        let worker_resource = destroyed.clone();
        let worker = std::thread::spawn(move || {
            let _owner = worker_control.begin(None).unwrap();
            let _resource = Resource(worker_resource);
            ready.send(()).unwrap();
            exiting.recv().unwrap();
        });
        started.recv_timeout(Duration::from_secs(1)).unwrap();
        let waiter_control = control.clone();
        let waiter_resource = destroyed.clone();
        let (done, completed) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            waiter_control.wait(1);
            done.send(waiter_resource.load(Ordering::Acquire)).unwrap();
        });
        assert!(completed.recv_timeout(Duration::from_millis(30)).is_err());
        exit.send(()).unwrap();
        assert!(completed.recv_timeout(Duration::from_secs(1)).unwrap());
        waiter.join().unwrap();
        worker.join().unwrap();
    }
}

#[cfg(all(test, target_os = "macos"))]
mod format_capability_tests {
    use super::*;

    #[test]
    fn metal_native_formats_render_without_webgpu_rg11_feature() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let features =
            requested_features(adapter.features() - wgpu::Features::RG11B10UFLOAT_RENDERABLE);
        let (device, _) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: features,
            ..Default::default()
        }))
        .unwrap();
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        for format in [
            wgpu::TextureFormat::Rg11b10Ufloat,
            wgpu::TextureFormat::Rgba8Snorm,
        ] {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("game packed render target"),
                size: wgpu::Extent3d {
                    width: 16,
                    height: 16,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            texture.create_view(&Default::default());
        }
        let error = pollster::block_on(scope.pop());
        assert!(
            error.is_none(),
            "packed native render targets failed validation: {error:?}"
        );
    }
}
