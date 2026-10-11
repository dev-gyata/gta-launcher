use anyhow::{Context, Result};
use pg_runtime::engine::{DataConfig, RunConfig, Runtime};
use std::{path::PathBuf, time::Duration};
fn main() -> Result<()> {
    let mut cli_args: Vec<String> = std::env::args().skip(1).collect();
    let windowed = std::env::var("PG_WINDOW").is_ok_and(|v| v == "1")
        || cli_args.iter().any(|v| v == "--window");
    cli_args.retain(|v| v != "--window");
    let mut args = cli_args.into_iter();
    let mirror = args
        .next()
        .context("usage: pg-run [--window] <mirror|http://server> [-- engine args]")?;
    let runtime_root = std::env::var_os("PG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/pg-runtime"));
    let source = PathBuf::from(&mirror);
    let http = mirror.starts_with("http://") || mirror.starts_with("https://");
    let build_dir = if http {
        if let Some(dir) = std::env::var_os("PG_BUILD_DIR") {
            PathBuf::from(dir)
        } else {
            use sha2::{Digest, Sha256};
            let build = std::env::temp_dir().join(format!(
                "http-build-{:x}",
                Sha256::digest(mirror.as_bytes())
            ));
            std::fs::create_dir_all(&build)?;
            if !build.join("game.wasm").exists() {
                pg_runtime::emit("[runtime] fetching unmodified game.wasm from HTTP mirror");
                let bytes = pg_runtime::io::http::get(&format!(
                    "{}/b/8b0b5899ed/game.wasm",
                    mirror.trim_end_matches('/')
                ))?;
                let temp = build.join("game.wasm.tmp");
                std::fs::write(&temp, bytes)?;
                std::fs::rename(temp, build.join("game.wasm"))?;
            }
            build
        }
    } else {
        source.join("b/8b0b5899ed")
    };
    let mut engine_args = [
        "-rootdir=/game/",
        "-wgpu",
        "-nodisplaycalibration",
        "-noSocialClub",
        "-pc:nosocialclub",
        "-nonetwork",
        "-output",
        "-width=1280",
        "-height=720",
        "-forceResolution",
        "-fastscriptcore",
        "-frameLimit=1",
        "-Script_all=warning",
        "-replay_all=warning",
    ]
    .map(str::to_owned)
    .to_vec();
    let low = std::env::var("PG_LOW").is_ok_and(|v| v == "1");
    if low {
        engine_args.extend(
            [
                "-textureQuality=0",
                "-pedVariety=0",
                "-vehicleVariety=0",
                "-shadowQuality=-1",
                "-reflectionQuality=0",
                "-particleQuality=0",
                "-grassQuality=0",
                "-cityDensity=0",
                "-lodScale=0",
                "-pedLodBias=0",
                "-vehicleLodBias=0",
                "-numCores=2",
            ]
            .map(str::to_owned),
        );
    }
    engine_args.extend(args.filter(|s| s != "--"));
    let config = RunConfig {
        build_dir,
        data: DataConfig {
            dir: if http {
                None
            } else {
                Some(source.join("data"))
            },
            url: if http { Some(mirror) } else { None },
        },
        cache_dir: runtime_root.join("cache"),
        support_dir: runtime_root.join("support"),
        args: engine_args,
        module_ints: Default::default(),
        heap_cap_gb: 16,
        http_cache_mb: match std::env::var("PG_HTTP_CACHE_MB") {
            Ok(value) => value.parse::<u64>()?,
            Err(std::env::VarError::NotPresent) => 48,
            Err(error) => return Err(error.into()),
        },
        jit: std::env::var("PG_JIT").unwrap_or("on".into()),
        gpu_diagnostics: std::env::var("PG_GPU_DIAGNOSTICS").is_ok_and(|v| v == "1"),
        allow_unknown_module: std::env::var("PG_ALLOW_UNKNOWN_WASM").is_ok_and(|v| v == "1"),
        start_mode: match std::env::var("PG_MODE").unwrap_or_default().as_str() {
            "" => 0,
            "story" => 1,
            "sandbox" => 2,
            "sandbox_env_test" => 3,
            other => anyhow::bail!(
                "unknown PG_MODE {other:?}; expected story, sandbox or sandbox_env_test"
            ),
        },
    };
    let r = Runtime::prepare(config)?;
    if windowed {
        return run_window(r);
    }
    r.launch()?;
    let limit = std::env::var("PG_RUN_SECONDS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok());
    let boot = std::time::Instant::now();

    loop {
        std::thread::sleep(Duration::from_millis(100));
        let status = r.status.lock().unwrap().clone();
        if status.state == "crashed" {
            let _ = r.stop();
            anyhow::bail!("{}", status.crash)
        }
        if status.state == "stopped" {
            break;
        }
        if limit.is_some_and(|n| boot.elapsed().as_secs() >= n) {
            if std::env::var("PG_PROFILE").is_ok() {
                println!(
                    "[profile] host calls: {}",
                    pg_runtime::host::profile_report()
                );
            }
            r.stop()?;
            break;
        }
    }
    Ok(())
}

