//! Navigation, keyboard delivery and Wayland activation are distinct.
//! Choose the recipient here. Server applies it to the seat and selection.
use crate::{server::Dialogs, state::ShellState, wm::Task};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum KeyboardTarget {
    Blocked,
    Lock,
    Shell,
    Editor,
    Layer,
    Application,
}

pub struct FocusPlan {
    pub active: Option<WlSurface>,
    pub keyboard: Option<WlSurface>,
}

impl ShellState {
    /// Consult current policy even between frames. The seat may still hold
    /// the previous focus until the next display submission.
    pub fn keyboard_target(&self) -> KeyboardTarget {
        use KeyboardTarget::*;
        if self.dark {
            return Blocked;
        }
        if self.locked {
            return Lock;
        }
        if self.covered {
            return Blocked;
        }
        if self.shade.engaged() || self.cards.selected.is_some() {
            return Shell;
        }
        if self.layer_focus.is_some() {
            return Layer;
        }
        if self.drawer.engaged() || self.settings_active() {
            if self.editing && (self.drawer.position >= 0.99 || self.settings_active()) {
                return Editor;
            }
            return Shell;
        }
        if self.wm.active().is_some() {
            Application
        } else {
            Shell
        }
    }

    pub fn focus_plan(&self, dialogs: &Dialogs, editor: Option<&WlSurface>) -> FocusPlan {
        let active = self
            .wm
            .active()
            .and_then(Task::surface)
            .filter(|_| !self.dark && !self.covered && !self.locked);
        let keyboard = match self.keyboard_target() {
            KeyboardTarget::Application => {
                active.map(|root| dialogs.get(root).and_then(|d| d.last()).unwrap_or(root))
            }
            KeyboardTarget::Editor => editor,
            KeyboardTarget::Layer => self.layer_focus.as_ref(),
            _ => None,
        };
        FocusPlan {
            active: active.cloned(),
            keyboard: keyboard.cloned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn editor_focus_requires_a_visible_text_surface() {
        let mut shell = ShellState::new(false);
        let t = Instant::now();
        shell.show_settings(t);
        shell.wm.lift.animate(t + Duration::from_secs(2));
        shell.editing = true;
        assert_eq!(shell.keyboard_target(), KeyboardTarget::Editor);
        shell.shade.open(t);
        assert_eq!(shell.keyboard_target(), KeyboardTarget::Shell);
        shell.covered = true;
        assert_eq!(shell.keyboard_target(), KeyboardTarget::Blocked);
        shell.locked = true;
        assert_eq!(shell.keyboard_target(), KeyboardTarget::Lock);
        shell.dark = true;
        assert_eq!(shell.keyboard_target(), KeyboardTarget::Blocked);
    }
}
