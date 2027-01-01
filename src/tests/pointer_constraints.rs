use std::sync::{Arc, Mutex};

use niri_config::Config;
use smithay::reexports::wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1::{self, ZwpConfinedPointerV1},
    zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
    zwp_pointer_constraints_v1::Lifetime,
};
use smithay::utils::Point;
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle};

use super::client::{ClientId, State};
use super::Fixture;

wayland_client::delegate_noop!(State: WlRegion);

#[derive(Default)]
struct PointerLog {
    surface: Option<WlSurface>,
    presses: Vec<WlSurface>,
}

type Focus = Arc<Mutex<PointerLog>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConstraintEvent {
    Locked,
    Unlocked,
    Confined,
    Unconfined,
}

type ConstraintEvents = Arc<Mutex<Vec<ConstraintEvent>>>;

impl Dispatch<WlPointer, Focus> for State {
    fn event(
        _: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        focus: &Focus,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut log = focus.lock().unwrap();
        match event {
            wl_pointer::Event::Enter { surface, .. } => log.surface = Some(surface),
            wl_pointer::Event::Leave { .. } => log.surface = None,
            wl_pointer::Event::Button { state, .. }
                if state == wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed) =>
            {
                let surface = log.surface.clone().unwrap();
                log.presses.push(surface);
            }
            _ => (),
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, ConstraintEvents> for State {
    fn event(
        _: &mut Self,
        _: &ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        events: &ConstraintEvents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        events.lock().unwrap().push(match event {
            zwp_locked_pointer_v1::Event::Locked => ConstraintEvent::Locked,
            zwp_locked_pointer_v1::Event::Unlocked => ConstraintEvent::Unlocked,
            _ => unreachable!(),
        });
    }
}

impl Dispatch<ZwpConfinedPointerV1, ConstraintEvents> for State {
    fn event(
        _: &mut Self,
        _: &ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        events: &ConstraintEvents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        events.lock().unwrap().push(match event {
            zwp_confined_pointer_v1::Event::Confined => ConstraintEvent::Confined,
            zwp_confined_pointer_v1::Event::Unconfined => ConstraintEvent::Unconfined,
            _ => unreachable!(),
        });
    }
}

pub(super) fn map_window(
    f: &mut Fixture,
    id: ClientId,
    title: &str,
    size: (u16, u16),
) -> WlSurface {
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_title(title);
    if title == "game" {
        window.set_maximized();
    }
    window.commit();
    f.double_roundtrip(id);

    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.set_size(size.0, size.1);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();
    f.double_roundtrip(id);
    surface
}

pub(super) fn keyboard_focus(f: &mut Fixture, id: ClientId) -> Option<WlSurface> {
    let seat = f.client(id).state.seats.values().next().unwrap();
    seat.keyboard.as_ref().unwrap().surface.clone()
}

fn set_up() -> (Fixture, ClientId, WlSurface, WlSurface, WlPointer, Focus) {
    let config = Config::parse_mem(
        r#"
        window-rule {
            match title="^overlay$"
            open-floating true
            open-focused true
        }
    "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let game = map_window(&mut f, id, "game", (1920, 1080));
    let overlay = map_window(&mut f, id, "overlay", (300, 200));

    let client = f.client(id);
    let seat = client.state.seats.keys().next().unwrap();
    let focus = Focus::default();
    let pointer = seat.get_pointer(&client.qh, focus.clone());
    (f, id, game, overlay, pointer, focus)
}

// #4121: moving off a floating window must not hand mouse control to a game
// that cannot receive Esc. Check both early and late lock requests.
fn check_lock(request_before_enter: bool) {
    let (mut f, id, game, overlay, pointer, focus) = set_up();
    let client = f.client(id);
    let constraints = client.state.pointer_constraints.clone().unwrap();
    let qh = client.qh.clone();
    let events = ConstraintEvents::default();
    let request = || {
        constraints.lock_pointer(
            &game,
            &pointer,
            None,
            Lifetime::Persistent,
            &qh,
            events.clone(),
        )
    };

    f.niri_state().move_cursor(Point::from((960., 540.)));
    f.double_roundtrip(id);
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&overlay));
    assert_eq!(keyboard_focus(&mut f, id), Some(overlay.clone()));

    let mut lock = request_before_enter.then(request);
    f.double_roundtrip(id);
    assert!(events.lock().unwrap().is_empty());
    f.niri_state().move_cursor(Point::from((200., 200.)));
    f.double_roundtrip(id);
    if lock.is_none() {
        lock = Some(request());
        f.double_roundtrip(id);
    }
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    assert_eq!(keyboard_focus(&mut f, id), Some(overlay));
    let before = std::mem::take(&mut *events.lock().unwrap());

    // Positive control: the same persistent request must work once the game
    // has keyboard focus and receives motion.
    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id), Some(game.clone()));
    f.niri_state().move_cursor(Point::from((201., 200.)));
    f.double_roundtrip(id);
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    let after = std::mem::take(&mut *events.lock().unwrap());
    lock.unwrap().destroy();
    f.double_roundtrip(id);

    assert!(
        before.is_empty(),
        "game without keyboard focus: {before:?}, after focus: {after:?}"
    );
    assert!(
        matches!(after.as_slice(), [ConstraintEvent::Locked]),
        "focused game: {after:?}"
    );
}

