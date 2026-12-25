use super::*;
use crate::server::ApplicationPeer;
use smithay::reexports::wayland_server::Display;
use std::{
    os::unix::net::UnixStream,
    sync::{Arc, mpsc},
};

fn run(t: Instant) -> Run {
    Run {
        id: RunId(1),
        app: AppKey(1),
        package: None,
        started: t,
        due: t,
        goal: Goal::Activate,
        process: Process::Running {
            pid: 123,
            exit: mpsc::channel().1,
        },
        group: None,
        detached: None,
    }
}

fn model(t: Instant) -> Applications {
    let mut apps = Applications::default();
    apps.runs.push(run(t));
    apps
}

fn peer(pid: u32, t: Instant) -> ApplicationPeer {
    let display = Display::<()>::new().unwrap();
    let (socket, _remote) = UnixStream::pair().unwrap();
    let client = display
        .handle()
        .insert_client(socket, Arc::new(()))
        .unwrap();
    ApplicationPeer {
        client: client.id(),
        pid,
        connected: t,
    }
}

fn roots(p: &ApplicationPeer, ids: &[u64]) -> Vec<Root> {
    ids.iter()
        .map(|&n| Root::new(WindowId(n), Some(p.clone()), None))
        .collect()
}

fn wm(ids: &[u64]) -> WindowManager<()> {
    let mut wm = WindowManager::default();
    wm.sync(ids.iter().map(|&id| (WindowId(id), ())).collect());
    wm
}

/// Every Android application has its windows on droidloom's connection.
fn android(p: &ApplicationPeer, windows: &[(u64, &str)], catalog: &Catalog) -> Vec<Root> {
    windows
        .iter()
        .map(|&(id, package)| Root {
            package: Some(package.into()),
            ..Root::new(
                WindowId(id),
                Some(p.clone()),
                catalog.package(package).next(),
            )
        })
        .collect()
}

fn android_model(t: Instant) -> Applications {
    let entry = |id, package| App::android(id, package);
    let mut apps = model(t);
    apps.catalog = Rc::new(Catalog::new(vec![
        entry("droidloom-1", "org.example.maps"),
        entry("droidloom-2", "org.example.chat"),
        entry("droidloom-3", "org.example.tools"),
        entry("droidloom-4", "org.example.tools"),
    ]));
    apps.runs[0].package = Some("org.example.chat".into());
    apps.runs[0].process = Process::Exited { success: true };
    apps
}

#[test]
fn only_the_launched_package_ends_an_android_launch_and_no_other_gets_its_name() {
    let t = Instant::now();
    let mut apps = android_model(t);
    let deck = wm(&[1, 2, 3]);
    let p = peer(99, t - LAUNCH_TIMEOUT);
    let windows = [
        (1, "org.example.maps"),
        (2, "org.example.chat"),
        (3, "org.example.chat"),
    ];
    let roots = android(&p, &windows, &apps.catalog);
    apps.refresh_windows(roots, t);
    // Android has names for other windows meanwhile.
    apps.answered(&deck, TaskId(1), t);
    assert_eq!(apps.launch_target(&deck, RunId(1), Some(TaskId(1))), None);
    assert_eq!(apps.launch_target(&deck, RunId(1), None), None);
    assert!(apps.history_order().is_empty());
    apps.answered(&deck, TaskId(2), t);
    assert_eq!(
        apps.launch_target(&deck, RunId(1), Some(TaskId(2))),
        Some(TaskId(2))
    );
    assert_eq!(apps.history_order(), [AppKey(1)]);
    assert_eq!(apps.windows.owned(RunId(1)).count(), 1);
    assert_eq!(apps.owner(WindowId(1)), Some(AppKey(0)));
    assert_eq!(apps.owner(WindowId(3)), Some(AppKey(1)));
    // An ordinary launch does not end with a window of Android's.
    let mut other = run(t);
    other.id = RunId(2);
    other.app = AppKey(0);
    apps.runs.push(other);
    assert_eq!(apps.launch_target(&deck, RunId(2), Some(TaskId(1))), None);
}

