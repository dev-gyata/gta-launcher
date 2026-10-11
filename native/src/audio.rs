//! Runtime-owned output for the engine's 48 kHz interleaved stereo ring.
//!
//! Only the control/worker threads lock or allocate. The device callback owns a
//! validated ring and keeps its SharedMemory alive until the stream is dropped.
use crate::memory::Memory;
use anyhow::{Result, ensure};
use serde::Serialize;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    mpsc,
};
use std::thread::JoinHandle;

const SOURCE_RATE: u32 = 48_000;
const MAX_CAPACITY: u32 = 1 << 20;

#[derive(Clone)]
struct Ring {
    // Wasmtime shared heaps have stable base addresses even when growing.
    memory: Memory,
    pointer: usize,
    capacity: u32,
    // Snapshot taken when publication is serialized with suspension changes.
    publication_epoch: u64,
}
impl Ring {
    fn new(memory: Memory, base: u64, capacity: u32) -> Result<Self> {
        ensure!(base.is_multiple_of(4), "unaligned audio ring");
        ensure!(
            capacity >= 2 && capacity.is_power_of_two() && capacity <= MAX_CAPACITY,
            "invalid audio capacity"
        );
        let pointer = memory.ptr(base, 64 + capacity as usize * 8)? as usize;
        ensure!(
            memory.load(base + 8)? == capacity,
            "audio capacity differs from header"
        );
        Ok(Self {
            memory,
            pointer,
            capacity,
            publication_epoch: 0,
        })
    }
    fn word(&self, offset: usize) -> &AtomicU32 {
        // Range and alignment were validated at publication; `memory` pins the
        // stable allocation. Sample slots are read only after acquiring write.
        let _keep_alive = &self.memory;
        unsafe { &*((self.pointer + offset) as *const AtomicU32) }
    }
    fn frame(&self) -> Option<[f32; 2]> {
        let read = self.word(4).load(Ordering::Relaxed);
        let write = self.word(0).load(Ordering::Acquire);
        let available = write.wrapping_sub(read);
        if available > self.capacity {
            // A corrupt/overrun producer must never make us walk beyond the ring.
            self.word(4).store(write, Ordering::Release);
            return None;
        }
        if available == 0 {
            return None;
        }
        let at = 64 + (read & (self.capacity - 1)) as usize * 8;
        let sample = [
            f32::from_bits(self.word(at).load(Ordering::Relaxed)),
            f32::from_bits(self.word(at + 4).load(Ordering::Relaxed)),
        ];
        self.word(4).store(read.wrapping_add(1), Ordering::Release);
        Some(sample.map(|v| {
            if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        }))
    }
    fn discard(&self) {
        let write = self.word(0).load(Ordering::Acquire);
        self.word(4).store(write, Ordering::Release);
    }
    fn heartbeat(&self) {
        self.word(12).fetch_add(1, Ordering::Relaxed);
    }
    fn peak(&self, peak: f32) {
        self.word(16)
            .fetch_max((peak * 1_000_000.0) as u32, Ordering::Relaxed);
    }
}

