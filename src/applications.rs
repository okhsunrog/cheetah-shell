//! The list of applications in Settings, and what can be done with one.
//! Nothing here installs or removes: the configuration of the system does that.
use crate::{
    launcher::{Intent, Origin, SETTINGS_ID},
    lifecycle::Catalog,
    services::{Services, preferences::Edit},
    shell_ui::{Action, ApplicationRow, AppsUi, Preferences, Section, ShellUi},
    state::ShellState,
    wm::{AppKey, WindowId},
};
use slint::{ComponentHandle, Model, VecModel};
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashSet},
    rc::Rc,
    sync::RwLock,
    time::Instant,
};

/// Desktop IDs, one in a line, as in the other lists of applications.
pub const HIDDEN: &str = "hidden-apps";
const MUTED: &str = "muted-apps";

/// By its index in the catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Open(usize),
    Stop(usize),
    /// Whether the drawer shows it.
    Hide(usize),
    /// Whether its notifications are shown.
    Mute(usize),
    /// Whether its windows go on under the gesture bar.
    Extend(usize),
}

pub fn load(name: &str) -> BTreeSet<String> {
    let path = crate::services::preferences::config_file(name);
    path.and_then(|path| crate::monitor::read_rules(&path).ok())
        .into_iter()
        .flatten()
        .collect()
}

/// Whose notifications nobody wants. They arrive on the thread of the bus.
#[derive(Default)]
struct Muted {
    /// Desktop IDs and window classes, in lower case.
    entries: HashSet<String>,
    /// For senders that do not name their entry.
    names: HashSet<String>,
}

static SILENCED: RwLock<Option<Muted>> = RwLock::new(None);

impl Muted {
    fn new(ids: &BTreeSet<String>, catalog: &Catalog) -> Self {
        let mut muted = Self::default();
        for app in catalog.iter().filter(|app| ids.contains(&app.id)) {
            let entries = [Some(&app.id), app.startup_class.as_ref()];
            let entries = entries.into_iter().flatten().chain(&app.package);
            muted.entries.extend(entries.map(|s| s.to_lowercase()));
            muted.names.extend(app.names().map(str::to_lowercase));
        }
        muted
    }

    fn has(&self, name: &str, entry: &str) -> bool {
        let entry = entry.strip_suffix(".desktop").unwrap_or(entry);
        if entry.is_empty() {
            self.names.contains(&name.to_lowercase())
        } else {
            self.entries.contains(&entry.to_lowercase())
        }
    }
}

/// Whether a notification of the application `name` with this `desktop-entry`
/// is to be thrown away.
pub fn silenced(name: &str, entry: &str) -> bool {
    let muted = SILENCED.read().unwrap();
    muted.as_ref().is_some_and(|muted| muted.has(name, entry))
}

#[derive(Default)]
pub struct Controller {
    muted: BTreeSet<String>,
    /// The one that the muted names are from.
    catalog: Option<Rc<Catalog>>,
    /// The applications under the gesture bar, by the IDs of their windows.
    pub extended: HashSet<String>,
    /// Windows of Android that have to be asked, one after the other.
    closing: Vec<WindowId>,
    rows: Rc<VecModel<ApplicationRow>>,
}

pub fn listen(ui: &AppsUi<'_>, actions: &Rc<RefCell<Vec<Action>>>) {
    macro_rules! on {
        ($name:ident => $command:ident) => {{
            let queue = actions.clone();
            ui.$name(move |index| {
                let command = Command::$command(index as usize);
                queue.borrow_mut().push(Action::Application(command));
            });
        }};
    }
    on!(on_launch => Open);
    on!(on_stop => Stop);
    on!(on_hide => Hide);
    on!(on_mute => Mute);
    on!(on_extend => Extend);
}

/// The names a window of this application may have for `edge-to-edge`.
fn window_ids(app: &crate::launcher::App) -> BTreeSet<&str> {
    match &app.package {
        Some(package) => [package.as_str()].into(),
        None => [app.id.as_str()]
            .into_iter()
            .chain(app.startup_class.as_deref())
            .collect(),
    }
}

impl Controller {
    fn silence(&mut self, catalog: Rc<Catalog>) {
        *SILENCED.write().unwrap() = Some(Muted::new(&self.muted, &catalog));
        self.catalog = Some(catalog);
    }