#[test]
fn android_decides_between_two_icons_of_a_package() {
    let t = Instant::now();
    let mut apps = android_model(t);
    let deck = wm(&[1]);
    let roots = android(&peer(99, t), &[(1, "org.example.tools")], &apps.catalog);
    apps.refresh_windows(roots, t);
    assert_eq!(apps.owner(WindowId(1)), Some(AppKey(2)));
    let start = |apps: &Applications, key| apps.select(&deck, AppKey(key), Intent::Activate, t);
    assert_eq!(start(&apps, 2), Selection::Start);
    assert_eq!(start(&apps, 3), Selection::Start);
    let launch = |apps: &mut Applications, id, key| {
        apps.runs.push(Run {
            id: RunId(id),
            app: AppKey(key),
            package: Some("org.example.tools".into()),
            ..run(t)
        });
        apps.answered(&deck, TaskId(1), t);
        apps.launch_target(&deck, RunId(id), Some(TaskId(1)))
    };
    assert_eq!(launch(&mut apps, 2, 3), Some(TaskId(1)));
    assert_eq!(apps.owner(WindowId(1)), Some(AppKey(3)));
    assert_eq!(start(&apps, 3), Selection::Activate(TaskId(1)));
    // The other icon can lead to the same window. It keeps its name.
    assert_eq!(launch(&mut apps, 3, 2), Some(TaskId(1)));
    assert_eq!(apps.owner(WindowId(1)), Some(AppKey(3)));
    assert_eq!(start(&apps, 2), Selection::Start);
}

#[test]
fn a_tile_waits_for_android_to_start_and_then_for_the_window() {
    let t = Instant::now();
    let mut apps = android_model(t);
    let panel =
        crate::panel::Panel::new((1440, 3120).into(), crate::panel::Rotation::Upright, false);
    let opening = Opening::new(
        crate::launcher::Origin::Card([0.5, 0.5]),
        RunId(1),
        None,
        crate::shell_ui::Atlas::new(&panel),
        0.,
        0,
    );
    apps.runs[0].process = run(t).process;
    assert_eq!(apps.deadline(&opening), None);
    let taken = opening.start + LAUNCH_TIMEOUT * 4;
    apps.runs[0].process = Process::Exited { success: true };
    apps.runs[0].due = taken;
    assert_eq!(apps.deadline(&opening), Some(taken + LAUNCH_TIMEOUT));
    assert_eq!(
        apps.pending(AppKey(1), Intent::Activate, taken),
        Some(RunId(1))
    );
    apps.runs[0].package = None;
    assert_eq!(
        apps.deadline(&opening),
        Some(opening.start + LAUNCH_TIMEOUT)
    );
}

#[test]
fn exit_before_or_after_unmap_recovers_once_only_after_the_last_window() {
    let t = Instant::now();
    let p = peer(123, t);
    for exit_first in [false, true] {
        let mut apps = model(t);
        apps.refresh_windows(roots(&p, &[1, 2]), t);
        assert_eq!(apps.windows.owned(RunId(1)).count(), 2);
        if exit_first {
            apps.runs[0].process = Process::Exited { success: false };
        }
        apps.refresh_windows(roots(&p, &[2]), t);
        assert!(!apps.runs[0].should_reopen(t));
        apps.refresh_windows(vec![], t);
        if !exit_first {
            apps.runs[0].process = Process::Exited { success: false };
        }
        assert!(apps.runs[0].should_reopen(t));
    }
}

#[test]
fn no_recovery_after_user_close_clean_exit_never_mapped_or_background_daemon() {
    let t = Instant::now();
    let mut never = run(t);
    never.process = Process::Exited { success: false };
    assert!(!never.should_reopen(t));
    for (requested, success, delay) in [
        (true, false, Duration::ZERO),
        (false, true, Duration::ZERO),
        (false, false, EXIT_GRACE),
    ] {
        let mut apps = model(t);
        apps.refresh_windows(roots(&peer(123, t), &[1]), t);
        if requested {
            apps.close_requested(WindowId(1), t);
        }
        apps.refresh_windows(vec![], t);
        apps.runs[0].process = Process::Exited { success };
        assert!(!apps.runs[0].should_reopen(t + delay));
    }
}