#[test]
fn pending_lock_needs_keyboard_focus_on_pointer_enter() {
    check_lock(true);
}

#[test]
fn new_lock_needs_keyboard_focus_after_pointer_enter() {
    check_lock(false);
}

// #4430: keep the pointer over the game throughout a keyboard-only switch.
// A pointer leave would let Smithay do the unlocking and mask the regression.
fn check_focus_cycle(lifetime: Lifetime, confine: bool) {
    use ConstraintEvent::*;

    let (mut f, id, game, overlay, pointer, focus) = set_up();
    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    f.niri_state().move_cursor(Point::from((200., 200.)));
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id), Some(game.clone()));
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));

    let client = f.client(id);
    let constraints = client.state.pointer_constraints.as_ref().unwrap();
    let events = ConstraintEvents::default();
    let (on, off) = if confine {
        constraints.confine_pointer(&game, &pointer, None, lifetime, &client.qh, events.clone());
        (Confined, Unconfined)
    } else {
        constraints.lock_pointer(&game, &pointer, None, lifetime, &client.qh, events.clone());
        (Locked, Unlocked)
    };
    f.double_roundtrip(id);
    let take = || std::mem::take(&mut *events.lock().unwrap());
    let initial = take();
    f.niri().layout.focus_floating();
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id), Some(overlay));
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    let away = take();

    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id), Some(game.clone()));
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    let back = take();
    f.niri_state().move_cursor(Point::from((201., 200.)));
    f.double_roundtrip(id);
    let moved = take();

    let resumed = if lifetime == Lifetime::Persistent {
        vec![on]
    } else {
        vec![]
    };
    assert_eq!(
        [initial, away, back, moved],
        [vec![on], vec![off], resumed, vec![]]
    );
}

#[test]
fn persistent_lock_follows_keyboard_focus() {
    check_focus_cycle(Lifetime::Persistent, false);
}

#[test]
fn oneshot_lock_ends_on_keyboard_focus_loss() {
    check_focus_cycle(Lifetime::Oneshot, false);
}

#[test]
fn persistent_confine_follows_keyboard_focus() {
    check_focus_cycle(Lifetime::Persistent, true);
}

#[test]
fn oneshot_confine_ends_on_keyboard_focus_loss() {
    check_focus_cycle(Lifetime::Oneshot, true);
}

// #3729: a hint inside the floating window must not steal focus during play.
// It should only be applied on a voluntary unlock.
fn check_hint(change_focus: bool) {
    let (mut f, id, game, overlay, pointer, focus) = set_up();
    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    let start = Point::from((200., 200.));
    f.niri_state().move_cursor(start);
    f.double_roundtrip(id);
    let client = f.client(id);
    let events = ConstraintEvents::default();
    let lock = client
        .state
        .pointer_constraints
        .as_ref()
        .unwrap()
        .lock_pointer(
            &game,
            &pointer,
            None,
            Lifetime::Persistent,
            &client.qh,
            events.clone(),
        );
    f.double_roundtrip(id);
    assert!(matches!(
        events.lock().unwrap().as_slice(),
        [ConstraintEvent::Locked]
    ));
    lock.set_cursor_position_hint(960., 540.);
    game.commit();
    f.double_roundtrip(id);
    let handle = f.niri().seat.get_pointer().unwrap();
    assert_eq!(handle.current_location(), start);
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    assert_eq!(events.lock().unwrap().len(), 1);
    if change_focus {
        f.niri().layout.focus_floating();
        f.double_roundtrip(id);
        assert_eq!(keyboard_focus(&mut f, id), Some(overlay.clone()));
        assert_eq!(handle.current_location(), start);
    }
    lock.destroy();
    f.double_roundtrip(id);
    f.niri_state().refresh_pointer_contents();
    f.double_roundtrip(id);
    if change_focus {
        assert_eq!(handle.current_location(), start);
        assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    } else {
        assert_ne!(handle.current_location(), start);
        assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&overlay));
    }
}

#[test]
fn hint_waits_for_voluntary_unlock() {
    check_hint(false);
}

#[test]
fn focus_loss_discards_pending_hint() {
    check_hint(true);
}

