//! What was copied outlives the application it was copied from. Wayland lets
//! the contents live there, so the shell asks for its own copy of the common
//! types at once and offers that when the application is gone.
use super::Server;
use smithay::{
    reexports::{
        calloop::channel,
        rustix::{
            event::{PollFd, PollFlags, Timespec, poll},
            pipe::{PipeFlags, pipe_with},
        },
        wayland_server::{Resource, backend::ClientId},
    },
    wayland::selection::{
        SelectionHandler, SelectionSource, SelectionTarget,
        data_device::{request_data_device_client_selection, set_data_device_selection},
    },
};
use std::{
    fs::File,
    io::{Read, Write},
    os::fd::OwnedFd,
    sync::Arc,
    time::{Duration, Instant},
};

const TYPES: [&str; 8] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "text/html",
    "text/uri-list",
    "x-special/gnome-copied-files",
    "image/png",
];
/// Password managers mark theirs with this. It should be gone with them.
const SECRET: &str = "x-kde-passwordManagerHint";
const LIMIT: usize = 8 << 20;
const PATIENCE: Duration = Duration::from_secs(5);

/// Contents by type, as the clients call it.
pub type Contents = Arc<Vec<(String, Vec<u8>)>>;

#[derive(Default)]
pub(super) struct Clipboard {
    /// Set by a client just now. Its contents can be asked for afterwards.
    fresh: Vec<String>,
    owner: Option<ClientId>,
    /// Which selection an answer belongs to.
    number: u64,
    kept: Option<Contents>,
}

fn worth_keeping(offered: &[String]) -> Vec<String> {
    if offered.iter().any(|t| t == SECRET) {
        return Vec::new();
    }
    let wanted = |t: &&String| TYPES.contains(&t.as_str());
    offered.iter().filter(wanted).cloned().collect()
}

/// Until the writer closes. None if it is too slow or has too much to say.
fn read(pipe: OwnedFd, until: Instant) -> Option<Vec<u8>> {
    let mut file = File::from(pipe);
    let mut contents = Vec::new();
    let mut part = vec![0; 65536];
    loop {
        let left = until.checked_duration_since(Instant::now())?;
        let mut wait = [PollFd::new(&file, PollFlags::IN)];
        if poll(&mut wait, Timespec::try_from(left).ok().as_ref()).ok()? == 0 {
            return None;
        }
        match file.read(&mut part).ok()? {
            0 => return Some(contents),
            n => contents.extend_from_slice(&part[..n]),
        }
        if contents.len() > LIMIT {
            return None;
        }
    }
}

impl Server {
    /// After every dispatch of the clients.
    pub fn keep_clipboard(&mut self) {
        let types = std::mem::take(&mut self.clipboard.fresh);
        if !types.is_empty()
            && let Err(e) = self.copy_clipboard(types)
        {
            tracing::warn!(%e, "keep the clipboard");
        }
        let gone = |id: &ClientId| {
            self.dh
                .backend_handle()
                .get_client_data(id.clone())
                .is_err()
        };
        if self.clipboard.owner.as_ref().is_some_and(gone) {
            self.clipboard.owner = None;
            if let Some(kept) = self.clipboard.kept.take() {
                let types = kept.iter().map(|(t, _)| t.clone()).collect();
                set_data_device_selection(&self.dh, &self.seat_handle, types, kept);
            }
        }
    }

    fn copy_clipboard(&mut self, types: Vec<String>) -> anyhow::Result<()> {
        let mut pipes = Vec::new();
        for name in types {
            let (ours, theirs) = pipe_with(PipeFlags::CLOEXEC)?;
            let asked = request_data_device_client_selection::<Self>(
                &self.seat_handle,
                name.clone(),
                theirs,
            );
            if asked.is_ok() {
                pipes.push((name, ours));
            }
        }
        let number = self.clipboard.number;
        let (send, receive) = channel::channel::<Contents>();
        self.protocol_loop
            .insert_source(receive, move |event, _, server| {
                if let channel::Event::Msg(contents) = event
                    && server.clipboard.number == number
                {
                    server.clipboard.kept = Some(contents);
                }
            })
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        std::thread::Builder::new()
            .name("clipboard".into())
            .spawn(move || {
                let until = Instant::now() + PATIENCE;
                let contents: Vec<_> = pipes
                    .into_iter()
                    .filter_map(|(name, pipe)| Some((name, read(pipe, until)?)))
                    .collect();
                if !contents.is_empty() {
                    let _ = send.send(Arc::new(contents));
                }
            })?;
        Ok(())
    }
}

impl SelectionHandler for Server {
    type SelectionUserData = Contents;

    fn new_selection(
        &mut self,
        target: SelectionTarget,
        source: Option<SelectionSource>,
        _: smithay::input::Seat<Self>,
    ) {
        if target != SelectionTarget::Clipboard {
            return;
        }
        // Only the client with the keyboard may set it.
        let focus = self.focus.as_ref().and_then(Resource::client);
        self.clipboard = Clipboard {
            fresh: source.map_or(Vec::new(), |s| worth_keeping(&s.mime_types())),
            owner: focus.map(|c| c.id()),
            number: self.clipboard.number + 1,
            kept: None,
        };
    }

    fn send_selection(
        &mut self,
        _: SelectionTarget,
        name: String,
        fd: OwnedFd,
        _: smithay::input::Seat<Self>,
        contents: &Contents,
    ) {
        let contents = contents.clone();
        // The reader may be slow, or never read.
        let writer = std::thread::Builder::new().name("clipboard".into());
        let written = writer.spawn(move || {
            if let Some((_, bytes)) = contents.iter().find(|(t, _)| *t == name) {
                let _ = File::from(fd).write_all(bytes);
            }
        });
        if let Err(e) = written {
            tracing::warn!(%e, "send the clipboard");
        }
    }
}

#[cfg(test)]
impl Server {
    pub(super) fn has_copy(&self) -> bool {
        self.clipboard.kept.is_some()
    }

    pub(super) fn offered_copy(&self) -> Option<Contents> {
        use smithay::wayland::selection::data_device::current_data_device_selection_userdata;
        current_data_device_selection_userdata(&self.seat_handle).map(|c| c.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_common_types_and_no_passwords() {
        let types =
            |all: &[&str]| worth_keeping(&all.iter().map(|t| t.to_string()).collect::<Vec<_>>());
        assert_eq!(
            types(&["text/html", "application/x-huge", "text/plain"]),
            ["text/html", "text/plain"]
        );
        assert!(types(&["text/plain", SECRET]).is_empty());
    }

    #[test]
    fn reading_ends_with_the_writer_or_the_patience() {
        let soon = || Instant::now() + Duration::from_millis(50);
        let (ours, theirs) = pipe_with(PipeFlags::CLOEXEC).unwrap();
        let mut writer = File::from(theirs);
        writer.write_all(b"copied").unwrap();
        let held = ours.try_clone().unwrap();
        assert_eq!(read(held, soon()), None, "still open");
        drop(writer);
        let (ours, theirs) = pipe_with(PipeFlags::CLOEXEC).unwrap();
        let mut writer = File::from(theirs);
        writer.write_all(b"copied").unwrap();
        drop(writer);
        assert_eq!(read(ours, soon()).unwrap(), b"copied");
        let (ours, theirs) = pipe_with(PipeFlags::CLOEXEC).unwrap();
        let flood = std::thread::spawn(move || File::from(theirs).write_all(&vec![0; LIMIT * 2]));
        assert_eq!(read(ours, Instant::now() + PATIENCE), None, "too much");
        assert!(flood.join().unwrap().is_err());
    }
}
