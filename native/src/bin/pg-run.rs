use anyhow::{Context, Result};
use pg_runtime::engine::{DataConfig, RunConfig, Runtime};
use std::{path::PathBuf, time::Duration};
fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mirror = args
        .next()
        .context("usage: pg-run <mirror|http://server> [-- engine args]")?;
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
            let build = runtime_root.join(format!(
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
        jit: std::env::var("PG_JIT").unwrap_or("on".into()),
        allow_unknown_module: std::env::var("PG_ALLOW_UNKNOWN_WASM").is_ok_and(|v| v == "1"),
    };
    let r = Runtime::prepare(config)?;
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