#[test]
fn different_window_cannot_inherit_a_close_or_a_recycled_pid() {
    let t = Instant::now();
    let mut apps = model(t);
    apps.refresh_windows(roots(&peer(123, t - Duration::from_millis(1)), &[1]), t);
    assert_eq!(apps.owner(WindowId(1)), None);
    let p = peer(123, t);
    apps.refresh_windows(roots(&p, &[2, 3]), t);
    apps.close_requested(WindowId(2), t);
    apps.refresh_windows(roots(&p, &[3]), t);
    apps.refresh_windows(vec![], t);
    apps.runs[0].process = Process::Exited { success: false };
    assert!(apps.runs[0].should_reopen(t));
}

#[test]
fn returning_to_a_multiwindow_app_follows_last_presentation_across_reorders() {
    let t = Instant::now();
    let mut apps = model(t);
    let p = peer(123, t);
    let mut deck = wm(&[1, 2]);
    apps.refresh_windows(roots(&p, &[1, 2]), t);
    let select = |apps: &Applications, deck: &WindowManager<()>, which| {
        assert_eq!(
            apps.select(deck, AppKey(1), Intent::Activate, t),
            Selection::Activate(deck.task_for_window(WindowId(which)).unwrap())
        );
    };
    select(&apps, &deck, 1);
    assert!(apps.windows.presented(WindowId(2)));
    assert!(!apps.windows.presented(WindowId(2)));
    select(&apps, &deck, 2);
    deck.sync(vec![(WindowId(2), ()), (WindowId(1), ())]);
    apps.refresh_windows(roots(&p, &[2, 1]), t);
    select(&apps, &deck, 2);
    deck.sync(vec![(WindowId(1), ())]);
    apps.refresh_windows(roots(&p, &[1]), t);
    select(&apps, &deck, 1);
    assert!(!apps.windows.presented(WindowId(2)));
}

#[test]
fn desktop_metadata_can_label_an_external_window_but_cannot_claim_a_launch() {
    let t = Instant::now();
    let mut apps = model(t);
    let deck = wm(&[1, 2]);
    let mut roots = roots(&peer(123, t), &[2]);
    roots[0].reported = Some(AppKey(2));
    roots.insert(0, Root::new(WindowId(1), None, Some(AppKey(1))));
    apps.refresh_windows(roots, t);
    apps.windows.presented(WindowId(1));
    assert_eq!(apps.owner(WindowId(2)), Some(AppKey(1)));
    assert_eq!(apps.confirmed_task(&deck, AppKey(2)), None);
    assert_eq!(apps.confirmed_task(&deck, AppKey(1)), Some(TaskId(2)));
    assert_eq!(apps.history_order(), [AppKey(1)]);
    apps.refresh_windows(vec![Root::new(WindowId(1), None, Some(AppKey(1)))], t);
    assert_eq!(apps.reported_task(&deck, AppKey(1)), Some(TaskId(1)));
    assert_eq!(apps.launch_target(&deck, RunId(1), None), None);
    assert!(apps.history_order().is_empty());
}

