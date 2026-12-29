use niri_config::Config;
use smithay::backend::input::{InputEvent, InputTime, KeyState, Keycode};
use smithay::utils::Point;
use wayland_client::protocol::wl_pointer::ButtonState;

use super::pointer_constraints::{keyboard_focus, map_window};
use super::test_input_backend::{TestInputBackend, TestKeyboardKeyEvent};
use super::Fixture;

fn key(f: &mut Fixture, evdev: u32, state: KeyState) {
    f.niri_state()
        .process_input_event(InputEvent::<TestInputBackend>::Keyboard {
            event: TestKeyboardKeyEvent {
                time: InputTime::now(),
                code: Keycode::new(evdev + 8),
                state,
                count: 1,
            },
        });
}

fn mru(click: bool) {
    let config = Config::parse_mem(
        r#"
        recent-windows {
            open-delay-ms 0
            binds {
                Alt+Tab { next-window scope="output"; }
            }
        }
    "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    for name in ["a", "b", "c"] {
        map_window(&mut f, id, name, (480, 480));
    }
    let vp = f.client(id).state.virtual_pointer();
    key(&mut f, 56, KeyState::Pressed);
    key(&mut f, 15, KeyState::Pressed);
    key(&mut f, 15, KeyState::Released);
    f.double_roundtrip(id);
    f.niri_complete_animations();
    let target = f.niri().window_mru_ui.current_window_id().unwrap();
    let (x, other) = (0..1920)
        .step_by(10)
        .find_map(|x| {
            let pos = Point::from((x as f64, 540.));
            let item = f.niri().window_mru_ui.thumbnail_at(pos)?;
            (item != target).then_some((x, item))
        })
        .unwrap();
    f.niri_state().move_cursor(Point::from((1., 540.)));
    vp.motion(0, x as f64 - 1., 0.);
    vp.frame();
    f.double_roundtrip(id);
    if click {
        vp.button(1, 0x110, ButtonState::Pressed);
        vp.button(2, 0x110, ButtonState::Released);
        vp.frame();
        f.double_roundtrip(id);
    }
    key(&mut f, 56, KeyState::Released);
    f.double_roundtrip(id);
    assert!(!f.niri().window_mru_ui.is_open());
    assert_eq!(
        f.niri().layout.focus().unwrap().id(),
        if click { other } else { target }
    );
}
#[test]
fn mru_motion_preserves_keyboard_selection() {
    mru(false);
}
#[test]
fn mru_click_selects_thumbnail() {
    mru(true);
}

fn region_hole(background: bool) {
    let config = Config::parse_mem(&format!(
        r#"
        layout {{
            border {{ on; }}
        }}
        window-rule {{
            match title="^overlay$"
            open-floating true
            draw-border-with-background {background}
        }}
    "#
    ))
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let game = map_window(&mut f, id, "game", (1920, 1080));
    let overlay = map_window(&mut f, id, "overlay", (300, 200));
    let client = f.client(id);
    let region = client
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.qh, ());
    region.add(0, 0, 100, 200);
    overlay.set_input_region(Some(&region));
    overlay.commit();
    region.destroy();
    let vp = client.state.virtual_pointer();
    f.double_roundtrip(id);
    for (x, expected) in [
        (960., if background { &overlay } else { &game }),
        (860., &overlay),
    ] {
        f.niri_state().move_cursor(Point::from((x, 540.)));
        vp.button(1, 0x110, ButtonState::Pressed);
        vp.button(2, 0x110, ButtonState::Released);
        vp.frame();
        f.double_roundtrip(id);
        assert_eq!(keyboard_focus(&mut f, id).as_ref(), Some(expected));
    }
}
#[test]
fn click_through_region_hole() {
    region_hole(false);
}
#[test]
fn solid_background_blocks_region_hole() {
    region_hole(true);
}
