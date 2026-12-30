use niri_config::Config;
use smithay::backend::input::{InputEvent, InputTime, KeyState, Keycode};
use smithay::utils::Point;
use wayland_client::protocol::wl_pointer::ButtonState;

use super::pointer_constraints::{keyboard_focus, map_window};
use super::test_input_backend::{TestInputBackend, TestKeyboardKeyEvent};
use super::Fixture;

pub(super) fn key(f: &mut Fixture, evdev: u32, state: KeyState) {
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

#[test]
fn view_lock_pins_view_until_unlocked() {
    let mut f = Fixture::new();
    f.add_output(1, (1280, 720));
    let id = f.add_client();
    for title in ["first", "second", "third"] {
        map_window(&mut f, id, title, (800, 600));
    }
    let pos = |f: &mut Fixture| {
        f.niri()
            .layout
            .active_workspace()
            .unwrap()
            .scrolling()
            .target_view_pos()
    };
    let start = pos(&mut f);
    assert!(f.niri().layout.lock_view_lock());
    assert!(!f.niri().layout.lock_view_lock());
    f.niri().layout.focus_column_first();
    f.double_roundtrip(id);
    f.niri_complete_animations();
    assert_eq!(pos(&mut f), start);
    assert_eq!(
        f.niri()
            .layout
            .active_workspace()
            .unwrap()
            .scrolling()
            .active_column_idx(),
        0
    );
    assert!(f.niri().layout.unlock_view_lock());
    assert!(!f.niri().layout.unlock_view_lock());
    f.niri().layout.focus_right();
    f.niri().layout.focus_column_first();
    f.niri_complete_animations();
    assert!(pos(&mut f) < start);
}

#[test]
fn overview_velocity_only_when_requested() {
    use std::time::Duration;
    for (touchpad, project) in [(false, false), (false, true), (true, true)] {
        let mut f = Fixture::new();
        f.add_output(1, (1280, 720));
        let id = f.add_client();
        map_window(&mut f, id, "first", (640, 600));
        f.niri().layout.open_overview();
        f.niri_complete_animations();
        let output = f.niri_output(1);
        let layout = &mut f.niri().layout;
        layout.workspace_switch_gesture_begin(&output, touchpad, project);
        let now = f.niri().clock.now_unadjusted();
        let layout = &mut f.niri().layout;
        for t in [5, 0] {
            layout
                .workspace_switch_gesture_update(25., now - Duration::from_millis(t), touchpad)
                .unwrap();
        }
        layout.workspace_switch_gesture_end(Some(touchpad)).unwrap();
        assert_eq!(
            layout.active_monitor_ref().unwrap().active_workspace_idx(),
            usize::from(project)
        );
    }
}

#[test]
fn open_maximized_only_if_alone() {
    let mut f = Fixture::with_config(
        Config::parse_mem("window-rule { open-maximized-if-alone true; }").unwrap(),
    );
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let first = map_window(&mut f, id, "first", (1888, 1048));
    let second = map_window(&mut f, id, "second", (936, 1048));
    let w1 = f.client(id).window(&first).configures_received[0].1.size.0;
    let w2 = f.client(id).window(&second).configures_received[0].1.size.0;
    assert!(w1 > 1800 && w2 < 1200, "{w1} vs {w2}");
}

#[test]
fn maximized_column_keeps_full_width_after_unmaximize() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let win = map_window(&mut f, id, "first", (936, 1048));
    let w = f.client(id).window(&win);
    w.set_maximized();
    w.commit();
    f.double_roundtrip(id);
    let w = f.client(id).window(&win);
    w.set_size(1920, 1080);
    w.ack_last_and_commit();
    f.double_roundtrip(id);
    let w = f.client(id).window(&win);
    w.unset_maximized();
    w.commit();
    f.double_roundtrip(id);
    let w = f.client(id).window(&win);
    let size = w.configures_received.last().unwrap().1.size;
    assert!(size.0 > 1800 && size.0 < 1920, "{size:?}");
}

fn screenshot_rect(f: &mut Fixture) -> (i32, i32, i32, i32) {
    use crate::ui::screenshot_ui::{rect_from_corner_points, ScreenshotUi};
    let ScreenshotUi::Open {
        selection: (_, a, b),
        ..
    } = &f.niri().screenshot_ui
    else {
        panic!("closed")
    };
    let rect = rect_from_corner_points(*a, *b);
    (rect.loc.x, rect.loc.y, rect.size.w, rect.size.h)
}

