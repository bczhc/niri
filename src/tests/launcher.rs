//! Issue #4520. Run only under an isolated session bus and a private home.
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use niri_config::Config;
use smithay::backend::input::KeyState::{Pressed, Released};
use smithay::wayland::input_method::InputMethodSeat;
use smithay::wayland::socket::ListeningSocketSource;

use super::desktop::key;
use super::Fixture;
use crate::niri::{KeyboardFocus, NewClient};

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pump(f: &mut Fixture, timeout_ms: u64, mut done: impl FnMut(&mut Fixture) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        f.state.server.dispatch();
        if done(f) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    false
}

#[test]
#[ignore = "requires private home, runtime, session bus and installed launcher binaries"]
fn fcitx_launcher_mod_release() {
    assert_eq!(std::env::var("NIRI_ISOLATED_LAUNCHER").unwrap(), "1");
    let config = Config::parse_mem(
        r#"
        binds {
            Mod+V { focus-column-left; }
        }
    "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1280, 720));
    let socket = listen(&mut f);
    let mut im = Process(
        Command::new(std::env::var_os("NIRI_TEST_FCITX").unwrap())
            .args([
                "-D",
                "--disable",
                "notifications,notificationitem,classicui,xcb,xim,clipboard",
            ])
            .env("WAYLAND_DISPLAY", &socket)
            .spawn()
            .unwrap(),
    );
    assert!(
        pump(&mut f, 5000, |f| f
            .niri()
            .seat
            .input_method()
            .client()
            .is_some()),
        "Fcitx5 never registered"
    );
    let program = std::env::var("NIRI_TEST_LAUNCHER").unwrap();
    let passes: usize = std::env::var("NIRI_TEST_PASSES").unwrap().parse().unwrap();
    let focused =
        |f: &mut Fixture| matches!(f.niri().keyboard_focus, KeyboardFocus::LayerShell { .. });
    let mut failures = vec![];
    for trial in 0..passes {
        assert!(im.0.try_wait().unwrap().is_none());
        key(&mut f, 125, Pressed);
        key(&mut f, 47, Pressed);
        // Launch directly so the pipe, deadlines and process lifetime stay under test control.
        let mut cmd = Command::new(&program);
        if program.ends_with("rofi") {
            cmd.args(["-no-config", "-dmenu"]);
        } else {
            cmd.arg("--dmenu");
        }
        let mut app = Process(
            cmd.env("WAYLAND_DISPLAY", &socket)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        app.0
            .stdin
            .take()
            .unwrap()
            .write_all(b"apple\nzebra\n")
            .unwrap();
        key(&mut f, 47, Released);
        if trial % 4 != 0 {
            assert!(
                pump(&mut f, 3000, focused),
                "no layer focus on trial {trial}"
            );
            pump(&mut f, [0, 0, 3, 20][trial % 4], |_| false);
        }
        key(&mut f, 125, Released);
        assert!(
            pump(&mut f, 3000, focused),
            "lost layer focus on trial {trial}"
        );
        pump(&mut f, 30, |_| false);
        for code in [44, 28] {
            key(&mut f, code, Pressed);
            key(&mut f, code, Released);
            // Give the asynchronous dmenu filter time to select a result.
            pump(&mut f, if code == 44 { 200 } else { 10 }, |_| false);
        }
        let exited = pump(&mut f, 1200, |_| app.0.try_wait().unwrap().is_some());
        let mut result = String::new();
        if exited {
            app.0
                .stdout
                .take()
                .unwrap()
                .read_to_string(&mut result)
                .unwrap();
        }
        if result.trim() != "zebra" {
            eprintln!("trial={trial} exited={exited} result={result:?}");
            failures.push(trial);
        }
        drop(app);
        assert!(pump(&mut f, 1500, |f| !focused(f)));
    }
    eprintln!(
        "{program} with Fcitx5: {} / {passes} selected zebra",
        passes - failures.len()
    );
    assert!(failures.is_empty(), "{failures:?}");
}

fn listen(f: &mut Fixture) -> std::ffi::OsString {
    let source = ListeningSocketSource::new_auto().unwrap();
    let socket = source.socket_name().to_owned();
    f.niri()
        .event_loop
        .insert_source(source, |client, _, state| {
            state.niri.insert_client(NewClient {
                client,
                restricted: false,
                credentials_unknown: false,
            });
        })
        .unwrap();

    socket
}

#[test]
#[ignore = "requires private home, GTK4, GLFW and software EGL"]
fn glfw_drag_enter() {
    use serde_json::json;
    use smithay::utils::Point;
    use wayland_client::protocol::wl_pointer::ButtonState;

    use super::pointer_constraints::ipc;
    assert_eq!(std::env::var("NIRI_ISOLATED_LAUNCHER").unwrap(), "1");
    let mut f = Fixture::new();
    f.add_output(1, (1600, 900));
    let socket = listen(&mut f);
    let id = f.add_client();
    let vp = f.client(id).state.virtual_pointer();
    let start = |role: &str| {
        let mut cmd = Command::new("python3");
        cmd.args(["-c", include_str!("drag_client.py"), role])
            .env("GSK_RENDERER", "cairo")
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("GTK_A11Y", "none")
            .env("WAYLAND_DISPLAY", &socket);
        if role == "target" {
            cmd.env("WAYLAND_DEBUG", "client")
                .stderr(std::fs::File::create("glfw.log").unwrap());
        }
        Process(cmd.spawn().unwrap())
    };
    let _source = start("source");
    let count = |f: &mut Fixture| f.niri().ipc_server.as_ref().unwrap().listed_window_count();
    assert!(
        pump(&mut f, 4000, |f| count(f) == 1),
        "missing GTK drag source"
    );
    let mut target = start("target");
    let mapped = pump(&mut f, 5000, |f| count(f) == 2);
    let trace = || std::fs::read_to_string("glfw.log").unwrap();
    if !mapped {
        eprintln!(
            "{}",
            trace().lines().rev().take(8).collect::<Vec<_>>().join("\n")
        );
    }
    assert!(mapped, "missing GLFW target");
    f.niri_complete_animations();
    pump(&mut f, 100, |_| false);
    let reply = ipc(&mut f, json!("Windows"));
    let position = |name: &str| {
        let win = reply["Ok"]["Windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["title"] == name)
            .unwrap();
        let layout = &win["layout"];
        let axis = |i: usize| {
            layout["tile_pos_in_workspace_view"][i].as_f64().unwrap()
                + layout["tile_size"][i].as_f64().unwrap() / 2.
        };
        Point::from((axis(0), axis(1)))
    };
    let src = position("drag-source");
    let dst = position("glfw-target");
    f.niri_state().move_cursor(src);
    pump(&mut f, 50, |_| false);
    vp.button(1, 0x110, ButtonState::Pressed);
    vp.frame();
    f.double_roundtrip(id);
    for _ in 0..20 {
        vp.motion(2, (dst.x - src.x) / 20., (dst.y - src.y) / 20.);
        vp.frame();
        f.double_roundtrip(id);
        pump(&mut f, 15, |_| false);
    }
    vp.button(3, 0x110, ButtonState::Released);
    vp.frame();
    f.double_roundtrip(id);
    pump(&mut f, 200, |_| false);
    let log = trace();
    for line in log
        .lines()
        .filter(|l| l.contains("wl_data_device#") && l.contains(".enter("))
    {
        eprintln!("{line}");
    }
    assert!(
        log.lines()
            .any(|l| l.contains("wl_data_device#") && l.contains(".enter(")),
        "did not see drag enter on GLFW"
    );
    assert!(target.0.try_wait().unwrap().is_none());
    assert_eq!(count(&mut f), 2);
}
