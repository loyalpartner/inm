//! Translate ordered console input to RDP fast-path messages.
use crate::{scancode::*, session::InputEvent};
use ironrdp_pdu::input::{
    fast_path::{FastPathInputEvent as Event, KeyboardFlags},
    mouse::{MousePdu, PointerFlags},
    mouse_x::{MouseXPdu, PointerXFlags},
};
#[derive(Default)]
pub(super) struct Pointer {
    x: u16,
    y: u16,
}
impl Pointer {
    // Coalesce adjacent absolute motion only. Every button, wheel or key
    // transition is a boundary and must see the position preceding it.
    pub(super) fn batch(
        &mut self,
        events: impl Iterator<Item = InputEvent>,
    ) -> smallvec::SmallVec<[Event; 2]> {
        let mut result = smallvec::SmallVec::new();
        let mut motion = None;
        for event in events {
            if matches!(event, InputEvent::MouseMotion { .. }) {
                motion = Some(event);
                continue;
            }
            if let Some(last) = motion.take() {
                result.extend(self.translate(last));
            }
            result.extend(self.translate(event));
        }
        if let Some(last) = motion {
            result.extend(self.translate(last));
        }
        result
    }

    fn translate(&mut self, event: InputEvent) -> Option<Event> {
        let (flags, units) = match event {
            InputEvent::Shutdown => return None,
            InputEvent::KeyPress(code) | InputEvent::KeyRelease(code) => {
                let mut flags = KeyboardFlags::empty();
                flags.set(KeyboardFlags::EXTENDED, code >> 8 == 0xe0);
                flags.set(
                    KeyboardFlags::RELEASE,
                    matches!(event, InputEvent::KeyRelease(_)),
                );
                return Some(Event::KeyboardEvent(flags, code as u8));
            }
            InputEvent::MouseMotion { x, y } => {
                (self.x, self.y) = (x.try_into().ok()?, y.try_into().ok()?);
                (PointerFlags::MOVE, 0)
            }
            InputEvent::HorizontalScroll { right } => (
                PointerFlags::HORIZONTAL_WHEEL,
                if right { 120 } else { -120 },
            ),
            InputEvent::MouseScroll { button } => (
                PointerFlags::VERTICAL_WHEEL,
                if button == SPICE_BUTTON_WHEEL_UP {
                    120
                } else {
                    -120
                },
            ),
            InputEvent::MouseButton { button, pressed } => {
                let mut flags = match button {
                    SPICE_BUTTON_LEFT => PointerFlags::LEFT_BUTTON,
                    SPICE_BUTTON_MIDDLE => PointerFlags::MIDDLE_BUTTON_OR_WHEEL,
                    SPICE_BUTTON_RIGHT => PointerFlags::RIGHT_BUTTON,
                    SPICE_BUTTON_SIDE | SPICE_BUTTON_EXTRA => {
                        let mut flags = if button == SPICE_BUTTON_SIDE {
                            PointerXFlags::BUTTON1
                        } else {
                            PointerXFlags::BUTTON2
                        };
                        flags.set(PointerXFlags::DOWN, pressed);
                        return Some(Event::MouseEventEx(MouseXPdu {
                            flags,
                            x_position: self.x,
                            y_position: self.y,
                        }));
                    }
                    _ => return None,
                };
                flags.set(PointerFlags::DOWN, pressed);
                (flags, 0)
            }
        };
        Some(Event::MouseEvent(MousePdu {
            flags,
            number_of_wheel_rotation_units: units,
            x_position: self.x,
            y_position: self.y,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn motion_batch_respects_button_and_key_boundaries() {
        let mut pointer = Pointer::default();
        let movement = |x| InputEvent::MouseMotion { x, y: 51 };
        let button = |pressed| InputEvent::MouseButton {
            button: SPICE_BUTTON_LEFT,
            pressed,
        };
        let pdus = pointer.batch(
            [
                movement(1),
                movement(2),
                button(true),
                movement(3),
                movement(4),
                button(false),
                InputEvent::KeyRelease(0x1d),
                movement(5),
            ]
            .into_iter(),
        );
        assert_eq!(pdus.len(), 6);
        for (i, x) in [(0, 2), (1, 2), (2, 4), (3, 4), (5, 5)] {
            assert!(matches!(pdus[i], Event::MouseEvent(m) if m.x_position == x));
        }
        assert!(matches!(
            pdus[4],
            Event::KeyboardEvent(KeyboardFlags::RELEASE, 0x1d)
        ));
    }

    #[test]
    fn guest_input_uses_extended_codes_and_last_position() {
        let mut pointer = Pointer::default();
        assert_eq!(
            pointer.translate(InputEvent::KeyRelease(0xe053)),
            Some(Event::KeyboardEvent(
                KeyboardFlags::RELEASE | KeyboardFlags::EXTENDED,
                0x53
            ))
        );
        assert_eq!(
            pointer.translate(InputEvent::KeyPress(0x1d)),
            Some(Event::KeyboardEvent(KeyboardFlags::empty(), 0x1d))
        );
        pointer.translate(InputEvent::MouseMotion { x: 90, y: 151 });
        assert!(
            pointer
                .translate(InputEvent::MouseMotion { x: 5, y: -1 })
                .is_none()
        );
        for right in [true, false] {
            let Some(Event::MouseEvent(wheel)) =
                pointer.translate(InputEvent::HorizontalScroll { right })
            else {
                panic!()
            };
            assert_eq!(wheel.flags, PointerFlags::HORIZONTAL_WHEEL);
            assert_eq!(
                wheel.number_of_wheel_rotation_units,
                if right { 120 } else { -120 }
            );
            assert_eq!((wheel.x_position, wheel.y_position), (90, 151));
        }
        assert!(
            matches!(pointer.translate(InputEvent::MouseButton{button:SPICE_BUTTON_RIGHT,pressed:true}),Some(Event::MouseEvent(m)) if m.flags==PointerFlags::RIGHT_BUTTON|PointerFlags::DOWN && (m.x_position,m.y_position)==(90,151))
        );
        assert!(
            matches!(pointer.translate(InputEvent::MouseScroll{button:SPICE_BUTTON_WHEEL_DOWN}),Some(Event::MouseEvent(m)) if m.number_of_wheel_rotation_units== -120)
        );
    }
}