#[test]
fn inactive_game_cannot_consume_another_windows_hint() {
    let (mut f, id, game, overlay, pointer, focus) = set_up();
    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    f.niri_state().move_cursor(Point::from((200., 200.)));
    f.double_roundtrip(id);
    let client = f.client(id);
    let manager = client.state.pointer_constraints.clone().unwrap();
    let qh = client.qh.clone();
    let lock = |surface| {
        manager.lock_pointer(
            surface,
            &pointer,
            None,
            Lifetime::Persistent,
            &qh,
            ConstraintEvents::default(),
        )
    };
    let first = lock(&game);
    f.double_roundtrip(id);
    f.niri().layout.focus_floating();
    f.double_roundtrip(id);
    let center = Point::from((960., 540.));
    f.niri_state().move_cursor(center);
    f.double_roundtrip(id);
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&overlay));
    let second = lock(&overlay);
    f.double_roundtrip(id);
    second.set_cursor_position_hint(50., 50.);
    overlay.commit();
    f.double_roundtrip(id);
    let handle = f.niri().seat.get_pointer().unwrap();
    assert_eq!(handle.current_location(), center);
    first.destroy();
    f.double_roundtrip(id);
    assert_eq!(handle.current_location(), center);
    second.destroy();
    f.double_roundtrip(id);
    assert_ne!(handle.current_location(), center);
}

// A persistent request must not trap the pointer outside its region when the
// game regains focus. The client may change that region while unfocused.
#[test]
fn focus_return_respects_updated_constraint_region() {
    let (mut f, id, game, overlay, pointer, focus) = set_up();
    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    let start = Point::from((200., 200.));
    f.niri_state().move_cursor(start);
    f.double_roundtrip(id);
    let client = f.client(id);
    let events = ConstraintEvents::default();
    let lock = client
        .state
        .pointer_constraints
        .as_ref()
        .unwrap()
        .lock_pointer(
            &game,
            &pointer,
            None,
            Lifetime::Persistent,
            &client.qh,
            events.clone(),
        );
    f.double_roundtrip(id);
    f.niri().layout.focus_floating();
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id), Some(overlay));
    let client = f.client(id);
    let region = client
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.qh, ());
    region.add(300, 300, 200, 200);
    lock.set_region(Some(&region));
    region.destroy();
    game.commit();
    f.double_roundtrip(id);
    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id), Some(game.clone()));
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    assert_eq!(
        f.niri().seat.get_pointer().unwrap().current_location(),
        start
    );
    let take = || std::mem::take(&mut *events.lock().unwrap());
    assert_eq!(take(), [ConstraintEvent::Locked, ConstraintEvent::Unlocked]);
    f.niri_state().move_cursor(Point::from((400., 400.)));
    f.double_roundtrip(id);
    assert_eq!(take(), [ConstraintEvent::Locked]);
}

fn add_notification(f: &mut Fixture, id: ClientId) -> WlSurface {
    use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
    use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;

    use super::client::{LayerConfigureProps, LayerMargin};

    let layer = f
        .client(id)
        .create_layer(None, Layer::Overlay, "notification");
    let surface = layer.surface.clone();
    layer.set_configure_props(LayerConfigureProps {
        size: Some((300, 200)),
        anchor: Some(Anchor::Left | Anchor::Top),
        margin: Some(LayerMargin {
            left: 810,
            top: 140,
            ..Default::default()
        }),
        ..Default::default()
    });
    layer.commit();
    f.roundtrip(id);
    let layer = f.client(id).layer(&surface);
    layer.attach_new_buffer();
    layer.set_size(300, 200);
    layer.ack_last_and_commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();
    f.double_roundtrip(id);
    surface
}

// #4487: Wine can implement ClipCursor with a one-pixel region. A point in
// the second half of that pixel still belongs to it, not its neighbour.
#[test]
fn single_pixel_confine_at_fractional_position() {
    let (mut f, id, game, _overlay, pointer, focus) = set_up();
    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    let start = Point::from((200.875, 200.625));
    f.niri_state().move_cursor(start);
    f.double_roundtrip(id);
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    let origin = f.niri().pointer_contents.surface.as_ref().unwrap().1;
    let local = start - origin;
    let client = f.client(id);
    let vp = client.state.virtual_pointer();
    let constraints = client.state.pointer_constraints.clone().unwrap();
    let compositor = client.state.compositor.clone().unwrap();
    let qh = client.qh.clone();

    for offset in [1, 0] {
        let region = compositor.create_region(&qh, ());
        region.add(
            local.x.floor() as i32 + offset,
            local.y.floor() as i32 + offset,
            1,
            1,
        );
        let events = ConstraintEvents::default();
        let confine = constraints.confine_pointer(
            &game,
            &pointer,
            Some(&region),
            Lifetime::Persistent,
            &qh,
            events.clone(),
        );
        region.destroy();
        f.double_roundtrip(id);
        if offset == 1 {
            assert!(events.lock().unwrap().is_empty());
        } else {
            assert_eq!(*events.lock().unwrap(), [ConstraintEvent::Confined]);
            let handle = f.niri().seat.get_pointer().unwrap();
            vp.motion(0, 0.25, 0.);
            vp.frame();
            f.double_roundtrip(id);
            assert_eq!(handle.current_location(), start);
        }
        confine.destroy();
        f.double_roundtrip(id);
    }
}