/// Fixed-storage sample-and-hold resampler. It avoids lookahead latency and does
/// not consume a frame until an output frame needs it. Native 48 kHz is preferred.
struct Converter {
    ring: Ring,
    phase: f64,
    ratio: f64,
    held: [f32; 2],
}
impl Converter {
    fn new(ring: Ring, rate: u32) -> Self {
        Self {
            ring,
            phase: 1.0,
            ratio: SOURCE_RATE as f64 / rate.max(1) as f64,
            held: [0.0; 2],
        }
    }
    fn for_callback(ring: Ring, rate: u32) -> (Self, u64) {
        // Device enumeration and construction can finish after resume. Retain
        // publication's epoch so the first callback observes that transition.
        let epoch = ring.publication_epoch;
        (Self::new(ring, rate), epoch)
    }
    fn fill_controlled<T: OutputSample>(
        &mut self,
        output: &mut [T],
        channels: usize,
        shared: &Shared,
        epoch: &mut u64,
    ) {
        let next_epoch = shared.epoch.load(Ordering::Acquire);
        if next_epoch != *epoch {
            self.ring.discard();
            self.reset();
            *epoch = next_epoch;
        }
        let underruns = self.fill(
            output,
            channels,
            shared.suspended.load(Ordering::Acquire) || shared.stopped.load(Ordering::Acquire),
        );
        shared.callbacks.fetch_add(1, Ordering::Relaxed);
        shared.underruns.fetch_add(underruns, Ordering::Relaxed);
    }
    fn reset(&mut self) {
        self.phase = 1.0;
        self.held = [0.0; 2];
    }
    fn fill<T: OutputSample>(&mut self, output: &mut [T], channels: usize, suspended: bool) -> u64 {
        self.ring.heartbeat();
        if suspended || channels == 0 {
            self.ring.discard();
            self.reset();
            output.fill(T::from_float(0.0));
            return 0;
        }
        let mut peak = 0.0f32;
        let mut underruns = 0;
        for frame in output.chunks_mut(channels) {
            let mut missing = false;
            while self.phase >= 1.0 {
                self.phase -= 1.0;
                match self.ring.frame() {
                    Some(sample) => self.held = sample,
                    None => {
                        self.held = [0.0; 2];
                        missing = true;
                        break;
                    }
                }
            }
            if missing {
                underruns += 1;
                self.phase = 0.0;
            }
            let [left, right] = self.held;
            peak = peak.max(left.abs()).max(right.abs());
            for (channel, sample) in frame.iter_mut().enumerate() {
                *sample = T::from_float(match (channels, channel) {
                    (1, _) => (left + right) * 0.5,
                    (_, 0) => left,
                    (_, 1) => right,
                    _ => 0.0,
                });
            }
            self.phase += self.ratio;
        }
        self.ring.peak(peak);
        underruns
    }
}
trait OutputSample: Copy {
    fn from_float(value: f32) -> Self;
}
impl OutputSample for f32 {
    fn from_float(value: f32) -> Self {
        value
    }
}
impl OutputSample for f64 {
    fn from_float(value: f32) -> Self {
        value as f64
    }
}
macro_rules! signed_sample {
    ($($ty:ty),*) => { $(impl OutputSample for $ty { fn from_float(value: f32) -> Self {
        if value <= -1.0 { <$ty>::MIN } else { (value as f64 * <$ty>::MAX as f64).round() as $ty }
    } })* };
}
macro_rules! unsigned_sample {
    ($($ty:ty),*) => { $(impl OutputSample for $ty { fn from_float(value: f32) -> Self {
        // Exact midpoint is digital silence for unsigned PCM.
        let midpoint = (<$ty>::MAX as u64 / 2 + 1) as f64;
        ((value as f64 * midpoint) + midpoint).round().clamp(0.0, <$ty>::MAX as f64) as $ty
    } })* };
}
signed_sample!(i8, i16, i32, i64);
unsigned_sample!(u8, u16, u32, u64);

