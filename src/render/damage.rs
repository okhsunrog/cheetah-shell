//! Convert a plan and buffer age into the portions of the target to repair.
use crate::{
    panel::{Panel, Rect, rect},
    scene::{Clip, Plan, Reuse},
};
use smithay::{
    backend::renderer::{damage::OutputDamageTracker, element::Element},
    utils::{Rectangle, Transform},
};
use std::collections::VecDeque;

// The drawer translates a cached Slint texture over a stationary home screen.
// Keep the visible height for each recent KMS submission so buffer age tells
// us which portion of the acquired scanout buffer already has the right pixels.
#[derive(Clone, Copy, PartialEq)]
struct DrawerFrame {
    signature: (Panel, u64, Transform),
    shown: i32,
}
/// Number of consecutive submitted stationary frames with the same strip.
/// A buffer of age N already contains the current strip after N such frames.
#[derive(Default)]
struct StatusHistory {
    revision: u64,
    frames: usize,
}

impl StatusHistory {
    fn repair(&mut self, revision: u64, age: usize) -> bool {
        if self.revision != revision {
            self.revision = revision;
            self.frames = 0;
        }
        let stale = age == 0 || self.frames < age;
        self.frames = self.frames.saturating_add(1);
        stale
    }
}

#[derive(Default)]
pub(crate) struct History {
    tracker: Option<OutputDamageTracker>,
    previous: Option<(Panel, Transform)>,
    status: StatusHistory,
    drawer: VecDeque<DrawerFrame>,
}

pub(crate) struct Damage {
    pub output: Vec<Rect>,
    pub work: Vec<Rect>,
    background: Option<Vec<Rect>>,
    clear: Option<Vec<Rect>>,
}
impl Damage {
    pub fn full(full: Rect, work: Rect) -> Self {
        Self {
            output: vec![full],
            work: vec![work],
            background: None,
            clear: None,
        }
    }
    pub fn clear(&self) -> &[Rect] {
        self.clear.as_deref().unwrap_or(&self.output)
    }
    pub fn for_clip(&self, clip: Clip) -> &[Rect] {
        match clip {
            Clip::Output => &self.output,
            Clip::Work => &self.work,
            Clip::Background => self.background.as_deref().unwrap_or(&self.output),
        }
    }
}

fn include(damage: &mut Vec<Rect>, area: Rect) {
    if !area.is_empty() && !damage.iter().any(|r| r.contains_rect(area)) {
        // Overlapping clips would blend antialiased glyphs twice.
        *damage = Rectangle::subtract_rects_many_in_place(std::mem::take(damage), [area]);
        damage.push(area);
    }
}