// #4192: confine movement to the game's input area, not its unobscured pixels.
fn check_overlay(notification: bool) {
    use wl_pointer::ButtonState;

    let (mut f, id, game, floating, pointer, focus) = set_up();
    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    let (overlay, y) = if notification {
        (add_notification(&mut f, id), 240.)
    } else {
        (floating, 540.)
    };
    f.niri_state().move_cursor(Point::from((780., y)));
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id), Some(game.clone()));
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    let client = f.client(id);
    let events = ConstraintEvents::default();
    let vp = client.state.virtual_pointer();
    let region = client
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.qh, ());
    region.add(700, 100, 500, 600);
    let confine = client
        .state
        .pointer_constraints
        .as_ref()
        .unwrap()
        .confine_pointer(
            &game,
            &pointer,
            Some(&region),
            Lifetime::Persistent,
            &client.qh,
            events.clone(),
        );
    region.destroy();
    f.double_roundtrip(id);
    let handle = f.niri().seat.get_pointer().unwrap();
    let step = |f: &mut Fixture, dx: f64, dy: f64| {
        vp.motion(0, dx, dy);
        vp.frame();
        f.double_roundtrip(id);
        handle.current_location()
    };
    assert_ipc_constraints(&mut f, false, true);
    // Cross the edge in small increments so we cannot jump over the obstruction.
    for x in (790..=960).step_by(10) {
        assert_eq!(step(&mut f, 10., 0.), Point::from((x as f64, y)));
    }
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&overlay));
    assert_eq!(keyboard_focus(&mut f, id), Some(game.clone()));
    // #4192: IPC follows pointer focus even though the game's bounds still apply.
    assert_ipc_constraints(&mut f, false, false);
    // The overlay should not be an escape hatch out of the parent's region.
    assert_eq!(step(&mut f, 400., 0.), Point::from((960., y)));
    assert_eq!(step(&mut f, 180., 0.), Point::from((1140., y)));
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    assert_ipc_constraints(&mut f, false, true);
    use ConstraintEvent::{Confined, Unconfined};
    assert_eq!(*events.lock().unwrap(), [Confined, Unconfined, Confined]);
    assert_eq!(step(&mut f, -180., 0.), Point::from((960., y)));
    for state in [ButtonState::Pressed, ButtonState::Released] {
        vp.button(0, 0x110, state);
        vp.frame();
        f.double_roundtrip(id);
    }
    assert_eq!(focus.lock().unwrap().presses, [overlay.clone()]);
    if !notification {
        assert_eq!(keyboard_focus(&mut f, id), Some(overlay));
        // A real keyboard-focus change releases the old game's bounds.
        assert_eq!(step(&mut f, 400., 0.), Point::from((1360., y)));
    }
    confine.destroy();
    f.double_roundtrip(id);
    if notification {
        assert_eq!(step(&mut f, 400., 0.), Point::from((1360., y)));
    }
}

#[test]
fn confine_across_floating_window() {
    check_overlay(false);
}

#[test]
fn confine_across_notification() {
    check_overlay(true);
}