#[test]
fn a_short_lived_wrapper_stays_pending_and_its_token_associates_only_one_connection() {
    let t = Instant::now();
    let mut apps = model(t);
    apps.runs[0].process = Process::Exited { success: true };
    let deck = wm(&[1, 2, 3]);
    assert_eq!(
        apps.select(&deck, AppKey(1), Intent::Activate, t),
        Selection::Await(RunId(1))
    );
    assert_eq!(
        apps.select(&deck, AppKey(1), Intent::Activate, t + LAUNCH_TIMEOUT),
        Selection::Start
    );
    let p = peer(99, t);
    let mut windows = roots(&p, &[1, 2]);
    windows.push(Root::new(WindowId(3), None, None));
    apps.refresh_windows(windows, t);
    assert_eq!(
        apps.launch_target(&deck, RunId(1), Some(TaskId(2))),
        Some(TaskId(2))
    );
    assert_eq!(apps.windows.owned(RunId(1)).count(), 2);
    assert_eq!(apps.owner(WindowId(3)), None);
    assert_eq!(
        apps.windows
            .get(WindowId(2))
            .unwrap()
            .binding
            .unwrap()
            .origin,
        Origin::Token
    );
    assert!(!apps.windows.activated(WindowId(2), RunId(2)));
    apps.runs[0].process = Process::Exited { success: false };
    apps.refresh_windows(vec![], t);
    assert!(!apps.runs[0].should_reopen(t));
}
#[test]
fn revealing_a_window_consumes_launch_authority_before_the_fade_ends() {
    use crate::{
        launcher::{Opening, Origin},
        panel::{Panel, Rotation},
        shell_ui::Atlas,
    };
    let panel = Panel::new((1440, 3120).into(), Rotation::Upright, false);
    let token = "one-shot".to_owned().into();
    let mut opening = Opening::new(
        Origin::Card([0.5, 0.5]),
        RunId(7),
        Some(token),
        Atlas::new(&panel),
        0.,
        0,
    );
    assert!(opening.expanding() && opening.waiting() && opening.animating());
    assert!(!opening.finish_expansion(opening.start));
    let now = opening.start + cheetah_look::LAUNCH_EXPAND;
    assert!(opening.finish_expansion(now));
    assert!(opening.waiting() && !opening.expanding() && !opening.animating());
    assert_eq!(opening.grant().unwrap().as_str(), "one-shot");
    opening.reveal(now);
    assert!(opening.animating() && !opening.waiting() && opening.grant().is_none());
    assert!(!opening.finish_expansion(now + cheetah_look::LAUNCH_FADE));
    assert_eq!(opening.revealed_at(), Some(now));
}

#[test]
fn a_new_run_cannot_consume_an_old_launch_reply() {
    let t = Instant::now();
    let mut first = run(t);
    first.process = Process::Failed;
    let mut second = run(t);
    second.id = RunId(2);
    let mut apps = Applications::default();
    apps.runs.extend([first, second]);
    assert!(apps.failed(RunId(1)));
    assert!(!apps.failed(RunId(2)));
    assert_eq!(apps.pending(AppKey(1), Intent::Activate, t), Some(RunId(2)));
    let late = t + LAUNCH_TIMEOUT * 2;
    assert_eq!(
        apps.pending(AppKey(1), Intent::Activate, late),
        Some(RunId(2))
    );
    apps.runs[1].process = Process::Exited { success: true };
    assert_eq!(apps.pending(AppKey(1), Intent::Activate, late), None);
}

#[test]
fn a_slow_child_is_reused_until_it_maps_but_can_be_launched_again_after_close() {
    let t = Instant::now();
    let mut apps = model(t);
    let late = t + LAUNCH_TIMEOUT + Duration::from_secs(8);
    let ordinary = |apps: &Applications, deck: &WindowManager<()>| {
        apps.select(deck, AppKey(1), Intent::Activate, late)
    };
    assert_eq!(ordinary(&apps, &wm(&[])), Selection::Await(RunId(1)));
    apps.refresh_windows(roots(&peer(123, late), &[1]), late);
    assert_eq!(ordinary(&apps, &wm(&[1])), Selection::Activate(TaskId(1)));
    apps.refresh_windows(Vec::new(), late);
    assert_eq!(ordinary(&apps, &wm(&[])), Selection::Start);
}