    /// Returns what the launcher has to do.
    pub fn act(
        &mut self,
        command: Command,
        ui: &mut ShellUi,
        input: &mut ShellState,
        services: &Services,
    ) -> Option<Action> {
        let toggle = |set: &mut BTreeSet<String>, id: &str| {
            if !set.remove(id) {
                set.insert(id.to_owned());
            }
        };
        let apps = ui.apps.clone();
        match command {
            Command::Open(i) => {
                let tile = ui.tile(i);
                let origin = Origin::Card([0.5, 0.5]);
                return Some(Action::Launch(tile, origin, Intent::Activate));
            }
            Command::Stop(i) => {
                self.closing = input.apps.stop(AppKey(i), Instant::now());
            }
            Command::Hide(i) => {
                toggle(&mut ui.hidden, &apps[i].id);
                services.save(Edit::List(HIDDEN, ui.hidden.clone()));
                ui.update_drawer();
            }
            Command::Mute(i) => {
                toggle(&mut self.muted, &apps[i].id);
                services.save(Edit::List(MUTED, self.muted.clone()));
                self.silence(apps);
            }
            Command::Extend(i) => {
                // The card of a window toggles its own ID in the same file.
                let ids = window_ids(&apps[i]);
                let on = ids.iter().any(|id| self.extended.contains(*id));
                for id in ids {
                    if self.extended.contains(id) == on {
                        services.save(Edit::Inset(id.to_owned()));
                    }
                }
            }
        }
        None
    }

    /// Whether the page has to be painted again.
    pub fn update(&mut self, ui: &mut ShellUi, input: &mut ShellState, visible: bool) -> bool {
        let apps = ui.apps.clone();
        match &self.catalog {
            Some(catalog) if Rc::ptr_eq(catalog, &apps) => {}
            known => {
                if known.is_none() {
                    self.muted = load(MUTED);
                }
                self.silence(apps.clone());
            }
        }
        if let Some(window) = self.closing.pop() {
            if let Some(task) = input.wm.task_for_window(window) {
                input.wm.request_close(task);
            }
            input.requests.request(crate::scheduler::Reason::Shell);
        }
        let section = ui.bar.global::<Preferences>().get_section();
        if !visible || !matches!(section, Section::Apps | Section::App) {
            return false;
        }
        let rows: Vec<_> = ui
            .ordered()
            .into_iter()
            .filter(|&i| apps[i].id != SETTINGS_ID)
            .map(|i| {
                let tile = ui.tile(i);
                let app = &apps[i];
                let ids = window_ids(app);
                ApplicationRow {
                    index: i as i32,
                    title: tile.title,
                    icon: tile.icon,
                    has_icon: tile.has_icon,
                    initial: tile.initial,
                    android: tile.android,
                    running: input.apps.running(AppKey(i)),
                    hidden: ui.hidden.contains(&app.id),
                    muted: self.muted.contains(&app.id),
                    extended: ids.iter().any(|id| self.extended.contains(*id)),
                }
            })
            .collect();
        let state = ui.bar.global::<AppsUi>();
        let dirty = sync(&self.rows, &rows);
        if dirty {
            state.set_applications(self.rows.clone().into());
        }
        let selected = state.get_selected();
        let current = rows.into_iter().find(|row| row.index == selected.index);
        if current.is_none() && section == Section::App {
            // It has just been removed.
            ui.bar.global::<Preferences>().set_section(Section::Apps);
            return true;
        }
        if let Some(current) = current.filter(|current| *current != selected) {
            state.set_selected(current);
            return true;
        }
        dirty
    }
}

/// Changes only the rows that differ, a finger may be on another.
fn sync<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: &[T]) -> bool {
    if model.row_count() != rows.len() {
        model.set_vec(rows.to_vec());
        return true;
    }
    let mut changed = false;
    for (i, row) in rows.iter().enumerate() {
        if model.row_data(i).as_ref() != Some(row) {
            model.set_row_data(i, row.clone());
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::App;

    #[test]
    fn a_muted_application_is_known_by_its_entry_or_else_by_its_name() {
        let catalog = Catalog::new(vec![
            App::android("droidloom-1", "org.example.Chat"),
            App::android("droidloom-2", "org.example.maps"),
        ]);
        let muted = Muted::new(&["droidloom-1".to_owned()].into(), &catalog);
        assert!(muted.has("Anything", "droidloom-1"));
        assert!(muted.has("Anything", "droidloom-1.desktop"));
        assert!(muted.has("", "org.example.chat"));
        assert!(!muted.has("Anything", "droidloom-2"));
        let name = catalog[0].names().next().unwrap().to_owned();
        assert!(muted.has(&name, ""));
        // Its entry says more than a name that anybody can use.
        assert!(!muted.has(&name, "org.example.other"));
        assert!(!muted.has("", ""));
    }

    #[test]
    fn rows_change_in_place() {
        let model = VecModel::from(vec![1, 2, 3]);
        assert!(!sync(&model, &[1, 2, 3]));
        assert!(sync(&model, &[1, 5, 3]));
        assert!(sync(&model, &[1, 5]));
        assert_eq!(model.iter().collect::<Vec<_>>(), [1, 5]);
    }
}