// A separate shell client may map and dismiss a notification under a
// stationary pointer. The game's surface input region still bounds movement
// when the confine request does not specify a smaller region.
#[test]
fn notification_appearing_under_confined_pointer() {
    use ConstraintEvent::{Confined, Unconfined};

    let (mut f, id, game, _, pointer, game_focus) = set_up();
    let shell_id = f.add_client();
    let shell = f.client(shell_id);
    let shell_focus = Focus::default();
    let seat = shell.state.seats.keys().next().unwrap();
    let _shell_pointer = seat.get_pointer(&shell.qh, shell_focus.clone());
    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    let client = f.client(id);
    let area = client
        .state
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&client.qh, ());
    area.add(700, 100, 350, 400);
    game.set_input_region(Some(&area));
    game.commit();
    area.destroy();
    f.double_roundtrip(id);
    let center = Point::from((960., 240.));
    f.niri_state().move_cursor(center);
    f.double_roundtrip(id);
    let client = f.client(id);
    let vp = client.state.virtual_pointer();
    let events = ConstraintEvents::default();
    let confine = client
        .state
        .pointer_constraints
        .as_ref()
        .unwrap()
        .confine_pointer(
            &game,
            &pointer,
            None,
            Lifetime::Persistent,
            &client.qh,
            events.clone(),
        );
    f.double_roundtrip(id);
    assert_eq!(*events.lock().unwrap(), [Confined]);

    let notification = add_notification(&mut f, shell_id);
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id), Some(game.clone()));
    assert!(game_focus.lock().unwrap().surface.is_none());
    assert_eq!(
        shell_focus.lock().unwrap().surface.as_ref(),
        Some(&notification)
    );
    let handle = f.niri().seat.get_pointer().unwrap();

    // This point is still in the notification, but outside the game's input area.
    vp.motion(0, 120., 0.);
    vp.frame();
    f.double_roundtrip(id);
    assert_eq!(handle.current_location(), center);
    vp.motion(0, 10., 10.);
    vp.frame();
    f.double_roundtrip(id);
    assert_eq!(handle.current_location(), Point::from((970., 250.)));

    let layer = f.client(shell_id).layer(&notification);
    layer.attach_null();
    layer.commit();
    f.double_roundtrip(shell_id);
    f.double_roundtrip(id);
    assert_eq!(game_focus.lock().unwrap().surface.as_ref(), Some(&game));
    assert!(shell_focus.lock().unwrap().surface.is_none());
    assert_eq!(*events.lock().unwrap(), [Confined, Unconfined, Confined]);
    confine.destroy();
    f.double_roundtrip(id);
}

fn setup_passthrough() -> (Fixture, ClientId, WlSurface) {
    let config = Config::parse_mem(
        r#"
        window-rule {
            match title="^Open Orpheus Desktop Pet$"
            float-above-fullscreen true
            input-passthrough true
            open-focused true
        }
        window-rule {
            match title="^overlay$"
            open-floating true
            open-focused true
        }
        "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let game = map_window(&mut f, id, "game", (1920, 1080));

    // Fixed-size toplevels should float without an explicit open-floating rule.
    let pet = f.client(id).create_window();
    let surface = pet.surface.clone();
    pet.set_title("Open Orpheus Desktop Pet");
    pet.xdg_toplevel.set_min_size(300, 200);
    pet.xdg_toplevel.set_max_size(300, 200);
    pet.commit();
    f.double_roundtrip(id);
    let pet = f.client(id).window(&surface);
    pet.attach_new_buffer();
    pet.set_size(300, 200);
    pet.ack_last_and_commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id).as_ref(), Some(&game));
    assert!(pet_at(&mut f, 960.));
    (f, id, game)
}

fn pet_at(f: &mut Fixture, x: f64) -> bool {
    f.niri()
        .layout
        .active_workspace()
        .unwrap()
        .floating_passthrough_window_under(Point::from((x, 540.)))
        .is_some()
}

fn fullscreen_game(f: &mut Fixture, id: ClientId, game: &WlSurface) {
    let window = f.client(id).window(game);
    window.set_fullscreen(None);
    window.commit();
    f.double_roundtrip(id);
    f.client(id).window(game).ack_last_and_commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();
    f.double_roundtrip(id);
    let ws = f.niri().layout.active_workspace().unwrap();
    assert!(!ws.is_floating_visible());
    // Only the game and the explicitly opted-in overlay are mapped.
    assert_eq!(
        ws.tiles_with_render_positions()
            .filter(|(_, _, visible)| *visible)
            .count(),
        2
    );
    assert!(pet_at(f, 960.));
}

#[test]
fn passthrough_click_over_fullscreen() {
    let (mut f, id, game) = setup_passthrough();
    fullscreen_game(&mut f, id, &game);

    let client = f.client(id);
    let focus = Focus::default();
    let seat = client.state.seats.keys().next().unwrap();
    let _pointer = seat.get_pointer(&client.qh, focus.clone());
    let vp = client.state.virtual_pointer();
    f.niri_state().move_cursor(Point::from((960., 540.)));
    f.double_roundtrip(id);
    assert_eq!(focus.lock().unwrap().surface.as_ref(), Some(&game));
    vp.button(0, 0x110, wl_pointer::ButtonState::Pressed);
    vp.button(0, 0x110, wl_pointer::ButtonState::Released);
    vp.frame();
    f.double_roundtrip(id);
    assert_eq!(focus.lock().unwrap().presses, [game.clone()]);
    assert_eq!(keyboard_focus(&mut f, id), Some(game));
}

#[test]
fn passthrough_mod_drag() {
    drag_pet(false);
}

#[test]
fn passthrough_quick_release_uses_pointer_position() {
    drag_pet(true);
}