#[test]
fn screenshot_reverse_move_resize_fullscreen_toggle_cancel() {
    use crate::ui::screenshot_ui::ScreenshotUi;
    let mut f = Fixture::new();
    f.niri_state().backend.headless().add_renderer().unwrap();
    f.add_output(1, (1280, 720));
    let id = f.add_client();
    let vp = f.client(id).state.virtual_pointer();
    f.niri_state()
        .open_screenshot_ui(false, false, None, String::new());
    let drag = |f: &mut Fixture, from: (f64, f64), delta: (f64, f64)| {
        f.niri_state().move_cursor(Point::from(from));
        vp.button(1, 0x110, ButtonState::Pressed);
        vp.motion(2, delta.0, delta.1);
        vp.button(3, 0x110, ButtonState::Released);
        vp.frame();
        f.double_roundtrip(id);
    };
    drag(&mut f, (400., 300.), (-200., -100.));
    assert_eq!(screenshot_rect(&mut f), (200, 200, 201, 101));
    key(&mut f, 42, KeyState::Pressed);
    drag(&mut f, (250., 250.), (10., 20.));
    key(&mut f, 42, KeyState::Released);
    assert_eq!(screenshot_rect(&mut f), (210, 220, 201, 101));
    key(&mut f, 29, KeyState::Pressed);
    drag(&mut f, (410., 320.), (20., 30.));
    key(&mut f, 29, KeyState::Released);
    assert_eq!(screenshot_rect(&mut f), (210, 220, 221, 131));
    vp.button(4, 0x112, ButtonState::Pressed);
    vp.button(5, 0x112, ButtonState::Released);
    vp.frame();
    f.double_roundtrip(id);
    assert_eq!(screenshot_rect(&mut f), (0, 0, 1280, 720));
    key(&mut f, 20, KeyState::Pressed);
    key(&mut f, 20, KeyState::Released);
    assert!(matches!(
        f.niri().screenshot_ui,
        ScreenshotUi::Open {
            show_pointer: true,
            ..
        }
    ));
    key(&mut f, 15, KeyState::Pressed);
    key(&mut f, 15, KeyState::Released);
    assert!(!f.niri().screenshot_ui.is_open());
}

