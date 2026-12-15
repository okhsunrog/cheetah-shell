use super::*;

#[test]
fn maximize_before_first_commit_only_changes_pending_state() {
    let mut f = Fixture::new();
    let top = f.client.top.clone().unwrap();
    top.set_maximized();
    f.sync();
    assert!(f.client.serials.is_empty());
    let root = f.client.surface.clone().unwrap();
    root.commit();
    f.sync();
    assert_eq!(f.client.serials.len(), 1);
    assert!(f.client.maximized);
    top.unset_maximized();
    f.sync();
    assert_eq!(f.client.serials.len(), 2);
    assert!(!f.client.maximized);
}

#[test]
fn remap_needs_another_handshake_and_gets_a_new_task() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let old = f.submit();
    assert!(f.server.frames.borrow_mut().complete(old));
    let task = f.input.wm.active().unwrap().id;
    let root = f.client.surface.clone().unwrap();
    f.sync();
    f.client.serials.clear();
    root.attach(None, 0, 0);
    root.commit();
    f.sync();
    assert!(
        f.client.serials.is_empty(),
        "unmap is not a request to remap"
    );
    f.server.sync_tasks(&mut f.input.wm, false);
    assert!(f.input.wm.index(task).is_none());
    root.commit();
    f.sync();
    assert_eq!(f.client.serials.len(), 1);
    f.client
        .role
        .as_ref()
        .unwrap()
        .ack_configure(f.client.serials[0]);
    let buffer = f.client.buffers.as_ref().unwrap().create_u32_rgba_buffer(
        0,
        0,
        0,
        u32::MAX,
        &f.queue.handle(),
        (),
    );
    root.attach(Some(&buffer), 0, 0);
    root.commit();
    f.sync();
    f.server.sync_tasks(&mut f.input.wm, false);
    let next = f.input.wm.active().unwrap();
    assert_ne!(task, next.id);
    assert!(!f.server.layout.requested(next.surface().unwrap()));
}
