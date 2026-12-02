//! Translation from winit input to Servo input events.
//!
//! winit and `keyboard-types` both follow the W3C UI Events naming for keys and codes, so
//! named keys and physical codes are converted through their canonical names.

use std::str::FromStr;

use keyboard_types::{Code, Key, KeyState, Location, Modifiers, NamedKey};
use servo::KeyboardEvent;
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key as WKey, KeyLocation, ModifiersState, NamedKey as WNamed, PhysicalKey};

pub fn modifiers(state: ModifiersState) -> Modifiers {
    let mut m = Modifiers::empty();
    m.set(Modifiers::SHIFT, state.shift_key());
    m.set(Modifiers::CONTROL, state.control_key());
    m.set(Modifiers::ALT, state.alt_key());
    m.set(Modifiers::META, state.super_key());
    m
}

fn key(event: &KeyEvent) -> Key {
    match &event.logical_key {
        WKey::Character(c) => Key::Character(c.to_string()),
        WKey::Named(WNamed::Space) => Key::Character(" ".into()),
        WKey::Named(named) => {
            let name = format!("{named:?}");
            NamedKey::from_str(&name).map(Key::Named).unwrap_or(Key::Named(NamedKey::Unidentified))
        },
        _ => Key::Named(NamedKey::Unidentified),
    }
}

fn code(event: &KeyEvent) -> Code {
    match event.physical_key {
        PhysicalKey::Code(c) => Code::from_str(&format!("{c:?}")).unwrap_or(Code::Unidentified),
        PhysicalKey::Unidentified(_) => Code::Unidentified,
    }
}

fn location(event: &KeyEvent) -> Location {
    match event.location {
        KeyLocation::Standard => Location::Standard,
        KeyLocation::Left => Location::Left,
        KeyLocation::Right => Location::Right,
        KeyLocation::Numpad => Location::Numpad,
    }
}

pub fn keyboard_event(event: &KeyEvent, mods: ModifiersState) -> KeyboardEvent {
    let state = match event.state {
        ElementState::Pressed => KeyState::Down,
        ElementState::Released => KeyState::Up,
    };
    KeyboardEvent::new_without_event(
        state,
        key(event),
        code(event),
        location(event),
        modifiers(mods),
        event.repeat,
        false,
    )
}

/// The platform's primary shortcut modifier (⌘ on macOS, Ctrl elsewhere).
pub fn primary(mods: ModifiersState) -> bool {
    if cfg!(target_os = "macos") { mods.super_key() } else { mods.control_key() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        assert_eq!(NamedKey::from_str(&format!("{:?}", WNamed::Enter)).unwrap(), NamedKey::Enter);
        assert_eq!(NamedKey::from_str(&format!("{:?}", WNamed::ArrowLeft)).unwrap(), NamedKey::ArrowLeft);
        assert_eq!(
            Code::from_str(&format!("{:?}", winit::keyboard::KeyCode::KeyA)).unwrap(),
            Code::KeyA
        );
        assert_eq!(
            Code::from_str(&format!("{:?}", winit::keyboard::KeyCode::Backspace)).unwrap(),
            Code::Backspace
        );
    }
}
