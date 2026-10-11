//! Controller bridge for the verified 8b0b5899ed engine, with PC input fallback.
use crate::{engine::Runtime, memory::Memory};
use anyhow::Result;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, AtomicU16, Ordering},
};
use std::time::{Duration, Instant};

const PAD: u64 = 12840656;
const STICK: u64 = 12839248;
const STICK_COUNT: u64 = 12839904;
const BITS: [u32; 16] = [
    64, 32, 128, 16, 4, 8, 1, 2, 256, 2048, 512, 1024, 4096, 16384, 32768, 8192,
];
const KEYS: [&[&str]; 16] = [
    &["ShiftLeft", "Enter"],
    &["KeyR", "Backspace"],
    &["Space"],
    &["KeyF"],
    &["Tab"],
    &["KeyQ"],
    &[],
    &[],
    &["KeyV"],
    &["Escape"],
    &["ControlLeft"],
    &["KeyC"],
    &["ArrowUp"],
    &["ArrowDown"],
    &["ArrowLeft"],
    &["ArrowRight"],
];

#[derive(Clone, Copy, Default)]
struct State {
    axes: [f32; 6],
    buttons: u32,
}
impl State {
    fn new(mut axes: [f32; 6], buttons: u32) -> Self {
        for (i, a) in axes.iter_mut().enumerate() {
            *a = if a.is_finite() {
                a.clamp(if i < 4 { -1. } else { 0. }, 1.)
            } else {
                0.
            };
        }
        Self {
            axes,
            buttons: buttons & 0xffff,
        }
    }
    fn down(self, i: usize) -> bool {
        match i {
            6 => self.axes[4] > 0.3,
            7 => self.axes[5] > 0.3,
            _ => self.buttons & (1 << i) != 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Mode {
    #[default]
    Waiting,
    Native,
    Fallback,
}
impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Native => "native",
            Self::Fallback => "fallback",
        }
    }
}
#[derive(Clone, Copy, serde::Serialize)]
pub struct PadStatus {
    pub connected: bool,
    pub mode: &'static str,
    pub strong: f32,
    pub weak: f32,
}
struct Inner {
    state: Option<State>,
    connected: bool,
    focused: bool,
    mode: Mode,
    motors: [f32; 2],
}
impl Default for Inner {
    fn default() -> Self {
        Self {
            state: None,
            connected: false,
            focused: true,
            mode: Mode::Waiting,
            motors: [0.; 2],
        }
    }
}
#[derive(Default)]
pub struct Pad {
    inner: Mutex<Inner>,
}
impl Pad {
    /// Axes LX, LY, RX, RY (-1..1), triggers LT, RT (0..1); button bits follow standard Gamepad order.
    pub fn set_state(&self, axes: [f32; 6], buttons: u32) {
        let mut p = self.inner.lock().unwrap();
        p.connected = true;
        p.state = p.focused.then(|| State::new(axes, buttons));
    }
    pub fn release(&self) {
        let mut p = self.inner.lock().unwrap();
        p.state = None;
        p.connected = false;
        p.motors = [0.; 2];
    }
    pub fn set_focused(&self, focused: bool) {
        let mut p = self.inner.lock().unwrap();
        p.focused = focused;
        if !focused {
            p.state = None;
            p.motors = [0.; 2];
        }
    }
    pub fn status(&self) -> PadStatus {
        let p = self.inner.lock().unwrap();
        PadStatus {
            connected: p.connected,
            mode: p.mode.name(),
            strong: p.motors[0],
            weak: p.motors[1],
        }
    }
}

