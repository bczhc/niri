use super::*;

#[test]
fn virtual_output_custom_mode_does_not_accumulate_modes() {
    let mut f = Fixture::new();

    // Create a managed virtual output so it goes through the same config application path as in a
    // real session (`niri msg create-virtual-output`, `niri msg output ... custom-mode`).
    let name = {
        let state = f.niri_state();
        state
            .backend
            .create_virtual_output(&mut state.niri, 1920, 1080, 60, Some("sunshine".to_owned()))
            .unwrap()
    };

    let output = f
        .niri()
        .global_space
        .outputs()
        .find(|o| o.name() == name)
        .unwrap()
        .clone();

    // Sanity: single initial mode.
    {
        let modes = output.modes();
        assert_eq!(modes.len(), 1);
        assert_eq!(modes[0].size.w, 1920);
        assert_eq!(modes[0].size.h, 1080);
    }

    // 1080p -> 3200x1800
    {
        let state = f.niri_state();
        state.apply_transient_output_config(
            &name,
            niri_ipc::OutputAction::CustomMode {
                mode: niri_ipc::ConfiguredMode {
                    width: 3200,
                    height: 1800,
                    refresh: Some(60.0),
                },
            },
        );
    }

    {
        let modes = output.modes();
        assert_eq!(modes.len(), 1);
        assert_eq!(modes[0].size.w, 3200);
        assert_eq!(modes[0].size.h, 1800);
    }

    // 3200x1800 -> 1080p
    {
        let state = f.niri_state();
        state.apply_transient_output_config(
            &name,
            niri_ipc::OutputAction::CustomMode {
                mode: niri_ipc::ConfiguredMode {
                    width: 1920,
                    height: 1080,
                    refresh: Some(60.0),
                },
            },
        );
    }

    {
        let modes = output.modes();
        assert_eq!(modes.len(), 1);
        assert_eq!(modes[0].size.w, 1920);
        assert_eq!(modes[0].size.h, 1080);
    }
}

#[test]
fn virtual_output_declarative_lifecycle() {
    use niri_ipc::OutputAction;
    let config = niri_config::Config::parse_mem(
        r#"
        output "desk" {
            create-virtual
            mode "2560x1440@75"
            scale 2
        }
    "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    let state = f.niri_state();
    let outputs = state.backend.ipc_outputs();
    let check = |connected: bool| {
        let outputs = outputs.lock().unwrap();
        let output = outputs.values().find(|o| o.name == "desk").unwrap();
        assert_eq!(output.modes[0].refresh_rate, 75000);
        assert_eq!(output.max_bpc, None);
        assert_eq!(
            output.logical.map(|l| (l.width, l.height)),
            connected.then_some((1280, 720))
        );
    };
    check(true);
    assert!(state
        .backend
        .create_virtual_output(&mut state.niri, 1280, 720, 60, Some("desk".into()))
        .is_err());
    state.apply_transient_output_config("desk", OutputAction::Off);
    check(false);
    state.apply_transient_output_config("desk", OutputAction::On);
    check(true);
    state.apply_transient_output_config("desk", OutputAction::Off);
    state
        .backend
        .remove_virtual_output(&mut state.niri, "desk")
        .unwrap();
    assert!(outputs.lock().unwrap().is_empty());
    assert!(state
        .backend
        .remove_virtual_output(&mut state.niri, "desk")
        .is_err());
}

#[test]
fn virtual_output_dynamic_lifecycle() {
    let mut f = Fixture::new();
    let state = f.niri_state();
    assert!(state
        .backend
        .create_virtual_output(&mut state.niri, 0, 720, 60, None)
        .is_err());
    let name = state
        .backend
        .create_virtual_output(&mut state.niri, 1280, 720, 60, None)
        .unwrap();
    assert_eq!(name, "HEADLESS-1");
    state
        .backend
        .remove_virtual_output(&mut state.niri, &name)
        .unwrap();
    assert_eq!(state.niri.global_space.outputs().count(), 0);
}