fn drag_pet(quick: bool) {
    use smithay::backend::input::{InputEvent, InputTime, KeyState, Keycode};

    use super::test_input_backend::{TestInputBackend, TestKeyboardKeyEvent};

    let (mut f, id, game) = setup_passthrough();
    fullscreen_game(&mut f, id, &game);
    let vp = f.client(id).state.virtual_pointer();
    f.niri_state().move_cursor(Point::from((960., 540.)));
    f.double_roundtrip(id);
    let meta = |f: &mut Fixture, state| {
        f.niri_state()
            .process_input_event(InputEvent::<TestInputBackend>::Keyboard {
                event: TestKeyboardKeyEvent {
                    time: InputTime::from_micros(0),
                    code: Keycode::new(125 + 8), // KEY_LEFTMETA
                    state,
                    count: 1,
                },
            });
    };
    meta(&mut f, KeyState::Pressed);
    vp.button(0, 0x110, wl_pointer::ButtonState::Pressed);
    vp.frame();
    f.double_roundtrip(id);
    vp.motion(0, 400., 0.);
    vp.frame();
    if !quick {
        f.double_roundtrip(id);
        f.niri_complete_animations();
        f.double_roundtrip(id);
        assert!(f.niri().layout.interactive_move_is_moving());
        assert_eq!(keyboard_focus(&mut f, id).as_ref(), Some(&game));
    }
    vp.button(0, 0x110, wl_pointer::ButtonState::Released);
    vp.frame();
    f.double_roundtrip(id);
    meta(&mut f, KeyState::Released);
    f.niri_complete_animations();
    f.double_roundtrip(id);
    assert!(!pet_at(&mut f, 960.));
    // Both edges of the 300px pet must follow the original center grab.
    assert!(pet_at(&mut f, 1211.));
    assert!(pet_at(&mut f, 1509.));
    assert!(!f.client(id).state.surfaces[&game]
        .keyboard_events_received
        .iter()
        .any(|event| matches!(event, super::client::KeyboardEvent::Leave)));
    assert_eq!(keyboard_focus(&mut f, id), Some(game));
}

#[test]
fn passthrough_behind_normal_float() {
    let (mut f, id, _) = setup_passthrough();
    let overlay = map_window(&mut f, id, "overlay", (300, 200));
    assert_eq!(keyboard_focus(&mut f, id), Some(overlay));
    assert!(!pet_at(&mut f, 960.));
}

#[test]
fn passthrough_hidden_from_window_lists() {
    use crate::ui::mru::WindowMru;

    let (mut f, id, game) = setup_passthrough();
    let check = |f: &mut Fixture, count: usize| {
        let niri = f.niri();
        assert_eq!(niri.layout.windows().count(), count + 1);
        assert_eq!(
            niri.ipc_server.as_ref().unwrap().listed_window_count(),
            count
        );
        assert_eq!(niri.foreign_toplevel_state.listed_window_count(), count);
        assert_eq!(WindowMru::new(niri).is_empty(), count == 0);
    };
    check(&mut f, 1);
    let window = f.client(id).window(&game);
    window.attach_null();
    window.commit();
    f.double_roundtrip(id);
    check(&mut f, 0);
    assert!(pet_at(&mut f, 960.));
    assert_eq!(keyboard_focus(&mut f, id), None);
}

// Send the old wire format through the actual IPC server. No global NIRI_SOCKET
// or running Wayland session is involved.
pub(super) fn ipc(f: &mut Fixture, request: serde_json::Value) -> serde_json::Value {
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    let (mut client, server) = UnixStream::pair().unwrap();
    crate::ipc::server::on_new_ipc_client(f.niri_state(), server);
    writeln!(client, "{request}").unwrap();
    client.set_nonblocking(true).unwrap();
    let mut reply = Vec::new();
    let start = Instant::now();
    while !reply.ends_with(b"\n") {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "IPC timeout: {request}"
        );
        f.state.server.dispatch();
        match client.read_to_end(&mut reply) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => (),
            other => panic!("unexpected IPC disconnect: {other:?}"),
        }
    }
    serde_json::from_slice(&reply).unwrap()
}

fn assert_ipc_constraints(f: &mut Fixture, locked: bool, confined: bool) {
    use serde_json::json;

    assert_eq!(
        ipc(f, json!("PointerConstraints")),
        json!({"Ok":{"PointerConstraints":{"confined": confined,"locked":locked}}})
    );
    assert_eq!(
        ipc(f, json!("HasPointerConstraints")),
        json!({"Ok":{"HasPointerConstraints":{"has_pointer_constraints":locked || confined}}})
    );
}

