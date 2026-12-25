use super::*;

#[test]
fn only_a_closed_application_that_does_not_answer_is_ended() {
    let mut f = Fixture::new();
    f.map_fullscreen();
    let now = Instant::now();
    let later = now + Duration::from_secs(5);
    let surface = f.server.xdg.toplevel_surfaces()[0].wl_surface().clone();
    assert!(f.server.hung_timeout(now).is_none());

    // It answers, and may stay open.
    f.server.request_close(&surface, now);
    f.sync();
    let wm = f.client.wm.clone().unwrap();
    wm.pong(f.client.pings.pop().unwrap());
    f.sync();
    assert!(f.server.hung_timeout(now).is_none());
    assert!(f.server.hung(later).is_empty());

    // Two swipes ask once. Nothing happens before the time is over.
    f.server.request_close(&surface, now);
    f.server.request_close(&surface, now);
    f.sync();
    assert_eq!(f.client.pings.len(), 1);
    assert_eq!(f.server.hung_timeout(now), Some(Duration::from_secs(5)));
    assert!(f.server.hung(now + Duration::from_secs(4)).is_empty());
    assert_eq!(f.server.hung(later), [std::process::id()]);
    assert!(f.server.hung(later).is_empty());
}