#[derive(Default)]
struct Shared {
    suspended: AtomicBool,
    epoch: AtomicU64,
    stopped: AtomicBool,
    running: AtomicBool,
    callbacks: AtomicU64,
    underruns: AtomicU64,
    device_errors: AtomicU64,
    reopen: AtomicBool,
    sample_rate: AtomicU32,
    channels: AtomicU32,
    error: Mutex<Option<String>>,
    ring: Mutex<Option<Ring>>,
}
#[derive(Debug, Serialize)]
pub struct AudioStatus {
    pub published: bool,
    pub running: bool,
    pub suspended: bool,
    pub stopped: bool,
    pub sample_rate: u32,
    pub channels: u32,
    pub callbacks: u64,
    pub underrun_frames: u64,
    pub device_errors: u64,
    pub heartbeat: u32,
    pub peak: u32,
    pub last_error: Option<String>,
}
enum Command {
    Publish(Ring),
    Reopen,
    Wake,
    Stop,
}
struct Worker {
    sender: mpsc::Sender<Command>,
    join: JoinHandle<()>,
}
#[derive(Default)]
pub struct Audio {
    shared: Arc<Shared>,
    worker: Mutex<Option<Worker>>,
}
impl Audio {
    pub fn publish(&self, memory: Memory, ring: u64, capacity: u32) -> Result<()> {
        let result = self.publish_validated(memory, ring, capacity);
        if let Err(error) = &result {
            *self.shared.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.to_string());
        }
        result
    }
    fn publish_validated(&self, memory: Memory, ring: u64, capacity: u32) -> Result<()> {
        let mut ring = Ring::new(memory, ring, capacity)?;
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        ring.publication_epoch = self.shared.epoch.load(Ordering::Acquire);
        ensure!(
            !self.shared.stopped.load(Ordering::Acquire),
            "audio stopped"
        );
        if worker.is_none() {
            let (sender, receiver) = mpsc::channel();
            let shared = self.shared.clone();
            let join = std::thread::Builder::new()
                .name("pg-audio".into())
                .spawn(move || run_worker(shared, receiver))?;
            *worker = Some(Worker { sender, join });
        }
        worker
            .as_ref()
            .unwrap()
            .sender
            .send(Command::Publish(ring.clone()))?;
        *self.shared.ring.lock().unwrap_or_else(|e| e.into_inner()) = Some(ring);
        Ok(())
    }
    pub fn set_suspended(&self, suspended: bool) {
        let worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        if self.shared.suspended.load(Ordering::Acquire) == suspended {
            return;
        }
        // Publish silence before pausing. On resume publish the epoch before
        // enabling playback, so callbacks discard old queued and cached audio.
        if suspended {
            self.shared.suspended.store(true, Ordering::Release);
        }
        self.shared.epoch.fetch_add(1, Ordering::AcqRel);
        if !suspended {
            self.shared.suspended.store(false, Ordering::Release);
        }
        if let Some(worker) = worker.as_ref() {
            let _ = worker.sender.send(Command::Wake);
        }
    }
    pub fn request_reopen(&self) {
        self.send(Command::Reopen);
    }
    fn send(&self, command: Command) {
        if let Some(worker) = self
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = worker.sender.send(command);
        }
    }
    pub fn stop(&self) {
        // Serialize publish and shutdown. Join ensures callbacks have released memory.
        let mut worker = self.worker.lock().unwrap_or_else(|e| e.into_inner());
        self.shared.stopped.store(true, Ordering::Release);
        if let Some(worker) = worker.take() {
            let _ = worker.sender.send(Command::Stop);
            let _ = worker.join.join();
        }
        self.shared.running.store(false, Ordering::Release);
        *self.shared.ring.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    pub fn status(&self) -> AudioStatus {
        let ring = self.shared.ring.lock().unwrap_or_else(|e| e.into_inner());
        AudioStatus {
            published: ring.is_some(),
            running: self.shared.running.load(Ordering::Acquire),
            suspended: self.shared.suspended.load(Ordering::Acquire),
            stopped: self.shared.stopped.load(Ordering::Acquire),
            sample_rate: self.shared.sample_rate.load(Ordering::Relaxed),
            channels: self.shared.channels.load(Ordering::Relaxed),
            callbacks: self.shared.callbacks.load(Ordering::Relaxed),
            underrun_frames: self.shared.underruns.load(Ordering::Relaxed),
            device_errors: self.shared.device_errors.load(Ordering::Relaxed),
            heartbeat: ring
                .as_ref()
                .map_or(0, |r| r.word(12).load(Ordering::Relaxed)),
            peak: ring
                .as_ref()
                .map_or(0, |r| r.word(16).load(Ordering::Relaxed)),
            last_error: self
                .shared
                .error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }
}
impl Drop for Audio {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
fn run_worker(shared: Arc<Shared>, receiver: mpsc::Receiver<Command>) {
    run_output_worker(shared, receiver, open_stream);
}

#[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
fn run_output_worker<S: cpal::traits::StreamTrait>(
    shared: Arc<Shared>,
    receiver: mpsc::Receiver<Command>,
    open: impl Fn(Ring, Arc<Shared>) -> Result<S>,
) {
    let mut ring: Option<Ring> = None;
    let mut stream: Option<S> = None;
    let mut paused = true;
    loop {
        let command = receiver.recv_timeout(std::time::Duration::from_millis(250));
        let mut reopen = shared.reopen.swap(false, Ordering::AcqRel);
        let mut discard_on_reopen = reopen;
        match command {
            Ok(Command::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Command::Publish(next)) => {
                ring = Some(next);
                reopen = true;
                discard_on_reopen = false;
            }
            Ok(Command::Reopen) => {
                reopen = true;
                discard_on_reopen = true;
            }
            Ok(Command::Wake) | Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if shared.stopped.load(Ordering::Acquire) {
            break;
        }
        if reopen {
            shared.running.store(false, Ordering::Release);
            // Dropping first guarantees only one consumer, including republishing
            // the same ring, and resets conversion state after device changes.
            if let Some(old) = stream.take() {
                let _ = old.pause();
                drop(old);
            }
            if let Some(ring) = &ring {
                if discard_on_reopen {
                    ring.discard();
                }
                // CPAL's iOS backend starts its AudioUnit during construction.
                // Establish a real paused state before publishing the stream;
                // otherwise opening while suspended leaves hardware running.
                match open(ring.clone(), shared.clone()).and_then(|next| {
                    next.pause()?;
                    Ok(next)
                }) {
                    Ok(next) => {
                        *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                        stream = Some(next);
                        paused = true;
                    }
                    Err(error) => {
                        *shared.error.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(error.to_string());
                        // Publish the diagnostic before the counter which observers poll.
                        shared.device_errors.fetch_add(1, Ordering::Release);
                    }
                }
            }
        }
        if let Some(stream) = &stream {
            let suspended = shared.suspended.load(Ordering::Acquire);
            if suspended != paused {
                let result = if suspended {
                    stream.pause().map_err(|e| e.to_string())
                } else {
                    stream.play().map_err(|e| e.to_string())
                };
                match result {
                    Ok(()) => {
                        paused = suspended;
                        shared.running.store(!paused, Ordering::Release);
                    }
                    Err(error) => {
                        *shared.error.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(error.to_string());
                        shared.device_errors.fetch_add(1, Ordering::Release);
                    }
                }
            }
        }
    }
    if let Some(stream) = stream {
        let _ = stream.pause();
        drop(stream);
    }
    shared.running.store(false, Ordering::Release);
}

#[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
fn open_stream(ring: Ring, shared: Arc<Shared>) -> Result<cpal::Stream> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| anyhow::anyhow!("no default audio output device"))?;
    let default = device.default_output_config()?;
    // Prefer the mixer rate when supported, otherwise convert to the device rate.
    let supported = device
        .supported_output_configs()?
        .filter(|c| {
            c.channels() > 0
                && c.min_sample_rate().0 <= SOURCE_RATE
                && c.max_sample_rate().0 >= SOURCE_RATE
        })
        .max_by_key(|c| {
            (
                c.channels() == 2,
                c.sample_format() == cpal::SampleFormat::F32,
                c.channels() == default.channels(),
            )
        });
    let selected = supported.map_or(default, |c| {
        c.with_sample_rate(cpal::SampleRate(SOURCE_RATE))
    });
    let config = selected.config();
    ensure!(
        config.channels > 0 && config.sample_rate.0 > 0,
        "invalid audio output configuration"
    );
    shared
        .sample_rate
        .store(config.sample_rate.0, Ordering::Relaxed);
    shared
        .channels
        .store(config.channels as u32, Ordering::Relaxed);
    macro_rules! build {
        ($ty:ty) => {
            build_stream::<$ty>(&device, &config, ring, shared)
        };
    }
    match selected.sample_format() {
        cpal::SampleFormat::F32 => build!(f32),
        cpal::SampleFormat::F64 => build!(f64),
        cpal::SampleFormat::I8 => build!(i8),
        cpal::SampleFormat::I16 => build!(i16),
        cpal::SampleFormat::I32 => build!(i32),
        cpal::SampleFormat::I64 => build!(i64),
        cpal::SampleFormat::U8 => build!(u8),
        cpal::SampleFormat::U16 => build!(u16),
        cpal::SampleFormat::U32 => build!(u32),
        cpal::SampleFormat::U64 => build!(u64),
        format => anyhow::bail!("unsupported audio sample format {format:?}"),
    }
}
#[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
fn build_stream<T: cpal::SizedSample + OutputSample>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    ring: Ring,
    shared: Arc<Shared>,
) -> Result<cpal::Stream> {
    use cpal::traits::DeviceTrait;
    let (mut converter, mut epoch) = Converter::for_callback(ring, config.sample_rate.0);
    let channels = config.channels as usize;
    let errors = shared.clone();
    let stream = device.build_output_stream(
        config,
        move |output: &mut [T], _| {
            converter.fill_controlled(output, channels, &shared, &mut epoch);
        },
        move |_error| {
            // Error callback is also realtime: diagnostics are atomics, worker reopens.
            errors.device_errors.fetch_add(1, Ordering::Relaxed);
            errors.running.store(false, Ordering::Release);
            errors.reopen.store(true, Ordering::Release);
        },
        None,
    )?;
    Ok(stream)
}

