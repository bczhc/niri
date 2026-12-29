use smithay::backend::input::{InputEvent, InputTime, KeyState, Keycode};
use wayland_client::protocol::wl_pointer;

use super::test_input_backend::{TestInputBackend, TestKeyboardKeyEvent};
use super::Fixture;

fn power_off(f: &mut Fixture) {
    let state = f.niri_state();
    state.niri.deactivate_monitors(&mut state.backend);
    assert!(!state.niri.monitors_active);
}

fn key(f: &mut Fixture, evdev: u32, state: KeyState) {
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::Keyboard {
            event: TestKeyboardKeyEvent {
                time: InputTime::from_micros(0),
                code: Keycode::new(evdev + 8),
                state,
                count: 1,
            },
        });
}

#[test]
fn keyboard_wake_range() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    for (code, wakes) in [
        (1, true),   // Esc
        (30, true),  // A
        (111, true), // Delete
        (112, false),
        (115, false), // Volume up
        (125, false), // Left Meta
        (0, false),   // Reserved
    ] {
        power_off(&mut f);
        key(&mut f, code, KeyState::Pressed);
        assert_eq!(f.niri().monitors_active, wakes, "evdev {code}");
        key(&mut f, code, KeyState::Released);
    }
}

#[test]
fn release_after_power_off() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    key(&mut f, 30, KeyState::Pressed);
    power_off(&mut f);
    key(&mut f, 30, KeyState::Released);
    assert!(!f.niri().monitors_active);
    key(&mut f, 30, KeyState::Pressed);
    assert!(f.niri().monitors_active);
}

#[test]
fn pointer_does_not_wake() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let vp = f.client(id).state.virtual_pointer();
    power_off(&mut f);
    vp.motion(0, 30., 20.);
    vp.frame();
    f.double_roundtrip(id);
    assert!(!f.niri().monitors_active, "motion");
    vp.button(0, 0x110, wl_pointer::ButtonState::Pressed);
    vp.button(0, 0x110, wl_pointer::ButtonState::Released);
    vp.frame();
    f.double_roundtrip(id);
    assert!(!f.niri().monitors_active, "click");
    vp.axis(0, wl_pointer::Axis::VerticalScroll, 10.);
    vp.frame();
    f.double_roundtrip(id);
    assert!(!f.niri().monitors_active, "scroll");
    key(&mut f, 1, KeyState::Pressed);
    assert!(f.niri().monitors_active);
}
