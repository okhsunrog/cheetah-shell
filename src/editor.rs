//! Give Slint's in-process editor a Wayland text-input focus. Its private
//! surface has no buffer, toplevel role, scanout allocation or renderer.
use anyhow::Result;
use smithay::input::keyboard::xkb;
use smithay::reexports::calloop::{LoopHandle, channel};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use wayland_client::{
    Connection, Dispatch, QueueHandle, WEnum, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_compositor, wl_keyboard, wl_registry, wl_seat, wl_surface},
};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3, zwp_text_input_v3 as ti,
};

#[derive(Default, Debug)]
pub struct Edit {
    commit: Option<String>,
    preedit: Option<(String, i32, i32)>,
    delete: Option<(u32, u32)>,
}
impl Edit {
    pub fn apply(self, window: &slint::Window) {
        use i_slint_core::input::{InternalKeyEvent, KeyEventType};
        use slint::platform::WindowEvent;
        if self.commit.is_some() || self.delete.is_some() {
            let mut event = InternalKeyEvent {
                event_type: KeyEventType::CommitComposition,
                replacement_range: self
                    .delete
                    .map(|(before, after)| -(before as i32)..after as i32),
                ..Default::default()
            };
            event.key_event.text = self.commit.unwrap_or_default().into();
            window.dispatch_event(WindowEvent::internal(event));
        }
        if let Some((text, start, end)) = self.preedit {
            window.dispatch_event(WindowEvent::internal(InternalKeyEvent {
                event_type: KeyEventType::UpdateComposition,
                preedit_text: text.into(),
                preedit_selection: (start >= 0 && end >= 0).then_some(start..end),
                ..Default::default()
            }));
        }
    }
}

#[derive(Clone, Default, PartialEq)]
pub struct Surrounding {
    pub password: bool,
    pub text: String,
    pub cursor: i32,
    pub anchor: i32,
}
impl Surrounding {
    fn send(&self, input: &ti::ZwpTextInputV3) {
        if self.password {
            input.set_content_type(
                ti::ContentHint::HiddenText | ti::ContentHint::SensitiveData,
                ti::ContentPurpose::Password,
            );
        } else {
            input.set_content_type(ti::ContentHint::None, ti::ContentPurpose::Normal);
        }
        // text-input-v3 bounds each surrounding-text message to 4000 bytes.
        if self.text.len() <= 4000 {
            input.set_surrounding_text(self.text.clone(), self.cursor, self.anchor);
        } else {
            input.set_surrounding_text(String::new(), 0, 0);
        }
    }
}
#[derive(Default)]
struct Shared {
    input: Option<(ti::ZwpTextInputV3, Connection)>,
    surrounding: Surrounding,
}
#[derive(Clone, Default)]
pub struct Editor(Arc<Mutex<Shared>>);

