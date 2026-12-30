//! Translate the workspace's XT set-1 codes to the X11 keysyms used by RFB.
use crate::{scancode::button_mask, session::InputEvent};
use smallvec::{SmallVec, smallvec};

#[derive(Default)]
pub(super) struct Input {
    pos: [u8; 4],
    buttons: u8,
    shift: bool,
    held: std::collections::HashMap<u32, u32>,
}

impl Input {
    pub fn encode(&mut self, event: InputEvent) -> SmallVec<[u8; 12]> {
        let mut bytes = smallvec![];
        let mut wheel = 0;
        match event {
            InputEvent::Shutdown => return bytes,
            InputEvent::KeyPress(code) | InputEvent::KeyRelease(code) => {
                let pressed = matches!(event, InputEvent::KeyPress(_));
                if code == 0x2a {
                    self.shift = pressed;
                }
                // Modifier releases can precede key-up, especially on blur.
                let symbol = if pressed {
                    keysym(code, self.shift).map(|key| *self.held.entry(code).or_insert(key))
                } else {
                    self.held.remove(&code)
                };
                if let Some(key) = symbol {
                    bytes.extend_from_slice(&[4, pressed as u8, 0, 0]);
                    bytes.extend_from_slice(&key.to_be_bytes());
                }
                return bytes;
            }
            InputEvent::MouseMotion { x, y } => {
                self.pos[..2].copy_from_slice(&(x as u16).to_be_bytes());
                self.pos[2..].copy_from_slice(&(y as u16).to_be_bytes());
            }
            InputEvent::MouseButton { button, pressed } => {
                // RFB buttons 6 and 7 scroll horizontally, unlike SPICE side buttons.
                if !(1..=3).contains(&button) {
                    return bytes;
                }
                let mask = button_mask(button) as u8;
                if pressed {
                    self.buttons |= mask;
                } else {
                    self.buttons &= !mask;
                }
            }
            InputEvent::MouseScroll { button } => wheel = button_mask(button) as u8,
            InputEvent::HorizontalScroll { right } => wheel = if right { 64 } else { 32 },
        }
        if wheel != 0 {
            bytes.extend_from_slice(&[5, self.buttons | wheel]);
            bytes.extend_from_slice(&self.pos);
        }
        bytes.extend_from_slice(&[5, self.buttons]);
        bytes.extend_from_slice(&self.pos);
        bytes
    }
}

#[rustfmt::skip]
fn keysym(code: u32, shift: bool) -> Option<u32> {
    let row = |start, normal: &[u8], shifted: &[u8]| {
        let chars = if shift { shifted } else { normal };
        u32::from(chars[(code - start) as usize])
    };
    Some(match code {
        0x02..=0x0d => row(2,b"1234567890-=",b"!@#$%^&*()_+"),
        0x10..=0x1b => row(0x10,b"qwertyuiop[]",b"QWERTYUIOP{}"),
        0x1e..=0x29 => row(0x1e,b"asdfghjkl;'`",b"ASDFGHJKL:\"~"),
        0x2b..=0x35 => row(0x2b,b"\\zxcvbnm,./",b"|ZXCVBNM<>?"),
        0x39 => 0x20, 0x01 => 0xff1b, 0x0e => 0xff08, 0x0f => 0xff09,
        0x1c => 0xff0d, 0x1d => 0xffe3, 0x2a => 0xffe1, 0x38 => 0xffe9,
        0x3a => 0xffe5, 0x46 => 0xff14, 0x37 => 0xffaa, 0x4e => 0xffab,
        0x3b..=0x44 => 0xffbe + code - 0x3b, 0x57..=0x58 => 0xffc8 + code - 0x57,
        0x64..=0x6e => 0xffca + code - 0x64, 0x76 => 0xffd5,
        0xe047 => 0xff50, 0xe04b => 0xff51, 0xe048 => 0xff52,
        0xe04d => 0xff53, 0xe050 => 0xff54, 0xe049 => 0xff55,
        0xe051 => 0xff56, 0xe04f => 0xff57, 0xe052 => 0xff63,
        0xe053 => 0xffff, 0xe05b => 0xffeb, 0xe05d => 0xff67,
        _ => return None,
    })
}