impl History {
    pub fn repair(
        &mut self,
        plan: &Plan,
        elements: &[impl Element],
        revision: u64,
        transform: Transform,
        age: usize,
    ) -> anyhow::Result<Damage> {
        let p = plan.panel;
        let size = p.output_size;
        let full = Rectangle::from_size(size);
        let mut output = vec![full];
        let mut background = None;
        let mut clear = None;
        if matches!(plan.reuse, Reuse::Stationary) {
            let geometry = (p, transform);
            let preserve = self.previous == Some(geometry);
            self.previous = Some(geometry);
            if !preserve {
                self.status = StatusHistory::default();
                self.tracker = Some(OutputDamageTracker::new(
                    transform.invert().transform_size(size),
                    1.,
                    transform.invert(),
                ));
            }
            let (changed, _) = self
                .tracker
                .as_mut()
                .unwrap()
                .damage_output(if preserve { age } else { 0 }, elements)?;
            if preserve {
                output = changed.cloned().unwrap_or_default();
            }
            if self.status.repair(revision, age) {
                include(&mut output, p.status);
            }
        } else {
            self.previous = None;
            self.tracker = None;
        }
        if let Reuse::Translating { shown, opaque } = plan.reuse {
            let signature = (p, revision, transform);
            if let Some(old) = age.checked_sub(1).and_then(|i| self.drawer.get(i))
                && let Some(last) = self.drawer.front()
                && last.signature == signature
                && old.signature == signature
            {
                output.clear();
                if old.shown != shown || last.shown != shown {
                    let h = old.shown.max(last.shown).max(shown);
                    output.push(rect(
                        p.app.loc.x,
                        p.app.loc.y + p.app.size.h - h,
                        p.app.size.w,
                        h,
                    ));
                }
            }
            self.drawer.truncate(3);
            self.drawer.push_front(DrawerFrame { signature, shown });
            // The work area receives an opaque backdrop. Leave enough
            // of it under rounded corners when reusing old pixels.
            clear = Some(Rectangle::subtract_rects_many_in_place(
                output.clone(),
                [p.app],
            ));
            if let Some(opaque) = opaque {
                background = Some(Rectangle::subtract_rects_many_in_place(
                    output.clone(),
                    [opaque],
                ));
            }
        } else {
            self.drawer.clear();
        }
        if !p.handle.is_empty() && output.iter().any(|r| r.overlaps(p.handle)) {
            include(&mut output, p.handle);
            if let Some(background) = &mut background {
                include(background, p.handle);
            }
        }
        let work = output
            .iter()
            .filter_map(|r| r.intersection(p.app))
            .collect();
        Ok(Damage {
            output,
            work,
            background,
            clear,
        })
    }
}
#[cfg(test)]
#[test]
fn status_repair_follows_buffer_age() {
    let mut history = StatusHistory::default();
    assert!(history.repair(1, 0));
    assert!(!history.repair(1, 1));
    assert!(history.repair(2, 1));
    assert!(history.repair(2, 2));
    assert!(history.repair(2, 3));
    assert!(!history.repair(2, 3));
    assert!(history.repair(2, 0));
    assert!(history.repair(3, 2));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{layout::ShellFrame, panel::Rotation, shell_ui::Atlas, state::ShellState};

    fn sheet(position: f64) -> Plan {
        let p = Panel::new((1440, 3120).into(), Rotation::Upright, false);
        let a = Atlas::new(&p);
        let mut shell = ShellState::new(false);
        shell.configure_geometry(&p, a);
        shell.drawer.position = position;
        let f = ShellFrame::new(&shell, p, a, 0, 0, 0, false);
        Plan::desktop::<()>(&f, &[], false)
    }

    #[test]
    fn sheet_repair_covers_the_last_presented_and_reacquired_positions() {
        let mut history = History::default();
        let mut repair = |position, revision, age| {
            history
                .repair(
                    &sheet(position),
                    &[] as &[super::super::clients::Card<
                        smithay::backend::renderer::gles::GlesRenderer,
                    >],
                    revision,
                    Transform::Normal,
                    age,
                )
                .unwrap()
                .output
        };
        let p = sheet(0.).panel;
        let full = Rectangle::from_size(p.output_size);
        assert_eq!(repair(0., 1, 0), [full]);
        assert_eq!(repair(1., 1, 1), [p.app]);
        assert_eq!(repair(0., 1, 2), [p.app]); // previous frame showed the full sheet
        assert_eq!(repair(0., 1, 2), [p.app]); // acquired buffer still has it
        assert!(repair(0., 1, 1).is_empty());
        assert_eq!(repair(0., 2, 1), [full]);
        assert_eq!(repair(0., 2, 0), [full]);
    }

    #[test]
    fn overlapping_clips_never_blend_the_status_strip_twice() {
        let mut areas = vec![rect(20, 0, 70, 100), rect(0, 0, 10, 5)];
        let strip = rect(0, 0, 90, 25);
        include(&mut areas, strip);
        assert_eq!(areas.len(), 2);
        assert!(!areas[0].overlaps(areas[1]));
        assert!(areas.contains(&strip));
        assert!(areas.contains(&rect(20, 25, 70, 75)));
    }
}