#[test]
fn ipc_pointer_coordinates() {
    use serde_json::json;

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    assert_ipc_constraints(&mut f, false, false);
    for (x, y) in [(200.25, 300.5), (960., 540.)] {
        assert_eq!(
            ipc(&mut f, json!({"Action":{"SetPointer":{"x":x,"y":y}}})),
            json!({"Ok":"Handled"})
        );
        assert_eq!(
            f.niri().seat.get_pointer().unwrap().current_location(),
            Point::from((x, y))
        );
        assert_eq!(
            ipc(&mut f, json!("Pointer")),
            json!({"Ok":{"Pointer":{"location":{"x":x,"y":y}}}})
        );
    }
}

#[test]
fn ipc_pointer_constraints_follow_focus() {
    for confine in [false, true] {
        let (mut f, id, game, _, pointer, _) = set_up();
        f.niri_state().move_cursor(Point::from((200., 200.)));
        f.double_roundtrip(id);
        let client = f.client(id);
        let constraints = client.state.pointer_constraints.as_ref().unwrap();
        let events = ConstraintEvents::default();
        let lifetime = Lifetime::Persistent;
        let (lock, confinement) = if confine {
            (
                None,
                Some(
                    constraints
                        .confine_pointer(&game, &pointer, None, lifetime, &client.qh, events),
                ),
            )
        } else {
            (
                Some(constraints.lock_pointer(&game, &pointer, None, lifetime, &client.qh, events)),
                None,
            )
        };
        f.double_roundtrip(id);
        // The pointer is over the game, but a floating window has keyboard focus.
        assert_ipc_constraints(&mut f, false, false);
        f.niri().layout.focus_tiling();
        f.double_roundtrip(id);
        assert_ipc_constraints(&mut f, !confine, confine);
        f.niri().layout.focus_floating();
        f.double_roundtrip(id);
        assert_ipc_constraints(&mut f, false, false);
        f.niri().layout.focus_tiling();
        f.double_roundtrip(id);
        assert_ipc_constraints(&mut f, !confine, confine);
        if let Some(lock) = lock {
            lock.destroy();
        }
        if let Some(confinement) = confinement {
            confinement.destroy();
        }
        f.double_roundtrip(id);
        assert_ipc_constraints(&mut f, false, false);
    }
}

