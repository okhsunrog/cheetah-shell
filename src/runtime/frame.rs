//! Build the next scene only when both the output and client layout permit it.
use super::Compositor;
use crate::{
    launcher, layout,
    panel::Panel,
    recents,
    scene::Plan,
    scheduler::{Reason, Requests},
    server::Activation,
    shell_ui,
    snapshot::SceneSnapshot,
};
use anyhow::Result;
use slint::ComponentHandle as _;
use std::{rc::Rc, time::Instant};

pub(super) struct PreparedFrame {
    pub started: Instant,
    pub requests: Requests,
    content: Content,
}

enum Content {
    Protected {
        panel: Panel,
        snapshot: Rc<SceneSnapshot>,
    },
    Desktop {
        snapshot: Rc<SceneSnapshot>,
        paint: Plan,
    },
}

impl PreparedFrame {
    pub fn panel(&self) -> Panel {
        match &self.content {
            Content::Protected { panel, .. } => *panel,
            Content::Desktop { paint, .. } => paint.panel,
        }
    }

    pub fn snapshot(&self) -> &Rc<SceneSnapshot> {
        match &self.content {
            Content::Protected { snapshot, .. } | Content::Desktop { snapshot, .. } => snapshot,
        }
    }

    pub fn paint(&self) -> Option<&Plan> {
        match &self.content {
            Content::Protected { .. } => None,
            Content::Desktop { paint, .. } => Some(paint),
        }
    }

    #[cfg(feature = "phone")]
    pub fn direct(&self) -> Option<crate::scene::DirectScanout<'_>> {
        self.paint()?.direct(self.snapshot())
    }
}

impl Compositor {
    pub(super) fn prepare(&mut self, mut requests: Requests) -> Result<Option<PreparedFrame>> {
        let started = Instant::now();
        let Some(mut panel) = self.configure_geometry(&mut requests) else {
            return Ok(None);
        };
        self.server.layout_layers(&mut panel);
        self.server.configure_work_area(&panel);
        if self.server.lock.held() {
            self.server.layout.cancel_wait();
        } else {
            if !self
                .server
                .layout_ready(&self.shell, &mut requests, Instant::now())
            {
                self.probes.count(cheetah_shell::timing::Event::LayoutWait);
                // Keep scanning out the last frame. Do not bind a render target,
                // publish routing metadata or consume presentation feedback.
                return Ok(None);
            }
        }
        self.shell.touch_transform = self.output.transform();
        let atlas = shell_ui::Atlas::new(&panel);
        let settings = self.shell.wm.settings_index().is_some();
        if self.bar.resize(atlas.with_settings(settings)) {
            // The session asks for that in its next update.
            self.shell.requests.request(Reason::Shell);
        }
        self.shell.configure_geometry(&panel, self.bar.atlas);
        self.shell.media.line = self.bar.media_line();
        let shade =
            self.shell.shade.position > 0. && !self.shell.covered() && !self.server.lock.held();
        let now = self.shell.motion_time(started);
        self.bar.place_notices(&mut self.shell.list, shade, now);
        let prefs = self.bar.bar.global::<shell_ui::Preferences>();
        self.shell.light.settings_y =
            (prefs.get_section() == shell_ui::Section::Display).then(|| {
                f64::from(prefs.get_header_height() + prefs.get_light_y() + prefs.get_scroll_y())
            });
        if self.server.lock.held() {
            self.shell.cards = Default::default();
            self.shell.router.events.clear();
            return Ok(Some(PreparedFrame {
                started,
                requests,
                content: Content::Protected {
                    panel,
                    snapshot: Rc::new(SceneSnapshot::lock(self.server.lock.surface(), &panel)),
                },
            }));
        }
        let mut snapshot = self.desktop_scene(&panel);
        let mut paint = Plan::build(&snapshot).expect("desktop layout");
        self.bar
            .paint_tiles(self.backend.renderer().map(|r| &*r), &paint)?;
        let layout = snapshot.shell.as_mut().unwrap();
        if layout.revision != self.bar.revision {
            requests.request(Reason::Shell);
            layout.revision = self.bar.revision;
            layout.list_inset = self.bar.list_inset;
            // A scroll texture can be rebased when its overscan runs out.
            // Keep the new sampling offset in this very submission.
            if layout.list_offset != self.bar.list_offset() {
                layout.list_offset = self.bar.list_offset();
                paint = Plan::build(&snapshot).unwrap();
            }
        }
        Ok(Some(PreparedFrame {
            started,
            requests,
            content: Content::Desktop {
                snapshot: Rc::new(snapshot),
                paint,
            },
        }))
    }

    fn desktop_scene(&mut self, panel: &Panel) -> SceneSnapshot {
        let expanding = self
            .shell
            .opening
            .as_ref()
            .is_some_and(launcher::Opening::expanding);
        let activation = if expanding {
            None
        } else {
            self.server
                .take_activation(&self.shell.wm, self.shell.launch_grant())
        };
        let activated = match activation {
            Some(Activation::Launch(id)) => {
                self.shell.apps.answered(&self.shell.wm, id, Instant::now());
                Some(id)
            }
            Some(Activation::Client(id)) => {
                self.shell
                    .wm
                    .activate(id, self.shell.motion_time(Instant::now()));
                self.shell.drawer = Default::default();
                None
            }
            None => None,
        };
        if self
            .session
            .focus_launch(&mut self.shell, &mut self.bar, activated)
        {
            self.bar.bar.set_launch_notice(shell_ui::LaunchNotice::None);
            self.bar.invalidate_chrome();
        }
        if recents::update(&mut self.shell, &mut self.bar, panel) {
            self.bar.invalidate_sprites();
        }
        #[cfg(feature = "phone")]
        {
            self.shell.editing = self.keyboard.is_some() && self.bar.editing();
        }
        let plan = self
            .shell
            .focus_plan(self.server.dialogs(), self.server.editor_surface.as_ref());
        let active = plan.active.as_ref();
        if self
            .server
            .apply_focus(&plan, self.start.elapsed().as_millis() as u32)
        {
            self.shell.router.forget_client_touch();
        }
        if self.probes.bench && self.shell.wm.tasks().iter().any(|t| t.surface().is_some()) {
            // Same fullscreen-to-overview trajectory on every run.
            self.shell.wm.lift.progress = 0.5
                - 0.5 * (self.probes.intervals.len() as f64 * std::f64::consts::TAU / 120.).cos();
        }
        let fullscreen = active.is_some_and(|s| self.server.layout.fullscreen(s));
        let layout = layout::ShellFrame::new(
            &self.shell,
            *panel,
            self.bar.atlas,
            self.bar.revision,
            self.bar.list_offset(),
            self.bar.list_inset,
            fullscreen,
        );
        SceneSnapshot::build(layout, self.server.dialogs(), self.server.placed_layers())
            .inspect_with(&self.shell)
    }
}