fn run_window(runtime: std::sync::Arc<Runtime>) -> Result<()> {
    use std::sync::{Arc, atomic::Ordering};
    use winit::{
        application::ApplicationHandler,
        dpi::PhysicalSize,
        event::{DeviceEvent, ElementState, WindowEvent},
        event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
        keyboard::{KeyCode, PhysicalKey},
        window::{CursorGrabMode, Window, WindowId},
    };
    struct App {
        runtime: Arc<Runtime>,
        window: Option<Arc<Window>>,
        input: pg_runtime::input::WindowInput,
        boot: std::time::Instant,
        limit: Option<u64>,
        error: Option<anyhow::Error>,
        seen_block: u64,
    }
    impl App {
        fn fail(&mut self, event_loop: &ActiveEventLoop, error: anyhow::Error) {
            self.error = Some(error);
            event_loop.exit();
        }
        fn block(&self) -> u64 {
            self.runtime.input_block.load(Ordering::Acquire)
        }
    }
    impl ApplicationHandler for App {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.window.is_none() {
                let result = (|| -> Result<Arc<Window>> {
                    let window = Arc::new(
                        event_loop.create_window(
                            Window::default_attributes()
                                .with_title("Play GTA V — native")
                                .with_inner_size(PhysicalSize::new(1280, 720)),
                        )?,
                    );
                    pg_runtime::gpu::set_window(window.clone())?;
                    self.runtime.launch()?;
                    Ok(window)
                })();
                match result {
                    Ok(window) => self.window = Some(window),
                    Err(e) => self.fail(event_loop, e),
                }
            }
            pg_runtime::gpu::set_suspended(false);
        }
        fn suspended(&mut self, _: &ActiveEventLoop) {
            pg_runtime::gpu::set_suspended(true);
            let b = self.block();
            if b != 0 {
                let _ = self.input.focus(&self.runtime.memory, b, false);
            }
        }
        fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
            let b = self.block();
            let m = &self.runtime.memory;
            let result = (|| -> Result<()> {
                match event {
                    WindowEvent::CloseRequested => event_loop.exit(),
                    WindowEvent::Resized(size) if b != 0 => {
                        pg_runtime::input::resize(m, b, size.width.max(1), size.height.max(1))?
                    }
                    WindowEvent::Focused(focus) if b != 0 => {
                        self.input.focus(m, b, focus)?;
                        if !focus && let Some(w) = &self.window {
                            let _ = w.set_cursor_grab(CursorGrabMode::None);
                            w.set_cursor_visible(true);
                        }
                    }
                    WindowEvent::KeyboardInput { event, .. } if b != 0 => {
                        if event.physical_key == PhysicalKey::Code(KeyCode::Escape)
                            && event.state == ElementState::Pressed
                        {
                            self.input.set_locked(m, b, false)?;
                            if let Some(w) = &self.window {
                                let _ = w.set_cursor_grab(CursorGrabMode::None);
                                w.set_cursor_visible(true);
                            }
                        }
                        if let PhysicalKey::Code(code) = event.physical_key {
                            // winit names its key codes like the DOM's KeyboardEvent.code
                            let text = event.text.as_ref().and_then(|t| {
                                let mut units = t.encode_utf16();
                                units.next().filter(|_| units.next().is_none())
                            });
                            self.input.key(
                                m,
                                b,
                                &format!("{code:?}"),
                                event.state == ElementState::Pressed,
                                text,
                            )?;
                        }
                    }
                    WindowEvent::MouseInput { state, button, .. } if b != 0 => {
                        if state == ElementState::Pressed
                            && !self.input.locked()
                            && let Some(w) = &self.window
                        {
                            let locked = w
                                .set_cursor_grab(CursorGrabMode::Locked)
                                .or_else(|_| w.set_cursor_grab(CursorGrabMode::Confined))
                                .is_ok();
                            self.input.set_locked(m, b, locked)?;
                            w.set_cursor_visible(!locked);
                        }
                        let bit = match button {
                            winit::event::MouseButton::Left => 0,
                            winit::event::MouseButton::Right => 1,
                            winit::event::MouseButton::Middle => 2,
                            winit::event::MouseButton::Back => 3,
                            winit::event::MouseButton::Forward => 4,
                            winit::event::MouseButton::Other(n) => u32::from(n),
                        };
                        self.input
                            .button(m, b, bit, state == ElementState::Pressed)?;
                    }
                    WindowEvent::CursorMoved { position, .. } if b != 0 && !self.input.locked() => {
                        self.input.motion(m, b, position.x, position.y, false)?
                    }
                    WindowEvent::MouseWheel { delta, .. } if b != 0 => self.input.wheel(
                        m,
                        b,
                        match delta {
                            winit::event::MouseScrollDelta::LineDelta(_, y) => f64::from(y) / 3.0,
                            winit::event::MouseScrollDelta::PixelDelta(p) => p.y / 100.0,
                        },
                    )?,
                    _ => {}
                }
                Ok(())
            })();
            if let Err(e) = result {
                self.fail(event_loop, e);
            }
        }
        fn device_event(
            &mut self,
            event_loop: &ActiveEventLoop,
            _: winit::event::DeviceId,
            event: DeviceEvent,
        ) {
            let b = self.block();
            if b != 0
                && self.input.locked()
                && let DeviceEvent::MouseMotion { delta } = event
                && let Err(error) =
                    self.input
                        .motion(&self.runtime.memory, b, delta.0, delta.1, true)
            {
                self.fail(event_loop, error);
            }
        }
        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            let block = self.block();
            if block != 0 && block != self.seen_block {
                self.seen_block = block;
                if let Some(window) = &self.window {
                    let size = window.inner_size();
                    let result = pg_runtime::input::resize(
                        &self.runtime.memory,
                        block,
                        size.width.max(1),
                        size.height.max(1),
                    )
                    .and_then(|()| {
                        self.input
                            .focus(&self.runtime.memory, block, window.has_focus())
                    });
                    if let Err(error) = result {
                        self.fail(event_loop, error);
                    }
                }
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                std::time::Instant::now() + Duration::from_millis(100),
            ));
            let status = self.runtime.status.lock().unwrap().clone();
            if status.state == "crashed" {
                self.fail(event_loop, anyhow::anyhow!("{}", status.crash));
            } else if status.state == "stopped"
                || self
                    .limit
                    .is_some_and(|n| self.boot.elapsed().as_secs() >= n)
            {
                event_loop.exit();
            }
        }
    }
    let event_loop = EventLoop::new()?;
    let mut app = App {
        runtime: runtime.clone(),
        window: None,
        input: Default::default(),
        boot: std::time::Instant::now(),
        limit: std::env::var("PG_RUN_SECONDS")
            .ok()
            .and_then(|v| v.parse().ok()),
        error: None,
        seen_block: 0,
    };
    let result = event_loop.run_app(&mut app);
    runtime.stop()?;
    result?;
    if let Some(error) = app.error {
        return Err(error);
    }
    Ok(())
}