#[test]
fn a_new_window_request_can_be_served_by_the_existing_browser() {
    let t = Instant::now();
    let mut apps = model(t);
    let p = peer(123, t);
    let mut deck = wm(&[1, 2]);
    apps.refresh_windows(roots(&p, &[1, 2]), t);
    apps.windows.presented(WindowId(2));
    assert_eq!(
        apps.select(&deck, AppKey(1), Intent::NewWindow, t),
        Selection::Start
    );
    let mut helper = run(t);
    helper.id = RunId(2);
    helper.process = Process::Exited { success: true };
    helper.goal = Goal::new(Intent::NewWindow, &apps.windows);
    apps.runs.push(helper);
    assert_eq!(
        apps.select(&deck, AppKey(1), Intent::NewWindow, t),
        Selection::Await(RunId(2))
    );
    assert_eq!(
        apps.select(&deck, AppKey(1), Intent::Activate, t),
        Selection::Activate(TaskId(2))
    );
    assert_eq!(apps.launch_target(&deck, RunId(2), Some(TaskId(1))), None);
    deck.sync(vec![
        (WindowId(1), ()),
        (WindowId(2), ()),
        (WindowId(3), ()),
    ]);
    apps.refresh_windows(roots(&p, &[1, 2, 3]), t);
    assert_eq!(apps.launch_target(&deck, RunId(2), None), Some(TaskId(3)));
    assert_eq!(apps.windows.owned(RunId(1)).count(), 3);
    assert_eq!(
        apps.select(&deck, AppKey(1), Intent::NewWindow, t),
        Selection::Start
    );
}

#[test]
fn one_visible_window_protects_all_processes_of_the_application() {
    use activity::{Activity, IDLE_AFTER};
    let t = Instant::now();
    let mut apps = model(t);
    let mut second = run(t);
    second.id = RunId(2);
    second.process = Process::Running {
        pid: 456,
        exit: mpsc::channel().1,
    };
    apps.runs.push(second);
    let mut windows = roots(&peer(123, t), &[1]);
    windows.extend(roots(&peer(456, t), &[2]));
    apps.refresh_windows(windows, t);
    apps.visibility.sample(WindowId(1), false, false, t);
    assert_eq!(apps.activity(AppKey(1)), None);
    apps.visibility.sample(WindowId(2), true, true, t);
    assert_eq!(apps.activity(AppKey(1)), Some(Activity::Foreground));
    apps.visibility
        .sample(WindowId(2), false, true, t + IDLE_AFTER);
    assert_eq!(apps.activity(AppKey(1)), Some(Activity::Visible));
    let last = t + IDLE_AFTER;
    apps.visibility.sample(WindowId(2), false, false, last);
    let all_hidden = apps.activity(AppKey(1)).unwrap();
    assert_eq!(all_hidden.idle_since(last), None);
    assert_eq!(all_hidden.idle_since(last + IDLE_AFTER), Some(last));
}

#[test]
fn a_client_hint_cannot_replace_a_pending_launch_or_consume_a_saved_card() {
    let t = Instant::now();
    let mut apps = model(t);
    let mut deck = wm(&[1]);
    apps.refresh_windows(vec![Root::new(WindowId(1), None, Some(AppKey(1)))], t);
    assert_eq!(
        apps.select(&deck, AppKey(1), Intent::Activate, t),
        Selection::Await(RunId(1))
    );
    apps.runs.clear();
    assert_eq!(
        apps.select(&deck, AppKey(1), Intent::Activate, t),
        Selection::Activate(TaskId(1))
    );
    deck.set_reopen(&[Reopen {
        app: AppKey(1),
        reason: Recovery::PreviousSession,
    }]);
    assert_eq!(
        apps.select(&deck, AppKey(1), Intent::Activate, t),
        Selection::Start
    );
    assert!(apps.confirmed_task(&deck, AppKey(1)).is_none());
}

#[test]
fn an_old_scope_reply_cannot_bind_a_remapped_root_or_another_run() {
    let t = Instant::now();
    let mut apps = model(t);
    apps.refresh_windows(roots(&peer(455, t), &[3]), t);
    for stale in [
        vec![(WindowId(2), RunId(1))],
        vec![(WindowId(3), RunId(44))],
        vec![(WindowId(3), RunId(1)), (WindowId(3), RunId(2))],
    ] {
        let (tx, rx) = mpsc::channel();
        tx.send(stale).unwrap();
        apps.membership = Some(rx);
        assert!(!apps.poll_membership());
    }
    assert_eq!(apps.owner(WindowId(3)), None);
}

