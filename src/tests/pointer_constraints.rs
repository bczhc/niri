use std::sync::{Arc, Mutex};

use niri_config::Config;
use smithay::reexports::wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
    zwp_pointer_constraints_v1::Lifetime,
};
use smithay::utils::Point;
use wayland_client::protocol::wl_pointer::{self, WlPointer};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle};

use super::client::{ClientId, State};
use super::Fixture;

type Focus = Arc<Mutex<Option<WlSurface>>>;
type LockEvents = Arc<Mutex<Vec<zwp_locked_pointer_v1::Event>>>;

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

impl Dispatch<ZwpLockedPointerV1, LockEvents> for State {
    fn event(
        _: &mut Self,
        _: &ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        events: &LockEvents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        events.lock().unwrap().push(event);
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

// #4121: moving off a floating window must not hand mouse control to a game
// that cannot receive Esc. Check both early and late lock requests.
fn check_lock(request_before_enter: bool) {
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
    let constraints = client.state.pointer_constraints.clone().unwrap();
    let qh = client.qh.clone();
    let events = LockEvents::default();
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
        matches!(after.as_slice(), [zwp_locked_pointer_v1::Event::Locked]),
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
