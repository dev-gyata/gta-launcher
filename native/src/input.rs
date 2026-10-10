use crate::memory::Memory;
use anyhow::Result;
use std::{
    collections::HashSet,
    sync::atomic::{AtomicU8, Ordering},
};
use winit::{
    event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta},
    keyboard::{KeyCode, PhysicalKey},
};

/// homepage.html installInput: focus, mouse centre, window size and start choice.
pub fn publish(m: &Memory, block: u64, width: u32, height: u32) -> Result<()> {
    m.store(block + 256 + 6 * 4, 1)?;
    m.store(block + 256, width / 2)?;
    m.store(block + 260, height / 2)?;
    resize(m, block, width, height)?;
    let mode = std::env::var("PG_MODE").unwrap_or_default();
    let mode = match mode.as_str() {
        "" => 0,
        "story" => 1,
        "sandbox" => 2,
        "sandbox_env_test" => 3,
        _ => anyhow::bail!("unknown PG_MODE {mode:?}; expected story, sandbox or sandbox_env_test"),
    };
    m.store(block + 440, mode)?;
    Ok(())
}
pub fn resize(m: &Memory, block: u64, width: u32, height: u32) -> Result<()> {
    m.store(block + 432, width)?;
    m.store(block + 436, height)?;
    Ok(())
}
/// Host-held keys preserve numpad flight aliases when either physical key remains down.
#[derive(Default)]
pub struct WindowInput {
    held: HashSet<KeyCode>,
    buttons: u32,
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
            self.buttons = 0;
            self.locked = false;
            self.sync_keys(m, b)?;
            m.store(b + 276, 0)?;
            m.store(b + 284, 0)?;
        }
        Ok(())
    }
    fn sync_keys(&self, m: &Memory, b: u64) -> Result<()> {
        let mut keys = [0u8; 256];
        for key in &self.held {
            if let Some(vk) = virtual_key(*key) {
                keys[vk] = 0x80;
            }
            let alias = match key {
                KeyCode::KeyI => Some(0x68),
                KeyCode::KeyK => Some(0x62),
                KeyCode::KeyJ => Some(0x64),
                KeyCode::KeyL => Some(0x66),
                KeyCode::KeyU => Some(0x67),
                KeyCode::KeyO => Some(0x69),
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
    pub fn key(&mut self, m: &Memory, b: u64, event: &KeyEvent) -> Result<()> {
        if let PhysicalKey::Code(code) = event.physical_key {
            if event.state == ElementState::Pressed {
                self.held.insert(code);
            } else {
                self.held.remove(&code);
            }
            self.sync_keys(m, b)?;
            if event.state == ElementState::Pressed {
                let special = match code {
                    KeyCode::Enter => Some(13),
                    KeyCode::Backspace => Some(8),
                    _ => None,
                };
                if let Some(c) = special {
                    self.text(m, b, c)?;
                } else if !self.held.contains(&KeyCode::ControlLeft)
                    && !self.held.contains(&KeyCode::ControlRight)
                    && !self.held.contains(&KeyCode::SuperLeft)
                    && !self.held.contains(&KeyCode::SuperRight)
                    && let Some(text) = &event.text
                    && text.chars().count() == 1
                    && let Some(c) = text.encode_utf16().next()
                {
                    self.text(m, b, c)?;
                }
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
    pub fn button(&mut self, m: &Memory, b: u64, button: MouseButton, pressed: bool) -> Result<()> {
        let bit = match button {
            MouseButton::Left => 0,
            MouseButton::Right => 1,
            MouseButton::Middle => 2,
            MouseButton::Back => 3,
            MouseButton::Forward => 4,
            MouseButton::Other(n) => u32::from(n).min(31),
        };
        if pressed {
            self.buttons |= 1 << bit;
        } else {
            self.buttons &= !(1 << bit);
        }
        m.store(b + 276, self.buttons)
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
    pub fn wheel(&mut self, m: &Memory, b: u64, delta: MouseScrollDelta) -> Result<()> {
        self.wheel += match delta {
            MouseScrollDelta::LineDelta(_, y) => f64::from(y) / 3.0,
            MouseScrollDelta::PixelDelta(p) => p.y / 100.0,
        };
        let n = self.wheel.trunc() as i32;
        self.wheel -= f64::from(n);
        m.word(b + 272)?.fetch_add(n as u32, Ordering::AcqRel);
        Ok(())
    }
}
fn virtual_key(code: KeyCode) -> Option<usize> {
    let name = format!("{code:?}");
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
        KeyCode::Backspace => 8,
        KeyCode::Tab => 9,
        KeyCode::Enter => 13,
        KeyCode::NumpadEnter => 0xfd,
        KeyCode::Pause => 0x13,
        KeyCode::CapsLock => 0x14,
        KeyCode::Escape => 0x1b,
        KeyCode::Space => 0x20,
        KeyCode::PageUp => 0x21,
        KeyCode::PageDown => 0x22,
        KeyCode::End => 0x23,
        KeyCode::Home => 0x24,
        KeyCode::ArrowLeft => 0x25,
        KeyCode::ArrowUp => 0x26,
        KeyCode::ArrowRight => 0x27,
        KeyCode::ArrowDown => 0x28,
        KeyCode::PrintScreen => 0x2c,
        KeyCode::Insert => 0x2d,
        KeyCode::Delete => 0x2e,
        KeyCode::SuperLeft => 0x5b,
        KeyCode::SuperRight => 0x5c,
        KeyCode::ContextMenu => 0x5d,
        KeyCode::NumpadMultiply => 0x6a,
        KeyCode::NumpadAdd => 0x6b,
        KeyCode::NumpadSubtract => 0x6d,
        KeyCode::NumpadDecimal => 0x6e,
        KeyCode::NumpadDivide => 0x6f,
        KeyCode::NumLock => 0x90,
        KeyCode::ScrollLock => 0x91,
        KeyCode::ShiftLeft => 0xa0,
        KeyCode::ShiftRight => 0xa1,
        KeyCode::ControlLeft => 0xa2,
        KeyCode::ControlRight => 0xa3,
        KeyCode::AltLeft => 0xa4,
        KeyCode::AltRight => 0xa5,
        KeyCode::Semicolon => 0xba,
        KeyCode::Equal => 0xbb,
        KeyCode::Comma => 0xbc,
        KeyCode::Minus => 0xbd,
        KeyCode::Period => 0xbe,
        KeyCode::Slash => 0xbf,
        KeyCode::Backquote => 0xc0,
        KeyCode::BracketLeft => 0xdb,
        KeyCode::Backslash => 0xdc,
        KeyCode::BracketRight => 0xdd,
        KeyCode::Quote => 0xde,
        KeyCode::IntlBackslash => 0xe2,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
        input.held.insert(KeyCode::KeyI);
        input.held.insert(KeyCode::Numpad8);
        input.sync_keys(&m, block).unwrap();
        assert_eq!(m.read(block + 0x68, 1).unwrap(), [0x80]);
        input.held.remove(&KeyCode::KeyI);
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
        input.button(&m, block, MouseButton::Right, true).unwrap();
        assert_eq!(m.load(block + 276).unwrap(), 2);
        for _ in 0..65 {
            input.text(&m, block, 65).unwrap();
        }
        assert_eq!(m.load(block + 288).unwrap(), 64);
        assert_eq!(m.read(block + 296, 2).unwrap(), [65, 0]);
    }
}