#[cfg(not(any(target_os = "macos", target_os = "android", target_os = "ios")))]
fn run_worker(shared: Arc<Shared>, receiver: mpsc::Receiver<Command>) {
    *shared.error.lock().unwrap_or_else(|e| e.into_inner()) =
        Some("native audio unsupported on this target".into());
    while let Ok(command) = receiver.recv() {
        if matches!(command, Command::Stop) {
            break;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    // CPAL's iOS backend starts hardware during construction. Use a backend double
    // because real device streams cannot exercise pause failures deterministically.
    #[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
    #[derive(Default)]
    struct StreamProbe {
        playing: AtomicBool,
        created: AtomicU32,
        dropped: AtomicU32,
        fail_pause: bool,
    }

    #[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
    struct AutoStartedStream(Arc<StreamProbe>);

    #[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
    impl cpal::traits::StreamTrait for AutoStartedStream {
        fn play(&self) -> std::result::Result<(), cpal::PlayStreamError> {
            self.0.playing.store(true, Ordering::Release);
            Ok(())
        }
        fn pause(&self) -> std::result::Result<(), cpal::PauseStreamError> {
            if self.0.fail_pause {
                return Err(cpal::PauseStreamError::BackendSpecific {
                    err: cpal::BackendSpecificError {
                        description: "device pause failed".into(),
                    },
                });
            }
            self.0.playing.store(false, Ordering::Release);
            Ok(())
        }
    }

    #[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
    impl Drop for AutoStartedStream {
        fn drop(&mut self) {
            self.0.playing.store(false, Ordering::Release);
            self.0.dropped.fetch_add(1, Ordering::Release);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
    fn wait_for(condition: impl Fn() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while std::time::Instant::now() < deadline {
            if condition() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        condition()
    }

    #[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
    fn suspended_worker(
        probe: Arc<StreamProbe>,
    ) -> (Arc<Shared>, mpsc::Sender<Command>, JoinHandle<()>) {
        let shared = Arc::new(Shared::default());
        shared.suspended.store(true, Ordering::Release);
        let worker_shared = shared.clone();
        let (sender, receiver) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            run_output_worker(worker_shared, receiver, move |_, _| {
                probe.playing.store(true, Ordering::Release);
                probe.created.fetch_add(1, Ordering::Release);
                Ok(AutoStartedStream(probe.clone()))
            });
        });
        sender.send(Command::Publish(ring(0, &[]))).unwrap();
        (shared, sender, worker)
    }

    #[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
    #[test]
    fn suspended_worker_pauses_auto_started_device_on_open_and_reopen() {
        let probe = Arc::new(StreamProbe::default());
        let (shared, sender, worker) = suspended_worker(probe.clone());
        let initially_paused = wait_for(|| {
            probe.created.load(Ordering::Acquire) == 1 && !probe.playing.load(Ordering::Acquire)
        });
        sender.send(Command::Reopen).unwrap();
        let reopened_paused = wait_for(|| {
            probe.created.load(Ordering::Acquire) == 2 && !probe.playing.load(Ordering::Acquire)
        });
        let running = shared.running.load(Ordering::Acquire);
        sender.send(Command::Stop).unwrap();
        worker.join().unwrap();
        assert!(
            initially_paused,
            "an auto-started device remained running while suspended"
        );
        assert!(
            reopened_paused,
            "reopening a suspended device started hardware playback"
        );
        assert!(!running);
        assert_eq!(probe.dropped.load(Ordering::Acquire), 2);
    }

    #[cfg(any(target_os = "macos", target_os = "android", target_os = "ios"))]
    #[test]
    fn initial_pause_failure_releases_device_and_reports_error() {
        let probe = Arc::new(StreamProbe {
            fail_pause: true,
            ..Default::default()
        });
        let (shared, sender, worker) = suspended_worker(probe.clone());
        let released = wait_for(|| {
            probe.dropped.load(Ordering::Acquire) == 1
                && shared.device_errors.load(Ordering::Acquire) == 1
        });
        let error = shared.error.lock().unwrap().clone();
        sender.send(Command::Stop).unwrap();
        worker.join().unwrap();
        assert!(released, "a device which could not pause remained alive");
        assert!(!shared.running.load(Ordering::Acquire));
        assert!(error.unwrap_or_default().contains("device pause failed"));
    }

    fn memory() -> Memory {
        let mut config = wasmtime::Config::new();
        config.wasm_threads(true);
        config.shared_memory(true);
        let engine = wasmtime::Engine::new(&config).unwrap();
        Memory(wasmtime::SharedMemory::new(&engine, wasmtime::MemoryType::shared(1, 1)).unwrap())
    }
    fn ring(read: u32, samples: &[[f32; 2]]) -> Ring {
        let memory = memory();
        memory.store(8, 8).unwrap();
        memory.store(4, read).unwrap();
        for (i, sample) in samples.iter().enumerate() {
            let at = 64 + ((read.wrapping_add(i as u32) & 7) as u64) * 8;
            memory.store(at, sample[0].to_bits()).unwrap();
            memory.store(at + 4, sample[1].to_bits()).unwrap();
        }
        memory
            .store(0, read.wrapping_add(samples.len() as u32))
            .unwrap();
        Ring::new(memory, 0, 8).unwrap()
    }
    #[test]
    fn validates_ring_header_alignment_capacity_and_extent() {
        let memory = memory();
        memory.store(8, 8).unwrap();
        assert!(Ring::new(memory.clone(), 1, 8).is_err());
        assert!(Ring::new(memory.clone(), 0, 0).is_err());
        assert!(Ring::new(memory.clone(), 0, 7).is_err());
        assert!(Ring::new(memory.clone(), 0, 16).is_err());
        assert!(Ring::new(memory.clone(), 65532, 8).is_err());
        assert!(Ring::new(memory, 0, 8).is_ok());
    }
    #[test]
    fn consumes_across_counter_rollover_and_silences_underrun() {
        let ring = ring(u32::MAX, &[[0.25, -0.5], [0.75, 1.0]]);
        let memory = ring.memory.clone();
        let mut converter = Converter::new(ring, 48_000);
        let mut output = [9.0; 8];
        converter.fill(&mut output, 2, false);
        assert_eq!(output, [0.25, -0.5, 0.75, 1.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(memory.load(4).unwrap(), 1);
        assert_eq!(memory.load(12).unwrap(), 1);
        assert_eq!(memory.load(16).unwrap(), 1_000_000);
    }
    #[test]
    fn corrupt_counters_are_discarded_without_reading_samples() {
        let ring = ring(0, &[]);
        ring.memory.store(0, 9).unwrap();
        assert_eq!(ring.frame(), None);
        assert_eq!(ring.memory.load(4).unwrap(), 9);
    }
    #[test]
    fn suspended_callback_discards_queued_samples() {
        let ring = ring(0, &[[1.0, 1.0], [0.5, 0.5]]);
        let memory = ring.memory.clone();
        let mut converter = Converter::new(ring, 48_000);
        let mut output = [1.0; 4];
        converter.fill(&mut output, 2, true);
        assert_eq!(output, [0.0; 4]);
        assert_eq!(memory.load(4).unwrap(), 2);
    }
    #[test]
    fn converts_rate_and_mono_channels() {
        let mut converter = Converter::new(
            ring(0, &[[0.0, 1.0], [0.5, 0.5], [1.0, 0.0], [-1.0, -1.0]]),
            24_000,
        );
        let mut output = [0.0; 2];
        converter.fill(&mut output, 1, false);
        assert_eq!(output, [0.5, 0.5]);
    }
    #[test]
    fn upsampling_preserves_frame_duration() {
        let mut converter = Converter::new(ring(0, &[[0.25, 0.75], [0.5, 1.0]]), 96_000);
        let mut output = [0.0; 8];
        converter.fill(&mut output, 2, false);
        assert_eq!(output, [0.25, 0.75, 0.25, 0.75, 0.5, 1.0, 0.5, 1.0]);
    }
    #[test]
    fn rejects_nonfinite_samples_and_clamps_output() {
        let mut converter =
            Converter::new(ring(0, &[[f32::NAN, f32::INFINITY], [3.0, -4.0]]), 48_000);
        let mut output = [0.0; 4];
        converter.fill(&mut output, 2, false);
        assert_eq!(output, [0.0, 0.0, 1.0, -1.0]);
    }
    #[test]
    fn resume_without_paused_callback_discards_queued_and_cached_audio() {
        let audio = Audio::default();
        let ring = ring(0, &[[0.25, 0.75], [0.5, 1.0]]);
        let memory = ring.memory.clone();
        let mut converter = Converter::new(ring, 96_000);
        let mut epoch = 0;
        let mut output = [0.0; 2];
        converter.fill_controlled(&mut output, 2, &audio.shared, &mut epoch);
        assert_eq!(output, [0.25, 0.75]);
        audio.set_suspended(true);
        audio.set_suspended(false);
        converter.fill_controlled(&mut output, 2, &audio.shared, &mut epoch);
        assert_eq!(output, [0.0, 0.0]);
        assert_eq!(memory.load(4).unwrap(), 2);
        assert_eq!(audio.status().callbacks, 2);
    }
    #[test]
    fn repeated_suspension_does_not_discard_fresh_audio() {
        let audio = Audio::default();
        audio.set_suspended(false);
        assert_eq!(audio.shared.epoch.load(Ordering::Acquire), 0);
        audio.set_suspended(true);
        audio.set_suspended(true);
        assert_eq!(audio.shared.epoch.load(Ordering::Acquire), 1);
    }
    #[test]
    fn invalid_publication_is_reported_in_status_without_starting_worker() {
        let audio = Audio::default();
        assert!(audio.publish(memory(), 0, 7).is_err());
        let status = audio.status();
        assert!(status.last_error.unwrap().contains("capacity"));
        assert!(!status.published && !status.running);
        assert!(audio.worker.lock().unwrap().is_none());
    }
    #[test]
    fn stop_joins_worker_releases_owned_ring_and_rejects_republication() {
        let audio = Audio::default();
        let ring = ring(0, &[]);
        let memory = ring.memory.clone();
        *audio.shared.ring.lock().unwrap() = Some(ring);
        let lease = Arc::new(());
        let weak = Arc::downgrade(&lease);
        let (sender, receiver) = mpsc::channel();
        let join = std::thread::spawn(move || {
            let _lease = lease;
            assert!(matches!(receiver.recv().unwrap(), Command::Stop));
        });
        *audio.worker.lock().unwrap() = Some(Worker { sender, join });
        audio.stop();
        assert!(weak.upgrade().is_none());
        assert!(!audio.status().published && audio.status().stopped);
        assert!(audio.publish(memory, 0, 8).is_err());
        audio.stop();
    }
    #[test]
    fn publication_delayed_until_after_resume_discards_pre_resume_samples() {
        let audio = Audio::default();
        audio.set_suspended(true);
        let source = ring(0, &[[0.25, 0.75], [0.5, 1.0]]);
        let memory = source.memory.clone();
        let (sender, receiver) = mpsc::channel();
        let (published_sender, published_receiver) = mpsc::channel();
        let join = std::thread::spawn(move || {
            while let Ok(command) = receiver.recv() {
                match command {
                    Command::Publish(ring) => published_sender.send(ring).unwrap(),
                    Command::Stop => break,
                    _ => {}
                }
            }
        });
        *audio.worker.lock().unwrap() = Some(Worker { sender, join });
        audio.publish(memory.clone(), 0, 8).unwrap();
        let queued = published_receiver.recv().unwrap();
        // Simulate device creation delayed past resume, without opening hardware.
        audio.set_suspended(false);
        let (mut converter, mut epoch) = Converter::for_callback(queued, 48_000);
        let mut output = [1.0; 2];
        converter.fill_controlled(&mut output, 2, &audio.shared, &mut epoch);
        assert_eq!(output, [0.0; 2]);
        assert_eq!(memory.load(4).unwrap(), 2);
        audio.stop();
    }
}
