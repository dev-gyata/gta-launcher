use crate::memory::Memory;
use anyhow::Result;
use std::{
    collections::HashSet,
    sync::atomic::{AtomicU8, Ordering},
};

/// Engine back-buffer dimensions, separate from the presentation surface.
pub fn render_size(args: &[String], surface: Option<(u32, u32)>) -> (u32, u32) {
    let get = |prefix: &str, default: u32| {
        args.iter()
            .rev()
            .find_map(|s| {
                s.strip_prefix(prefix)?
                    .parse::<u32>()
                    .ok()
                    .filter(|v| *v > 0)
            })
            .unwrap_or(default)
    };
    let configured = (get("-width=", 1280), get("-height=", 720));
    if args.iter().any(|arg| arg == "-forceResolution") {
        configured
    } else {
        surface.unwrap_or(configured)
    }
}

/// homepage.html installInput: focus, mouse centre, window size and start choice.
/// `start_mode`: 0 the start menu asks, 1 Story Mode, 2 Sandbox Mode, 3 Sandbox Mode on env_test.
pub fn publish(m: &Memory, block: u64, width: u32, height: u32, start_mode: u32) -> Result<()> {
    m.store(block + 256 + 6 * 4, 1)?;
    m.store(block + 256, width / 2)?;
    m.store(block + 260, height / 2)?;
    resize(m, block, width, height)?;
    anyhow::ensure!(start_mode <= 3, "unknown start mode {start_mode}");
    m.store(block + 440, start_mode)?;
    Ok(())
}
pub fn resize(m: &Memory, block: u64, width: u32, height: u32) -> Result<()> {
    m.store(block + 432, width)?;
    m.store(block + 436, height)?;
    Ok(())
}
/// Host-held keys preserve numpad flight aliases when either physical key remains down.
/// Keys are named by their DOM `KeyboardEvent.code` ("KeyW", "ShiftLeft", "Numpad8"), as site/homepage.html does: the
/// launcher (Flutter key events) and pg-run (winit) both have that name at hand.
#[derive(Default)]
pub struct WindowInput {
    held: HashSet<String>,
    controller_held: HashSet<String>,
    buttons: u32,
    controller_buttons: u32,
    locked: bool,
    wheel: f64,
}
impl WindowInput {
    pub fn locked(&self) -> bool {
        self.locked
    }
    pub fn set_locked(&mut self, m: &Memory, b: u64, value: bool) -> Result<()> {
        self.locked = value;
        m.store(b + 284, u32::from(value))
    }
    pub fn focus(&mut self, m: &Memory, b: u64, value: bool) -> Result<()> {
        m.store(b + 280, u32::from(value))?;
        if !value {
            self.held.clear();
            self.controller_held.clear();
            self.buttons = 0;
            self.controller_buttons = 0;
            self.locked = false;
            self.sync_keys(m, b)?;
            m.store(b + 276, 0)?;
            m.store(b + 284, 0)?;
        }
        Ok(())
    }
    fn sync_keys(&self, m: &Memory, b: u64) -> Result<()> {
        let mut keys = [0u8; 256];
        for key in self.held.iter().chain(self.controller_held.iter()) {
            if let Some(vk) = virtual_key(key) {
                keys[vk] = 0x80;
            }
            let alias = match key.as_str() {
                "KeyI" => Some(0x68),
                "KeyK" => Some(0x62),
                "KeyJ" => Some(0x64),
                "KeyL" => Some(0x66),
                "KeyU" => Some(0x67),
                "KeyO" => Some(0x69),
                _ => None,
            };
            if let Some(a) = alias {
                keys[a] = 0x80;
            }
        }
        for (i, value) in keys.iter().enumerate() {
            let p = m.ptr(b + i as u64, 1)?.cast::<AtomicU8>();
            unsafe {
                (*p).store(*value, Ordering::Release);
            }
        }
        Ok(())
    }
    /// `text`: the UTF-16 unit the key press typed, if it typed exactly one (text entry in the game's menus).
    pub fn key(
        &mut self,
        m: &Memory,
        b: u64,
        code: &str,
        pressed: bool,
        text: Option<u16>,
    ) -> Result<()> {
        if pressed {
            self.held.insert(code.to_owned());
        } else {
            self.held.remove(code);
        }
        self.sync_keys(m, b)?;
        if pressed {
            let special = match code {
                "Enter" => Some(13),
                "Backspace" => Some(8),
                _ => None,
            };
            let modifier = [
                "ControlLeft",
                "ControlRight",
                "MetaLeft",
                "MetaRight",
                "SuperLeft",
                "SuperRight",
            ]
            .iter()
            .any(|k| self.held.contains(*k));
            if let Some(c) = special {
                self.text(m, b, c)?;
            } else if let Some(c) = text.filter(|_| !modifier) {
                self.text(m, b, c)?;
            }
        }
        Ok(())
    }
    fn text(&self, m: &Memory, b: u64, c: u16) -> Result<()> {
        let head = m.load(b + 288)?;
        let tail = m.load(b + 292)?;
        if head.wrapping_sub(tail) < 64 {
            m.write(b + 296 + u64::from(head & 63) * 2, &c.to_le_bytes())?;
            m.store(b + 288, head.wrapping_add(1))?;
        }
        Ok(())
    }
    /// `bit`: 0 left, 1 right, 2 middle, 3 back, 4 forward.
    pub fn button(&mut self, m: &Memory, b: u64, bit: u32, pressed: bool) -> Result<()> {
        let bit = bit.min(31);
        if pressed {
            self.buttons |= 1 << bit;
        } else {
            self.buttons &= !(1 << bit);
        }
        m.store(b + 276, self.buttons | self.controller_buttons)
    }
    /// Replace controller-owned inputs without cancelling physical keys or buttons.
    pub fn controller(
        &mut self,
        m: &Memory,
        b: u64,
        keys: &[&str],
        buttons: u32,
        dx: i32,
        dy: i32,
    ) -> Result<()> {
        if self.controller_held.len() != keys.len()
            || !keys.iter().all(|key| self.controller_held.contains(*key))
        {
            self.controller_held = keys.iter().map(|s| (*s).to_owned()).collect();
            self.sync_keys(m, b)?;
        }
        if self.controller_buttons != buttons {
            self.controller_buttons = buttons;
            m.store(b + 276, self.buttons | self.controller_buttons)?;
        }
        if dx != 0 || dy != 0 {
            self.motion(m, b, f64::from(dx), f64::from(dy), true)?;
        }
        Ok(())
    }
    pub fn motion(&self, m: &Memory, b: u64, x: f64, y: f64, relative: bool) -> Result<()> {
        let oldx = m.load(b + 256)? as i32;
        let oldy = m.load(b + 260)? as i32;
        let width = m.load(b + 432)?.max(1) as i32;
        let height = m.load(b + 436)?.max(1) as i32;
        let (dx, dy) = if relative {
            (x.round() as i32, y.round() as i32)
        } else {
            (x.round() as i32 - oldx, y.round() as i32 - oldy)
        };
        m.word(b + 264)?.fetch_add(dx as u32, Ordering::AcqRel);
        m.word(b + 268)?.fetch_add(dy as u32, Ordering::AcqRel);
        m.store(b + 256, oldx.saturating_add(dx).clamp(0, width - 1) as u32)?;
        m.store(b + 260, oldy.saturating_add(dy).clamp(0, height - 1) as u32)?;
        Ok(())
    }
    /// `notches`: wheel detents, fractions accumulate.
    pub fn wheel(&mut self, m: &Memory, b: u64, notches: f64) -> Result<()> {
        self.wheel += notches;
        let n = self.wheel.trunc() as i32;
        self.wheel -= f64::from(n);
        m.word(b + 272)?.fetch_add(n as u32, Ordering::AcqRel);
        Ok(())
    }
}
fn virtual_key(code: &str) -> Option<usize> {
    let name = code;
    if let Some(n) = name.strip_prefix("Key")
        && n.len() == 1
    {
        return Some(usize::from(n.as_bytes()[0]));
    }
    if let Some(n) = name.strip_prefix("Digit") {
        return n.parse::<usize>().ok().map(|n| 0x30 + n);
    }
    if let Some(n) = name.strip_prefix("Numpad")
        && let Ok(n) = n.parse::<usize>()
    {
        return Some(0x60 + n);
    }
    if let Some(n) = name.strip_prefix('F')
        && let Ok(n) = n.parse::<usize>()
        && (1..=24).contains(&n)
    {
        return Some(0x6f + n);
    }
    Some(match code {
        "Backspace" => 8,
        "Tab" => 9,
        "Enter" => 13,
        "NumpadEnter" => 0xfd,
        "Pause" => 0x13,
        "CapsLock" => 0x14,
        "Escape" => 0x1b,
        "Space" => 0x20,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "End" => 0x23,
        "Home" => 0x24,
        "ArrowLeft" => 0x25,
        "ArrowUp" => 0x26,
        "ArrowRight" => 0x27,
        "ArrowDown" => 0x28,
        "PrintScreen" => 0x2c,
        "Insert" => 0x2d,
        "Delete" => 0x2e,
        "SuperLeft" | "MetaLeft" => 0x5b,
        "SuperRight" | "MetaRight" => 0x5c,
        "ContextMenu" => 0x5d,
        "NumpadMultiply" => 0x6a,
        "NumpadAdd" => 0x6b,
        "NumpadSubtract" => 0x6d,
        "NumpadDecimal" => 0x6e,
        "NumpadDivide" => 0x6f,
        "NumLock" => 0x90,
        "ScrollLock" => 0x91,
        "ShiftLeft" => 0xa0,
        "ShiftRight" => 0xa1,
        "ControlLeft" => 0xa2,
        "ControlRight" => 0xa3,
        "AltLeft" => 0xa4,
        "AltRight" => 0xa5,
        "Semicolon" => 0xba,
        "Equal" => 0xbb,
        "Comma" => 0xbc,
        "Minus" => 0xbd,
        "Period" => 0xbe,
        "Slash" => 0xbf,
        "Backquote" => 0xc0,
        "BracketLeft" => 0xdb,
        "Backslash" => 0xdc,
        "BracketRight" => 0xdd,
        "Quote" => 0xde,
        "IntlBackslash" => 0xe2,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn forced_resolution_survives_surface_resize_and_resume() {
        let args = vec![
            "-width=820".into(),
            "-height=320".into(),
            "-forceResolution".into(),
        ];
        assert_eq!(render_size(&args, Some((1640, 640))), (820, 320));
        assert_eq!(render_size(&args, None), (820, 320));
        assert_eq!(render_size(&args, Some((1640, 720))), (820, 320));
        assert_eq!(render_size(&args[..2], Some((1640, 720))), (1640, 720));
    }
    fn memory() -> Memory {
        let mut config = wasmtime::Config::new();
        config.wasm_threads(true).shared_memory(true);
        let engine = wasmtime::Engine::new(&config).unwrap();
        Memory(wasmtime::SharedMemory::new(&engine, wasmtime::MemoryType::shared(1, 1)).unwrap())
    }
    #[test]
    fn flight_aliases_and_release_on_blur() {
        let m = memory();
        let mut input = WindowInput::default();
        let block = 64;
        input.held.insert("KeyI".into());
        input.held.insert("Numpad8".into());
        input.sync_keys(&m, block).unwrap();
        assert_eq!(m.read(block + 0x68, 1).unwrap(), [0x80]);
        input.held.remove("KeyI");
        input.sync_keys(&m, block).unwrap();
        assert_eq!(m.read(block + 0x68, 1).unwrap(), [0x80]);
        input.focus(&m, block, false).unwrap();
        assert_eq!(m.read(block, 256).unwrap(), vec![0; 256]);
        assert_eq!(m.load(block + 280).unwrap(), 0);
    }
    #[test]
    fn mouse_delta_and_text_queue() {
        let m = memory();
        let block = 64;
        resize(&m, block, 100, 50).unwrap();
        let mut input = WindowInput::default();
        input.motion(&m, block, 120., -3., true).unwrap();
        assert_eq!(m.load(block + 256).unwrap(), 99);
        assert_eq!(m.load(block + 260).unwrap(), 0);
        assert_eq!(m.load(block + 264).unwrap(), 120);
        assert_eq!(m.load(block + 268).unwrap() as i32, -3);
        input.button(&m, block, 1, true).unwrap();
        assert_eq!(m.load(block + 276).unwrap(), 2);
        for _ in 0..65 {
            input.text(&m, block, 65).unwrap();
        }
        assert_eq!(m.load(block + 288).unwrap(), 64);
        assert_eq!(m.read(block + 296, 2).unwrap(), [65, 0]);
    }
    #[test]
    fn controller_release_preserves_physical_keys_and_mouse() {
        let m = memory();
        let b = 64;
        let mut i = WindowInput::default();
        i.key(&m, b, "KeyW", true, None).unwrap();
        i.button(&m, b, 0, true).unwrap();
        i.controller(&m, b, &["KeyW", "Space"], 3, 0, 0).unwrap();
        i.key(&m, b, "KeyW", false, None).unwrap();
        assert_eq!(m.read(b + 0x57, 1).unwrap(), [0x80]);
        i.key(&m, b, "KeyW", true, None).unwrap();
        i.controller(&m, b, &[], 0, 0, 0).unwrap();
        assert_eq!(m.read(b + 0x57, 1).unwrap(), [0x80]);
        assert_eq!(m.read(b + 0x20, 1).unwrap(), [0]);
        assert_eq!(m.load(b + 276).unwrap(), 1);
        i.controller(&m, b, &["Space"], 2, 0, 0).unwrap();
        i.focus(&m, b, false).unwrap();
        assert_eq!(m.read(b, 256).unwrap(), vec![0; 256]);
        assert_eq!(m.load(b + 276).unwrap(), 0);
    }
    #[test]
    fn unchanged_controller_does_not_republish_unowned_input() {
        let m = memory();
        let b = 64;
        // pg-run owns its physical input separately; an idle pad worker must not erase it.
        m.write(b + 0x57, &[0x80]).unwrap();
        m.store(b + 276, 1).unwrap();
        let mut i = WindowInput::default();
        i.controller(&m, b, &[], 0, 0, 0).unwrap();
        assert_eq!(m.read(b + 0x57, 1).unwrap(), [0x80]);
        assert_eq!(m.load(b + 276).unwrap(), 1);
    }
}
