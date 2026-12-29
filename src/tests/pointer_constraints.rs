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

type Focus = Arc<Mutex<Option<WlSurface>>>;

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
        match event {
            wl_pointer::Event::Enter { surface, .. } => *focus.lock().unwrap() = Some(surface),
            wl_pointer::Event::Leave { .. } => *focus.lock().unwrap() = None,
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

fn map_window(f: &mut Fixture, id: ClientId, title: &str, size: (u16, u16)) -> WlSurface {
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

fn keyboard_focus(f: &mut Fixture, id: ClientId) -> Option<WlSurface> {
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
    assert_eq!(focus.lock().unwrap().as_ref(), Some(&overlay));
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
    assert_eq!(focus.lock().unwrap().as_ref(), Some(&game));
    assert_eq!(keyboard_focus(&mut f, id), Some(overlay));
    let before = std::mem::take(&mut *events.lock().unwrap());

    // Positive control: the same persistent request must work once the game
    // has keyboard focus and receives motion.
    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id), Some(game.clone()));
    f.niri_state().move_cursor(Point::from((201., 200.)));
    f.double_roundtrip(id);
    assert_eq!(focus.lock().unwrap().as_ref(), Some(&game));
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
    assert_eq!(focus.lock().unwrap().as_ref(), Some(&game));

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
    assert_eq!(focus.lock().unwrap().as_ref(), Some(&game));
    let away = take();

    f.niri().layout.focus_tiling();
    f.double_roundtrip(id);
    assert_eq!(keyboard_focus(&mut f, id), Some(game.clone()));
    assert_eq!(focus.lock().unwrap().as_ref(), Some(&game));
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
    assert_eq!(focus.lock().unwrap().as_ref(), Some(&game));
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
        assert_eq!(focus.lock().unwrap().as_ref(), Some(&game));
    } else {
        assert_ne!(handle.current_location(), start);
        assert_eq!(focus.lock().unwrap().as_ref(), Some(&overlay));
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
    assert_eq!(focus.lock().unwrap().as_ref(), Some(&overlay));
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
    assert_eq!(focus.lock().unwrap().as_ref(), Some(&game));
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
