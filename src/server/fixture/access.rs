use super::*;
use std::os::{
    fd::AsFd,
    unix::net::{UnixListener, UnixStream},
};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};

pub(super) type Manager = WpSecurityContextManagerV1;
delegate_noop!(Client: ignore WpSecurityContextManagerV1);
delegate_noop!(Client: ignore WpSecurityContextV1);

#[test]
fn the_connection_alone_selects_privileged_globals() {
    for role in [
        Role::Desktop,
        Role::Restricted,
        Role::Editor,
        Role::Keyboard,
        Role::Locker,
        Role::Layer,
    ] {
        let f = Fixture::with_role(role);
        let has = |name| f.client.globals.iter().any(|g| g == name);
        assert!(has("xdg_wm_base") && has("zwp_text_input_manager_v3"));
        for (name, enabled) in [
            ("wp_security_context_manager_v1", role == Role::Desktop),
            (
                "zwlr_layer_shell_v1",
                matches!(role, Role::Layer | Role::Keyboard),
            ),
            ("ext_session_lock_manager_v1", role == Role::Locker),
            ("zwp_virtual_keyboard_manager_v1", role == Role::Keyboard),
            ("zwp_input_method_manager_v2", role == Role::Keyboard),
        ] {
            assert_eq!(has(name), enabled, "{name} in {:?}", f.client.globals);
        }
    }
}

#[test]
fn context_listener_restricts_clients_and_closes_with_its_lifetime_fd() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("restricted");
    let listener = UnixListener::bind(&path).unwrap();
    let (a, b) = UnixStream::pair().unwrap();
    let mut f = Fixture::new();
    let ctx = f.client.contexts.as_ref().unwrap().create_listener(
        listener.as_fd(),
        a.as_fd(),
        &f.queue.handle(),
        (),
    );
    ctx.set_app_id("squeekboard".into());
    ctx.set_sandbox_engine("org.example.Test".into());
    ctx.commit();
    ctx.destroy();
    f.sync();
    drop((listener, a));
    let restricted = UnixStream::connect(&path).unwrap();
    f.events
        .dispatch(Duration::from_millis(100), &mut f.server)
        .unwrap();
    f.conn = Connection::from_socket(restricted).unwrap();
    f.queue = f.conn.new_event_queue();
    f.client = Client::default();
    f.conn.display().get_registry(&f.queue.handle(), ());
    f.sync();
    assert!(f.client.wm.is_some());
    assert!(f.client.contexts.is_none() && f.client.layers.is_none());
    assert!(
        !f.client
            .globals
            .iter()
            .any(|s| s.contains("virtual_keyboard") || s.contains("session_lock"))
    );
    drop(b);
    f.events
        .dispatch(Duration::from_millis(100), &mut f.server)
        .unwrap();
    assert!(UnixStream::connect(&path).is_err());
    f.sync();
}

#[test]
#[ignore = "requires an isolated session bus and CHEETAH_TEST_OSK"]
fn real_keyboard_binds_private_globals_without_a_display_socket() {
    assert_eq!(
        std::env::var("CHEETAH_PRIVATE_TEST_BUS").as_deref(),
        Ok("1")
    );
    let program = std::env::var_os("CHEETAH_TEST_OSK").unwrap();
    let mut f = Fixture::new();
    let mut keyboard = f
        .server
        .spawn_keyboard(&program, "no-public-socket".as_ref())
        .unwrap();
    let backend = f.display.handle().backend_handle();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut interfaces = Vec::new();
    loop {
        f.sync();
        let mut clients = Vec::new();
        backend.with_all_clients(|id| clients.push(id));
        interfaces.clear();
        for client in clients {
            backend
                .with_all_objects_for(client, |id| interfaces.push(id.interface().name))
                .unwrap();
        }
        if interfaces.contains(&"zwp_virtual_keyboard_v1")
            && interfaces.contains(&"zwp_input_method_v2")
        {
            break;
        }
        if keyboard.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = keyboard.kill();
            let _ = keyboard.wait();
            panic!("keyboard did not bind its private globals: {interfaces:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = keyboard.kill();
    keyboard.wait().unwrap();
}