// Exercise both ends of the CLI against a private headless instance. Cargo
// doesn't build the niri executable for library tests, so opt in explicitly.
#[test]
#[ignore = "requires NIRI_TEST_CLI pointing to a built niri and a private XDG_RUNTIME_DIR"]
fn ipc_pointer_cli() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use serde_json::{json, Value};

    use crate::ipc::server::IpcServer;

    let bin = std::env::var_os("NIRI_TEST_CLI").unwrap();
    let mut f = Fixture::new();
    let server = IpcServer::start(&f.niri().event_loop, Some("test-pointer".as_ref())).unwrap();
    let path = server.socket_path.clone().unwrap();
    f.niri().ipc_server = Some(server);
    f.niri_state().ipc_keyboard_layouts_changed();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let game = map_window(&mut f, id, "game", (1920, 1080));
    let msg = |f: &mut Fixture, args: &[&str]| {
        let mut process = Command::new(&bin)
            .env(niri_ipc::socket::SOCKET_PATH_ENV, &path)
            .arg("msg")
            .args(args)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while process.try_wait().unwrap().is_none() {
            if start.elapsed() > Duration::from_secs(10) {
                let _ = process.kill();
                let _ = process.wait();
                panic!("niri msg timed out: {args:?}");
            }
            f.state.server.dispatch();
            std::thread::sleep(Duration::from_millis(1));
        }
        let output = process.wait_with_output().unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let query =
        |f: &mut Fixture, name| serde_json::from_str::<Value>(&msg(f, &["-j", name])).unwrap();
    msg(&mut f, &["action", "set-pointer", "-20.5", "30.25"]);
    assert_eq!(
        query(&mut f, "pointer"),
        json!({"location":{"x":-20.5,"y":30.25}})
    );
    msg(&mut f, &["action", "set-pointer", "200", "200"]);
    assert_eq!(
        query(&mut f, "has-pointer-constraints"),
        json!({"has_pointer_constraints":false})
    );
    let client = f.client(id);
    let seat = client.state.seats.keys().next().unwrap();
    let pointer = seat.get_pointer(&client.qh, Focus::default());
    let lock = client
        .state
        .pointer_constraints
        .as_ref()
        .unwrap()
        .lock_pointer(
            &game,
            &pointer,
            None,
            Lifetime::Persistent,
            &client.qh,
            ConstraintEvents::default(),
        );
    f.double_roundtrip(id);
    assert_eq!(
        query(&mut f, "pointer-constraints"),
        json!({"confined":false,"locked":true})
    );
    assert_eq!(
        msg(&mut f, &["pointer-constraints"]),
        "Confined: no\nLocked: yes"
    );
    // The two IPC calls used by toggle-gsr-ui, without launching GSR.
    assert_eq!(
        query(&mut f, "has-pointer-constraints"),
        json!({"has_pointer_constraints":true})
    );
    msg(&mut f, &["action", "set-pointer", "960", "540"]);
    assert_eq!(
        query(&mut f, "pointer"),
        json!({"location":{"x":960.0,"y":540.0}})
    );
    assert_eq!(msg(&mut f, &["pointer"]), "Pointer location: 960 540");
    assert_eq!(
        msg(&mut f, &["has-pointer-constraints"]),
        "Pointer has constraints."
    );
    lock.destroy();
    f.double_roundtrip(id);
    assert_eq!(
        msg(&mut f, &["has-pointer-constraints"]),
        "Pointer does not have constraints."
    );
    // GSR overlay keyboard interactivity depends on locked, not on confinement.
    assert_eq!(
        query(&mut f, "pointer-constraints"),
        json!({"confined":false,"locked":false})
    );
    let client = f.client(id);
    let confine = client
        .state
        .pointer_constraints
        .as_ref()
        .unwrap()
        .confine_pointer(
            &game,
            &pointer,
            None,
            Lifetime::Persistent,
            &client.qh,
            ConstraintEvents::default(),
        );
    f.double_roundtrip(id);
    assert_eq!(
        query(&mut f, "pointer-constraints"),
        json!({"confined":true,"locked":false})
    );
    assert_eq!(
        msg(&mut f, &["pointer-constraints"]),
        "Confined: yes\nLocked: no"
    );
    assert_eq!(
        query(&mut f, "has-pointer-constraints"),
        json!({"has_pointer_constraints":true})
    );
    confine.destroy();
    f.double_roundtrip(id);
    // Exercise the positional UUID and result protocol used by screenshot-blocked.
    f.niri_state().backend.headless().add_renderer().unwrap();
    msg(&mut f, &["action", "set-zoom-level", "2.0"]);
    f.niri_complete_animations();
    msg(&mut f, &["action", "toggle-zoom-lock"]);
    assert_eq!(
        query(&mut f, "zoom-state")["headless-1"],
        json!({"level":2.0, "is_locked":true})
    );
    let pipe_id = format!("niri-test-{:016x}", fastrand::u64(..));
    let pipe = format!("/tmp/{pipe_id}-result");
    assert!(Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap()
        .success());
    struct Cleanup(String);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(pipe.clone());
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut reader = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&pipe)
        .unwrap();
    let mut result = |f: &mut Fixture| {
        let start = Instant::now();
        let mut buf = [0; 32];
        loop {
            if let Ok(n) = reader.read(&mut buf) {
                break String::from_utf8(buf[..n].to_vec()).unwrap();
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "missing screenshot status"
            );
            f.state.server.dispatch();
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap();
    let png = format!("{dir}/{pipe_id}.png");
    let _image = Cleanup(png.clone());
    let area = [
        "action",
        "screenshot",
        &pipe_id,
        "-p",
        "true",
        "-n",
        "false",
        "--path",
        &png,
    ];
    msg(&mut f, &area);
    assert_eq!(query(&mut f, "screenshot-state"), json!({"is_open":true}));
    msg(&mut f, &area);
    assert_eq!(result(&mut f), "ignored\n");
    f.niri().cancel_screenshot();
    assert_eq!(result(&mut f), "canceled\n");
    assert_eq!(query(&mut f, "screenshot-state"), json!({"is_open":false}));
    msg(&mut f, &area);
    f.niri_state().confirm_screenshot(false);
    assert_eq!(result(&mut f), "copied\n");
    assert!(!std::path::Path::new(&png).exists());
    msg(&mut f, &area);
    f.niri_state().confirm_screenshot(true);
    assert_eq!(result(&mut f), "done\n");
    let dimensions = || {
        let image = std::fs::read(&png).unwrap();
        assert_eq!(&image[..8], b"\x89PNG\r\n\x1a\n");
        (
            u32::from_be_bytes(image[16..20].try_into().unwrap()),
            u32::from_be_bytes(image[20..24].try_into().unwrap()),
        )
    };
    assert_eq!(dimensions(), (960, 540));
    msg(
        &mut f,
        &[
            "action",
            "screenshot-screen",
            &pipe_id,
            "-d",
            "true",
            "-p",
            "true",
            "-n",
            "false",
            "--path",
            &png,
        ],
    );
    assert_eq!(result(&mut f), "done\n");
    assert_eq!(dimensions(), (1920, 1080));
    msg(&mut f, &["action", "screenshot", "-n", "false"]);
    assert!(f.niri().screenshot_ui.is_open());
    f.niri().cancel_screenshot();
}