fn radial(x: f32, y: f32, deadzone: f32) -> (f32, f32, f32) {
    let m = x.hypot(y);
    if m <= deadzone {
        return (0., 0., 0.);
    }
    let r = ((m - deadzone) / (1. - deadzone)).min(1.);
    (x / m * r, y / m * r, r)
}
fn encode(s: State) -> ([u8; 6], u32) {
    let (lx, ly, _) = radial(s.axes[0], s.axes[1], 0.1);
    let (rx, ry, _) = radial(s.axes[2], s.axes[3], 0.1);
    let byte = |v: f32| ((v + 1.) * 127.5).round().clamp(0., 255.) as u8;
    let bytes = [
        byte(lx),
        byte(ly),
        byte(rx),
        byte(ry),
        (s.axes[4] * 255.).round() as u8,
        (s.axes[5] * 255.).round() as u8,
    ];
    let bits = BITS
        .iter()
        .enumerate()
        .filter(|(i, _)| s.down(*i))
        .fold(0, |n, (_, b)| n | b);
    (bytes, bits)
}
fn byte_store(m: &Memory, a: u64, v: u8) -> Result<()> {
    let p = m.ptr(a, 1)?.cast::<AtomicU8>();
    unsafe {
        (*p).store(v, Ordering::Release);
    }
    Ok(())
}
fn short_load(m: &Memory, a: u64) -> Result<u16> {
    let p = m.ptr(a, 2)?.cast::<AtomicU16>();
    Ok(unsafe { (*p).load(Ordering::Acquire) })
}
fn override_state(m: &Memory, bytes: [u8; 6], bits: u32) -> Result<()> {
    for (i, byte) in bytes.iter().enumerate() {
        byte_store(m, PAD + 108 + i as u64, *byte)?;
    }
    m.store(PAD + 132, bits)
}

#[derive(Default)]
struct Driver {
    validated: bool,
    rejected: bool,
    active: bool,
    rest: [f64; 2],
}
impl Driver {
    fn motors(&self, m: &Memory) -> Result<[f32; 2]> {
        if !self.active {
            return Ok([0.; 2]);
        }
        Ok([
            short_load(m, PAD + 66)? as f32 / 65535.,
            short_load(m, PAD + 68)? as f32 / 65535.,
        ])
    }
    /// The engine's static addresses are touched only after the hash and layout checks pass.
    fn native(&mut self, m: &Memory, trusted: bool, state: Option<State>) -> Result<Mode> {
        if !trusted || self.rejected {
            return Ok(Mode::Fallback);
        }
        if state.is_none() {
            if self.active {
                override_state(m, [128, 128, 128, 128, 0, 0], 0)?;
                m.store(STICK_COUNT, 0)?;
                self.active = false;
            }
            return Ok(if self.validated {
                Mode::Native
            } else {
                Mode::Waiting
            });
        }
        if !self.validated {
            if m.ptr(PAD, 136).is_err()
                || m.ptr(STICK, 164).is_err()
                || m.ptr(STICK_COUNT, 4).is_err()
            {
                return Ok(Mode::Waiting);
            }
            // Constructors have not run yet: retry instead of permanently choosing fallback.
            if m.load(PAD)? == 0 {
                return Ok(Mode::Waiting);
            }
            if m.load(PAD + 8)? != 0 || m.load(PAD + 20)? != 0x80808080 || m.load(STICK_COUNT)? != 0
            {
                self.rejected = true;
                return Ok(Mode::Fallback);
            }
            self.validated = true;
        }
        if !self.active {
            for offset in (12..=40).step_by(4) {
                m.store(STICK + offset, 32768)?;
            }
            let p = m.ptr(STICK + 148, 2)?.cast::<AtomicU16>();
            unsafe {
                (*p).store(u16::MAX, Ordering::Release);
            }
            m.store(STICK_COUNT, 1)?;
            self.active = true;
        }
        let (bytes, bits) = encode(state.unwrap());
        // ioPad::Update consumes and clears these, so refresh even if the host snapshot hasn't changed.
        override_state(m, bytes, bits)?;
        Ok(Mode::Native)
    }
    fn fallback(&mut self, s: State, dt: f64) -> (Vec<&'static str>, u32, i32, i32) {
        let mut keys = Vec::new();
        for (i, names) in KEYS.iter().enumerate() {
            if s.down(i) {
                keys.extend_from_slice(names);
            }
        }
        let (lx, ly, _) = radial(s.axes[0], s.axes[1], 0.2);
        if ly < -0.35 {
            keys.push("KeyW");
        }
        if ly > 0.35 {
            keys.push("KeyS");
        }
        if lx < -0.35 {
            keys.push("KeyA");
        }
        if lx > 0.35 {
            keys.push("KeyD");
        }
        let buttons = u32::from(s.down(7)) | (u32::from(s.down(6)) << 1);
        let (rx, ry, r) = radial(s.axes[2], s.axes[3], 0.2);
        self.rest[0] += f64::from(rx * r) * 900. * dt.clamp(0., 0.1);
        self.rest[1] += f64::from(ry * r) * 900. * dt.clamp(0., 0.1);
        let dx = self.rest[0].trunc() as i32;
        let dy = self.rest[1].trunc() as i32;
        self.rest[0] -= f64::from(dx);
        self.rest[1] -= f64::from(dy);
        (keys, buttons, dx, dy)
    }
}

