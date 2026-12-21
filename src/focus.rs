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
        self.policy().keyboard()
    }

    pub fn focus_plan(&self, dialogs: &Dialogs, editor: Option<&WlSurface>) -> FocusPlan {
        let policy = self.policy();
        let active = self
            .wm
            .active()
            .and_then(Task::surface)
            .filter(|_| policy.view().is_some());
        let keyboard = match policy.keyboard() {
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
        shell.wake_screen = true;
        shell.toggle_screen_power();
        shell.toggle_screen_power();
        assert_eq!(shell.keyboard_target(), KeyboardTarget::Blocked);
        shell.lock = crate::server::LockView::sealed();
        assert_eq!(shell.keyboard_target(), KeyboardTarget::Lock);
        shell.toggle_screen_power();
        assert_eq!(shell.keyboard_target(), KeyboardTarget::Blocked);
    }
}
