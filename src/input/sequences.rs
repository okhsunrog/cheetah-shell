//! Exercise the real routing and physics without selecting a preferred UX.
use super::*;
use crate::{
    panel::{Panel, Rotation},
    shell_ui::Atlas,
};
use proptest::prelude::*;

#[derive(Clone, Debug)]
enum Op {
    Finger(usize, [u16; 2]),
    Release(usize),
    Cancel,
    Advance(u16),
    Windows(usize),
    Rotate,
}
fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        6 => (0..3usize, prop::array::uniform2(0..=1000u16)).prop_map(|(id,xy)|Op::Finger(id,xy)),
        3 => (0..3usize).prop_map(Op::Release),
        1 => Just(Op::Cancel),
        3 => (1..=600u16).prop_map(Op::Advance),
        1 => (0..6usize).prop_map(Op::Windows),
        1 => Just(Op::Rotate),
    ]
}

fn geometry(input: &mut Input, landscape: bool) {
    let (size, rotation) = if landscape {
        ((3120, 1440), Rotation::Right)
    } else {
        ((1440, 3120), Rotation::Upright)
    };
    let panel = Panel::new(size.into(), rotation, true);
    input.touch_transform = rotation.transform();
    input.configure_geometry(&panel, Atlas::new(&panel));
}

proptest! {
    #[test]
    fn contacts_and_geometry_remain_consistent(ops in prop::collection::vec(op(),1..100)){
        check_sequence(ops)?;
    }
}

fn check_sequence(ops: Vec<Op>) -> Result<(), TestCaseError> {
    let mut input = Input::new(false);
    let mut landscape = false;
    geometry(&mut input, landscape);
    let mut held = [false; 3];
    let mut count = 1;
    input.wm.lift.reconcile(count, 0.);
    let start = Instant::now();
    let mut ms = 0;
    for action in ops.into_iter().chain([Op::Cancel]) {
        ms += 1;
        let now = start + Duration::from_millis(ms);
        match action {
            Op::Finger(id, xy) => {
                let p = xy.map(|v| f64::from(v) / 1000.);
                let slot = Some(id as u32).into();
                let sample = if held[id] {
                    Touch::Motion(slot, p)
                } else {
                    Touch::Down(slot, p)
                };
                held[id] = true;
                input.touch(sample, ms * 1000, now);
            }
            Op::Release(id) => {
                if std::mem::take(&mut held[id]) {
                    input.touch(Touch::Up(Some(id as u32).into()), ms * 1000, now);
                }
            }
            Op::Advance(dt) => {
                ms += u64::from(dt);
                let t = start + Duration::from_millis(ms);
                input.wm.lift.animate(t);
                input.drawer.tick(t);
                input.shade.tick(t);
            }
            Op::Windows(n) => {
                count = n;
                input.wm.lift.reconcile(n, 0.);
            }
            Op::Cancel | Op::Rotate => {
                input.touch(Touch::Cancel, ms * 1000, now);
                held.fill(false);
                if matches!(action, Op::Rotate) {
                    landscape = !landscape;
                    geometry(&mut input, landscape);
                }
            }
        }
        prop_assert!(input.wm.lift.row.is_finite());
        for value in [
            input.drawer.position,
            input.shade.position,
            input.wm.lift.scale(),
        ] {
            prop_assert!((0.0..=1.0).contains(&value));
        }
        prop_assert!(input.wm.lift.active_index().is_none_or(|i| i < count));
        prop_assert!(input.wm.lift.close_request.take().is_none_or(|i| i < count));
        prop_assert!(input.app_slots.is_empty() || input.touch_slot.is_none());
        for slot in input.app_slots.iter().chain(input.touch_slot.iter()) {
            prop_assert!((0..3).any(|i| held[i] && *slot == Some(i as u32).into()));
        }
        if !held.contains(&true) {
            prop_assert!(
                input.contact.is_none() && input.app_slots.is_empty() && input.touch_slot.is_none()
            );
        }
        input.events.clear();
        input.client_events.clear();
    }
    Ok(())
}