/// Start one runtime-owned worker; its handle participates in the normal runtime shutdown.
pub fn start(runtime: Arc<Runtime>) -> Result<()> {
    let mut handles = runtime.handles.lock().unwrap();
    anyhow::ensure!(!runtime.stop.load(Ordering::Acquire), "runtime stopping");
    let r = runtime.clone();
    let handle = std::thread::Builder::new()
        .name("pg-pad".into())
        .spawn(move || {
            let mut driver = Driver::default();
            let mut last = Instant::now();
            let mut reported = false;
            while !r.stop.load(Ordering::Acquire) {
                let now = Instant::now();
                let dt = now.duration_since(last).as_secs_f64();
                last = now;
                let result = crate::ffi::with_runtime_input(&r, |i, m, b| {
                    let mut p = r.pad.inner.lock().unwrap();
                    let state = if p.focused && m.load(b + 280)? == 1 {
                        p.state
                    } else {
                        None
                    };
                    p.mode = driver.native(m, r.trusted_engine, state)?;
                    if p.mode == Mode::Native {
                        i.controller(m, b, &[], 0, 0, 0)?;
                        p.motors = driver.motors(m)?;
                        driver.rest = [0.; 2];
                    } else {
                        p.motors = [0.; 2];
                        if let Some(state) = state {
                            let (keys, buttons, dx, dy) = driver.fallback(state, dt);
                            i.controller(m, b, &keys, buttons, dx, dy)?;
                        } else {
                            driver.rest = [0.; 2];
                            i.controller(m, b, &[], 0, 0, 0)?;
                        }
                    }
                    Ok(())
                });
                if let Err(e) = result {
                    if !reported {
                        crate::emit(&format!("[controller] {e:#}"));
                        reported = true;
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = crate::ffi::with_runtime_input(&r, |i, m, b| {
                driver.native(m, r.trusted_engine, None)?;
                i.controller(m, b, &[], 0, 0, 0)
            });
            r.pad.release();
        })?;
    handles.push(handle);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn memory(pages: u32) -> Memory {
        let mut config = wasmtime::Config::new();
        config.wasm_threads(true).shared_memory(true);
        let engine = wasmtime::Engine::new(&config).unwrap();
        Memory(
            wasmtime::SharedMemory::new(&engine, wasmtime::MemoryType::shared(pages, pages))
                .unwrap(),
        )
    }
    fn ready() -> Memory {
        let m = memory(200);
        m.store(PAD, 1).unwrap();
        m.store(PAD + 20, 0x80808080).unwrap();
        m
    }
    #[test]
    fn untrusted_and_wrong_layout_never_write_native_pad() {
        let m = ready();
        let mut d = Driver::default();
        assert_eq!(
            d.native(&m, false, Some(State::new([1.; 6], 1))).unwrap(),
            Mode::Fallback
        );
        assert_eq!(m.load(STICK_COUNT).unwrap(), 0);
        assert_eq!(m.read(PAD + 108, 6).unwrap(), vec![0; 6]);
        m.store(PAD + 8, 1).unwrap();
        let mut d = Driver::default();
        assert_eq!(
            d.native(&m, true, Some(State::default())).unwrap(),
            Mode::Fallback
        );
        assert_eq!(m.load(STICK_COUNT).unwrap(), 0);
    }
    #[test]
    fn layout_waits_for_initialization_and_checks_bounds() {
        let m = ready();
        m.store(PAD, 0).unwrap();
        let mut d = Driver::default();
        assert_eq!(
            d.native(&m, true, Some(State::default())).unwrap(),
            Mode::Waiting
        );
        m.store(PAD, 1).unwrap();
        assert_eq!(
            d.native(&m, true, Some(State::default())).unwrap(),
            Mode::Native
        );
        let mut d = Driver::default();
        assert_eq!(
            d.native(&memory(1), true, Some(State::default())).unwrap(),
            Mode::Waiting
        );
    }
    #[test]
    fn refresh_rewrites_consumed_overrides_and_disconnect_neutralizes() {
        let m = ready();
        let mut d = Driver::default();
        let s = State::new([1., -1., 0., 0., 0.5, 1.], 1 | (1 << 6));
        d.native(&m, true, Some(s)).unwrap();
        assert_eq!(m.load(STICK_COUNT).unwrap(), 1);
        assert_eq!(m.load(STICK + 12).unwrap(), 32768);
        assert_eq!(m.read(STICK + 148, 2).unwrap(), [255, 255]);
        assert_eq!(m.read(PAD + 108, 6).unwrap(), [218, 37, 128, 128, 128, 255]);
        assert_eq!(m.load(PAD + 132).unwrap(), 67);
        m.write(PAD + 108, &[0; 6]).unwrap();
        m.store(PAD + 132, 0).unwrap();
        d.native(&m, true, Some(s)).unwrap();
        assert_eq!(m.load(PAD + 132).unwrap(), 67);
        assert_eq!(m.read(PAD + 108, 6).unwrap(), [218, 37, 128, 128, 128, 255]);
        d.native(&m, true, None).unwrap();
        assert_eq!(m.load(STICK_COUNT).unwrap(), 0);
        assert_eq!(m.read(PAD + 108, 6).unwrap(), [128, 128, 128, 128, 0, 0]);
        assert_eq!(m.load(PAD + 132).unwrap(), 0);
    }
    #[test]
    fn sanitizes_values_and_applies_radial_deadzone() {
        let s = State::new([f32::NAN, f32::INFINITY, 0.09, 0., -3., 2.], u32::MAX);
        assert_eq!(s.axes, [0., 0., 0.09, 0., 0., 1.]);
        assert_eq!(s.buttons, 0xffff);
        assert_eq!(encode(s).0, [128, 128, 128, 128, 0, 255]);
        let s = State::new([0.55, 0., 0., -0.55, 0., 0.], 0);
        assert_eq!(encode(s).0, [191, 128, 128, 64, 0, 0]);
    }
    #[test]
    fn fallback_maps_buttons_and_accumulates_squared_look() {
        let mut d = Driver::default();
        let s = State::new([0., -1., 0.6, 0., 0.31, 0.31], 1 | (1 << 3));
        let (keys, buttons, dx, dy) = d.fallback(s, 0.1);
        assert!(
            keys.contains(&"ShiftLeft")
                && keys.contains(&"Enter")
                && keys.contains(&"KeyF")
                && keys.contains(&"KeyW")
        );
        assert_eq!((buttons, dx, dy), (3, 22, 0));
        let (_, _, dx, _) = d.fallback(s, 0.1);
        assert_eq!(dx, 23);
    }
    #[test]
    fn focus_and_disconnect_drop_state_and_rumble() {
        let p = Pad::default();
        p.set_state([1.; 6], 1);
        assert!(p.status().connected);
        p.set_focused(false);
        assert!(p.inner.lock().unwrap().state.is_none());
        p.set_state([1.; 6], 1);
        assert!(p.inner.lock().unwrap().state.is_none());
        p.set_focused(true);
        p.set_state([1.; 6], 1);
        p.release();
        assert!(!p.status().connected);
        assert_eq!((p.status().strong, p.status().weak), (0., 0.));
    }
    #[test]
    fn rumble_reads_both_motors_and_stops_when_inactive() {
        let m = ready();
        let mut d = Driver::default();
        m.write(PAD + 66, &65535u16.to_le_bytes()).unwrap();
        m.write(PAD + 68, &32768u16.to_le_bytes()).unwrap();
        assert_eq!(d.motors(&m).unwrap(), [0., 0.]);
        d.native(&m, true, Some(State::default())).unwrap();
        let motors = d.motors(&m).unwrap();
        assert_eq!(motors[0], 1.);
        assert!((motors[1] - 0.5000076).abs() < 0.000001);
        d.native(&m, true, None).unwrap();
        assert_eq!(d.motors(&m).unwrap(), [0., 0.]);
    }
}