#[test]
fn force_render_delivers_offscreen_frames_only_for_matching_rules() {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use super::client::SyncData;
    let config = Config::parse_mem(
        r#"
        window-rule {
            match title="^uncapped$"
            force-render true
        }
        window-rule {
            match title="^capped$"
            force-render true
            force-render-fps 60
        }
    "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    let state = f.niri_state();
    state
        .backend
        .headless()
        .add_test_output(&mut state.niri, 1, (1280, 720), false);
    let output = f.niri_output(1);
    let id = f.add_client();
    let surfaces =
        ["normal", "uncapped", "capped"].map(|name| map_window(&mut f, id, name, (300, 300)));
    for surface in &surfaces {
        f.client(id).window(surface).ack_last_and_commit();
    }
    f.double_roundtrip(id);
    f.niri_complete_animations();
    // Drain upstream's mandatory configure callbacks before asking for new frames.
    f.niri().send_frame_callbacks(&output, true);
    f.niri()
        .output_state
        .get_mut(&output)
        .unwrap()
        .frame_callback_sequence += 1;
    let [normal, uncapped, capped] = surfaces.map(|surface| {
        let done = Arc::new(SyncData::default());
        surface.frame(&f.client(id).qh, done.clone());
        surface.commit();
        f.double_roundtrip(id);
        done
    });
    f.niri()
        .output_state
        .get_mut(&output)
        .unwrap()
        .frame_callback_sequence += 1;
    // A headless output hasn't selected a primary scanout for any window.
    f.niri().send_frame_callbacks(&output, true);
    f.double_roundtrip(id);
    assert!(uncapped.done.load(Ordering::Relaxed));
    assert!(!normal.done.load(Ordering::Relaxed));
    assert!(!capped.done.load(Ordering::Relaxed));
    // Wait one 60 Hz interval after the initial configure callback.
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(f.niri().send_throttle_frame_callbacks(), 60.);
    f.double_roundtrip(id);
    assert!(capped.done.load(Ordering::Relaxed));
    assert!(!normal.done.load(Ordering::Relaxed));
}

#[test]
fn mru_fullscreen_game_and_browser_roundtrips() {
    use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_toplevel;
    let config = Config::parse_mem(
        r#"
        recent-windows {
            binds {
                Alt+Tab { next-window scope="output"; }
            }
            debounce-ms 1000
            open-delay-ms 100
        }
    "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    map_window(&mut f, id, "unrelated", (400, 300));
    let browser = map_window(&mut f, id, "browser", (800, 600));
    let game = map_window(&mut f, id, "game", (1920, 1080));
    let window = f.client(id).window(&game);
    window.set_fullscreen(None);
    window.commit();
    f.double_roundtrip(id);
    f.client(id).window(&game).ack_last_and_commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();
    for index in 0..20 {
        key(&mut f, 56, KeyState::Pressed);
        key(&mut f, 15, KeyState::Pressed);
        key(&mut f, 15, KeyState::Released);
        key(&mut f, 56, KeyState::Released);
        f.double_roundtrip(id);
        f.niri_complete_animations();
        f.double_roundtrip(id);
        let expected = if index % 2 == 0 { &browser } else { &game };
        assert_eq!(
            keyboard_focus(&mut f, id).as_ref(),
            Some(expected),
            "switch {index}"
        );
        let window = f.client(id).window(&game);
        let (_, cfg) = window.configures_received.last().unwrap();
        assert!(
            cfg.states.contains(&xdg_toplevel::State::Fullscreen),
            "{cfg:?}"
        );
        assert_eq!(cfg.size, (1920, 1080));
        window.ack_last_and_commit();
    }
}

#[test]
fn floating_window_center_at_fractional_scale() {
    use serde_json::json;
    for scale in [1.5, 1.75] {
        let config = Config::parse_mem(&format!(
            r#"
            output "headless-1" {{ scale {scale}; }}
            window-rule {{ open-floating true; }}
        "#
        ))
        .unwrap();
        let mut f = Fixture::with_config(config);
        f.add_output(1, (2560, 1600));
        let output = f.niri_output(1);
        assert_eq!(output.current_scale().fractional_scale(), scale);
        let id = f.add_client();
        map_window(&mut f, id, "float", (501, 401));
        f.double_roundtrip(id);
        let reply = super::pointer_constraints::ipc(&mut f, json!("Windows"));
        let layout = &reply["Ok"]["Windows"][0]["layout"];
        for (axis, physical) in [2560., 1600.].into_iter().enumerate() {
            let center = layout["tile_pos_in_workspace_view"][axis].as_f64().unwrap()
                + layout["window_offset_in_tile"][axis].as_f64().unwrap()
                + layout["window_size"][axis].as_f64().unwrap() / 2.;
            assert!(
                (center * scale - physical / 2.).abs() <= 1.,
                "{scale} {layout}"
            );
        }
    }
}

#[test]
fn zoom_screenshot_keeps_source_pixels_outside_the_viewport() {
    use niri_config::ZoomMovementMode;
    let config = Config::parse_mem(
        r#"
        hotkey-overlay { skip-at-startup; }
        output "headless-1" { scale 1.5; }
        window-rule { open-floating true; }
    "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.niri_state().backend.headless().add_renderer().unwrap();
    f.add_output(1, (1200, 900));
    let output = f.niri_output(1);
    let id = f.add_client();
    let surface = map_window(&mut f, id, "red", (200, 160));
    let window = f.client(id).window(&surface);
    let red = window
        .spbm
        .create_u32_rgba_buffer(u32::MAX, 0, 0, u32::MAX, &window.qh, ());
    surface.attach(Some(&red), 0, 0);
    surface.commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();
    f.niri().layout.set_zoom_level(
        &output,
        3.,
        Point::from((0., 0.)),
        &ZoomMovementMode::CursorFollow,
        false,
    );
    f.niri_complete_animations();
    f.niri_state()
        .open_screenshot_ui(false, false, None, String::new());
    f.niri().screenshot_ui.select_full_screen(output);
    let state = f.niri_state();
    let (size, pixels) = state
        .backend
        .with_primary_renderer(|renderer| {
            state
                .niri
                .screenshot_ui
                .capture(renderer, true, 3., Point::from((0., 0.)))
                .unwrap()
        })
        .unwrap();
    assert_eq!((size.w, size.h), (1200, 900));
    let pixel = |x: usize, y: usize| {
        let i = 4 * (y * 1200 + x);
        &pixels[i..i + 4]
    };
    let (_, original) = state
        .backend
        .with_primary_renderer(|renderer| {
            state
                .niri
                .screenshot_ui
                .capture(renderer, false, 1., Point::from((0., 0.)))
                .unwrap()
        })
        .unwrap();
    assert!(
        original == pixels,
        "zoom altered the captured source pixels"
    );
    // The red floating window is centered beyond the visible top-left third.
    assert_eq!(pixel(600, 450), &[255, 0, 0, 255]);
    assert_ne!(pixel(200, 150), pixel(600, 450));
    assert_ne!(pixel(900, 450), pixel(600, 450));
    key(&mut f, 1, KeyState::Pressed);
    assert!(!f.niri().screenshot_ui.is_open());
}