#[test]
fn last_presentation_orders_history_across_programs_ignoring_external_windows() {
    let t = Instant::now();
    let mut apps = model(t);
    let mut second = run(t);
    second.id = RunId(2);
    second.app = AppKey(2);
    second.process = Process::Running {
        pid: 456,
        exit: mpsc::channel().1,
    };
    apps.runs.push(second);
    let mut windows = roots(&peer(123, t), &[1]);
    windows.extend(roots(&peer(456, t), &[2]));
    windows.push(Root::new(WindowId(3), None, Some(AppKey(3))));
    apps.refresh_windows(windows, t);
    assert_eq!(apps.history_order(), [AppKey(2), AppKey(1)]);
    apps.windows.presented(WindowId(1));
    apps.windows.presented(WindowId(3));
    assert_eq!(apps.history_order(), [AppKey(1), AppKey(2)]);
    apps.windows.presented(WindowId(2));
    assert_eq!(apps.history_order(), [AppKey(2), AppKey(1)]);
}

proptest::proptest! {
    #[test]
    fn selection_agrees_with_the_last_presented_surviving_window(
        events in proptest::collection::vec((0u8..4,1u64..9),1..48)
    ) {
        use proptest::prelude::*;
        let t=Instant::now();
        let mut apps=model(t);
        let mut deck=WindowManager::default();
        let mut ids=Vec::<WindowId>::new();
        let mut visits=Vec::<WindowId>::new();
        for (event,raw) in events {
            let id=WindowId(raw);
            match event {
                0 if !ids.contains(&id) => {
                    ids.push(id);
                    let mut root=Root::new(id,None,Some(AppKey(7)));
                    root.binding=Some(Binding{run:RunId(1),origin:Origin::Token});
                    apps.windows.roots.push(root);
                }
                1 => {
                    visits.retain(|w|*w!=id);
                    ids.retain(|w|*w!=id);
                    apps.windows.roots.retain(|w|w.id!=id);
                }
                2 => {
                    if ids.contains(&id) {
                        visits.retain(|w|*w!=id);
                        visits.push(id);
                    }
                    apps.windows.presented(id);
                }
                3 => {
                    ids.reverse();
                    apps.windows.roots.reverse();
                }
                _ => {}
            }
            deck.sync(ids.iter().copied().map(|w| (w,())).collect());
            let expected=visits.last().or_else(||ids.first()).copied()
                .and_then(|w|deck.task_for_window(w));
            prop_assert_eq!(apps.confirmed_task(&deck,AppKey(1)),expected);
            prop_assert_eq!(apps.confirmed_task(&deck,AppKey(7)),None);
        }
    }
}

#[test]
fn stopping_ends_a_program_but_never_the_one_with_androids_windows() {
    use std::{os::unix::process::ExitStatusExt, process::Command};
    let t = Instant::now();
    let sleeper = || Command::new("sleep").arg("60").spawn().unwrap();
    let mut child = sleeper();
    let mut apps = model(t);
    apps.runs[0].process = Process::Running {
        pid: child.id(),
        exit: mpsc::channel().1,
    };
    apps.refresh_windows(roots(&peer(child.id(), t), &[1]), t);
    assert!(apps.running(AppKey(1)) && !apps.running(AppKey(2)));
    assert!(apps.stop(AppKey(2), t).is_empty());
    assert!(child.try_wait().unwrap().is_none());
    assert!(apps.stop(AppKey(1), t).is_empty());
    assert_eq!(child.wait().unwrap().signal(), Some(9));

    let mut droidloom = sleeper();
    let mut apps = android_model(t);
    let windows = [(1, "org.example.maps"), (2, "org.example.chat")];
    let roots = android(&peer(droidloom.id(), t), &windows, &apps.catalog);
    apps.refresh_windows(roots, t);
    assert_eq!(apps.stop(AppKey(1), t), [WindowId(2)]);
    std::thread::sleep(Duration::from_millis(50));
    assert!(droidloom.try_wait().unwrap().is_none());
    droidloom.kill().unwrap();
    droidloom.wait().unwrap();
}
