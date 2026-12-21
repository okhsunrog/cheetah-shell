//! Resolve one shell state into a single set of grants. The live projection
//! can revoke an old grant. Only a completed frame can supply a hit target.
use crate::{
    focus::KeyboardTarget,
    power_menu::Menu,
    state::ShellState,
    wm::{TaskId, View},
};

/// The highest owner of the seat, independent of transient non-modal UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Dark,
    Lock,
    Power(Menu),
    Cover,
    Shade,
    CardMenu,
    Workspace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clients {
    Blocked,
    Layers,
    Application(TaskId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Surface {
    Protected,
    Cover,
    Desktop(View),
}

/// Projected from ShellState on demand. No mutable copy is kept by an
/// adapter. The frame freezes the projection used to build it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    surface: Surface,
    scope: Scope,
    keyboard: KeyboardTarget,
    clients: Clients,
}

impl Policy {
    pub fn scope(self) -> Scope {
        self.scope
    }
    pub fn keyboard(self) -> KeyboardTarget {
        self.keyboard
    }
    pub fn permits_task(self, id: TaskId) -> bool {
        self.clients == Clients::Application(id)
    }
    pub fn permits_power(self) -> bool {
        self.scope == Scope::Power(Menu::Ready)
    }
    pub fn view(self) -> Option<View> {
        match self.surface {
            Surface::Desktop(view) => Some(view),
            _ => None,
        }
    }

    pub fn accepts_layers(self) -> bool {
        !matches!(self.clients, Clients::Blocked)
    }
    pub fn accepts_notices(self) -> bool {
        matches!(
            self.scope,
            Scope::Workspace | Scope::Shade | Scope::CardMenu
        )
    }
}

impl ShellState {
    pub fn policy(&self) -> Policy {
        let surface = if self.lock.held() || self.dark() {
            Surface::Protected
        } else if self.covered() {
            Surface::Cover
        } else {
            Surface::Desktop(self.wm.view())
        };
        let scope = match (surface, self.overlays.power) {
            (Surface::Protected, _) if self.dark() => Scope::Dark,
            (Surface::Protected, _) => Scope::Lock,
            (_, Some(menu)) => Scope::Power(menu),
            (Surface::Cover, _) => Scope::Cover,
            (Surface::Desktop(_), _) if self.shade.engaged() => Scope::Shade,
            (Surface::Desktop(_), _) if self.cards.selected.is_some() => Scope::CardMenu,
            (Surface::Desktop(_), _) => Scope::Workspace,
        };
        let clients = match (scope, surface) {
            (Scope::Workspace, Surface::Desktop(_)) if self.opening.is_some() => Clients::Blocked,
            (Scope::Workspace, Surface::Desktop(View::Application(id)))
                if !self.drawer.engaged() && !self.settings_active() =>
            {
                Clients::Application(id)
            }
            (Scope::Workspace, _) => Clients::Layers,
            _ => Clients::Blocked,
        };
        let keyboard = match scope {
            Scope::Dark | Scope::Cover => KeyboardTarget::Blocked,
            Scope::Lock => KeyboardTarget::Lock,
            Scope::Power(_) | Scope::Shade | Scope::CardMenu => KeyboardTarget::Shell,
            Scope::Workspace if clients == Clients::Blocked => KeyboardTarget::Shell,
            Scope::Workspace if self.layer_focus.is_some() => KeyboardTarget::Layer,
            Scope::Workspace
                if self.editing && (self.drawer.position >= 0.99 || self.settings_active()) =>
            {
                KeyboardTarget::Editor
            }
            Scope::Workspace if matches!(clients, Clients::Application(_)) => {
                KeyboardTarget::Application
            }
            Scope::Workspace => KeyboardTarget::Shell,
        };
        Policy {
            surface,
            scope,
            clients,
            keyboard,
        }
    }
}

/// Groups with different picking semantics share one back-to-front order.
/// A group's internal order is owned by the relevant tree (Wayland, Slint,
/// recents, or the floating system stack). Rendering and picking exhaustively
/// match this enum. Protected output has no desktop groups at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plane {
    Background,
    LowerLayers,
    Applications,
    Settings,
    Cards,
    Drawer,
    UpperLayers,
    Opening,
    Shade,
    Status,
    Navigation,
    Cover,
    System,
}

impl Policy {
    pub fn planes(self) -> &'static [Plane] {
        use Plane::*;
        match self.surface {
            Surface::Protected => &[],
            Surface::Cover => &[Cover, System],
            Surface::Desktop(_) => &[
                Background,
                LowerLayers,
                Applications,
                Settings,
                Cards,
                Drawer,
                UpperLayers,
                Opening,
                Shade,
                Status,
                Navigation,
                System,
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::LockView;

    #[test]
    fn a_lock_revokes_every_desktop_grant_even_before_a_layout() {
        let mut s = ShellState::new(false);
        s.show_power_menu(std::time::Instant::now());
        s.show_volume();
        assert_eq!(s.policy().scope, Scope::Power(Menu::Ready));
        s.lock = LockView::sealed();
        let policy = s.policy();
        assert!(policy.planes().is_empty());
        assert_eq!(policy.clients, Clients::Blocked);
        assert_eq!(policy.keyboard, KeyboardTarget::Lock);
        s.toggle_screen_power();
        assert_eq!(s.policy().keyboard, KeyboardTarget::Blocked);
        s.toggle_screen_power();
        assert_eq!(s.policy().keyboard, KeyboardTarget::Lock);
    }

    #[test]
    fn transient_layers_do_not_replace_modal_ownership() {
        let t = std::time::Instant::now();
        for covered in [true, false] {
            let mut s = ShellState::new(covered);
            s.show_volume();
            let before = s.policy();
            s.show_power_menu(t);
            let modal = s.policy();
            assert_eq!(modal.view(), before.view());
            assert!(!modal.accepts_layers() && !modal.accepts_notices());
            assert_eq!(modal.keyboard, KeyboardTarget::Shell);
            s.show_volume();
            assert_eq!(s.policy(), modal);
            s.close_power_menu();
            assert_eq!(s.policy(), before);
            assert!(s.overlays.volume_until.is_some());
        }
    }
}