impl Editor {
    /// `tapped` repeats the wish for a keyboard for a field that has the focus.
    pub fn update(&self, surrounding: Surrounding, tapped: bool) {
        let mut state = self.0.lock().unwrap();
        if surrounding == state.surrounding && !tapped {
            return;
        }
        state.surrounding = surrounding;
        if let Some((input, connection)) = &state.input {
            if tapped {
                input.enable();
            }
            state.surrounding.send(input);
            input.commit();
            let _ = connection.flush();
        }
    }
    pub fn connect(
        &self,
        socket: UnixStream,
        events: &LoopHandle<'_, crate::state::ShellState>,
    ) -> Result<()> {
        let (send, receive) = channel::channel();
        events
            .insert_source(receive, |ev, _, state| {
                if let channel::Event::Msg(ev) = ev
                    && state.keyboard_target() == crate::focus::KeyboardTarget::Editor
                {
                    state.router.events.push(ev);
                    state.requests.request(crate::scheduler::Reason::Shell);
                }
            })
            .map_err(|e| anyhow::anyhow!(e.error))?;
        let editor = self.clone();
        std::thread::Builder::new()
            .name("shell-text-input".into())
            .spawn(move || {
                if let Err(e) = Client::run(socket, editor, send) {
                    tracing::warn!(%e, "shell text-input connection ended");
                }
            })?;
        Ok(())
    }
}
struct Client {
    editor: Editor,
    send: channel::Sender<crate::input::ShellEvent>,
    pending: Edit,
    keys: Option<xkb::State>,
}
impl Client {
    fn run(
        socket: UnixStream,
        editor: Editor,
        send: channel::Sender<crate::input::ShellEvent>,
    ) -> Result<()> {
        let conn = Connection::from_socket(socket)?;
        let (globals, mut queue) = registry_queue_init::<Self>(&conn)?;
        let q = queue.handle();
        let seat: wl_seat::WlSeat = globals.bind(&q, 1..=7, ())?;
        let comp: wl_compositor::WlCompositor = globals.bind(&q, 1..=4, ())?;
        let manager: ZwpTextInputManagerV3 = globals.bind(&q, 1..=1, ())?;
        let _keyboard = seat.get_keyboard(&q, ());
        let _input = manager.get_text_input(&seat, &q, ());
        let _surface = comp.create_surface(&q, ());
        let mut client = Self {
            editor,
            send,
            pending: Edit::default(),
            keys: None,
        };
        loop {
            queue.blocking_dispatch(&mut client)?;
        }
    }
}
impl Dispatch<ti::ZwpTextInputV3, ()> for Client {
    fn event(
        s: &mut Self,
        input: &ti::ZwpTextInputV3,
        ev: ti::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            ti::Event::Enter { .. } => {
                let mut state = s.editor.0.lock().unwrap();
                input.enable();
                state.surrounding.send(input);
                input.commit();
                state.input = Some((input.clone(), conn.clone()));
            }
            ti::Event::Leave { .. } => {
                s.editor.0.lock().unwrap().input = None;
                s.pending = Edit::default();
            }
            ti::Event::CommitString { text } => s.pending.commit = text,
            ti::Event::PreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                s.pending.preedit = Some((text.unwrap_or_default(), cursor_begin, cursor_end));
            }
            ti::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                s.pending.delete = Some((before_length, after_length));
            }
            ti::Event::Done { .. } => {
                let edit = std::mem::take(&mut s.pending);
                if edit.commit.is_some() || edit.delete.is_some() || edit.preedit.is_some() {
                    let _ = s.send.send(crate::input::ShellEvent::Edit(edit));
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for Client {
    fn event(
        s: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        ev: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let mut map = String::new();
                if std::fs::File::from(fd)
                    .take(u64::from(size))
                    .read_to_string(&mut map)
                    .is_ok()
                {
                    if map.ends_with('\0') {
                        map.pop();
                    }
                    s.keys = xkb::Keymap::new_from_string(
                        &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
                        map,
                        xkb::KEYMAP_FORMAT_TEXT_V1,
                        xkb::KEYMAP_COMPILE_NO_FLAGS,
                    )
                    .map(|k| xkb::State::new(&k));
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                if let Some(keys) = &mut s.keys {
                    keys.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                let Some(keys) = &s.keys else { return };
                let code = (key + 8).into();
                let named = match keys.key_get_one_sym(code).raw() {
                    xkb::keysyms::KEY_BackSpace => Some(slint::platform::Key::Backspace),
                    xkb::keysyms::KEY_Delete => Some(slint::platform::Key::Delete),
                    xkb::keysyms::KEY_Left => Some(slint::platform::Key::LeftArrow),
                    xkb::keysyms::KEY_Right => Some(slint::platform::Key::RightArrow),
                    _ => None,
                };
                let text = named
                    .map(|k| char::from(k).to_string())
                    .unwrap_or_else(|| keys.key_get_utf8(code));
                if !text.is_empty() && !text.chars().any(char::is_control) || named.is_some() {
                    let _ = s.send.send(crate::input::ShellEvent::Key(text));
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Client {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wl_seat::WlSeat);
delegate_noop!(Client: ignore ZwpTextInputManagerV3);
