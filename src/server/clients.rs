//! Access belongs to the connection. No application name, PID or sandbox
//! metadata can opt an ordinary connection into a private role. A program's
//! name decides one thing only: whether its windows are Android's.
use super::Server;
use smithay::{
    reexports::{
        rustix::net::sockopt::socket_peercred,
        wayland_server::{
            Client, DisplayHandle, ListeningSocket, Resource, backend::ClientData,
            protocol::wl_surface::WlSurface,
        },
    },
    wayland::{
        compositor::CompositorClientState,
        security_context::{
            SecurityContext, SecurityContextHandler, SecurityContextListenerSource,
        },
        session_lock::SessionLockManagerState,
    },
};
use std::{
    ffi::OsStr,
    io,
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Command, Stdio},
    sync::Arc,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Desktop,
    /// droidloom's program, one connection for the windows of every Android
    /// application. The same access as Desktop.
    Android,
    Restricted,
    Keyboard,
    Layer,
    Locker,
    #[cfg(any(feature = "phone", test))]
    Editor,
}

pub(super) struct ClientState {
    pub role: Role,
    connected: std::time::Instant,
    pub compositor: CompositorClientState,
}

impl ClientData for ClientState {}

#[derive(Clone, Debug)]
pub struct ApplicationPeer {
    pub client: smithay::reexports::wayland_server::backend::ClientId,
    pub pid: u32,
    pub connected: std::time::Instant,
}

impl Role {
    fn of(client: &Client) -> Option<Self> {
        client.get_data::<ClientState>().map(|s| s.role)
    }

    pub(super) fn keyboard(client: &Client) -> bool {
        Self::of(client) == Some(Self::Keyboard)
    }

    pub(super) fn desktop(client: &Client) -> bool {
        matches!(Self::of(client), Some(Self::Desktop | Self::Android))
    }

    /// Whoever takes the name gets Android's Back key, and no more access.
    fn ordinary(socket: &UnixStream) -> Self {
        let program = socket_peercred(socket)
            .map(|peer| format!("/proc/{}/exe", peer.pid.as_raw_nonzero()))
            .map_err(io::Error::from)
            .and_then(std::fs::read_link);
        if program.is_ok_and(|exe| exe.file_name() == Some(OsStr::new("droidloom-wayland"))) {
            Self::Android
        } else {
            Self::Desktop
        }
    }

    pub(super) fn layers(client: &Client) -> bool {
        matches!(Self::of(client), Some(Self::Keyboard | Self::Layer))
    }

    #[cfg(any(feature = "phone", test))]
    pub(super) fn editor(client: &Client) -> bool {
        Self::of(client) == Some(Self::Editor)
    }

    pub(super) fn insert(self, dh: &mut DisplayHandle, socket: UnixStream) -> io::Result<()> {
        dh.insert_client(
            socket,
            Arc::new(ClientState {
                role: self,
                connected: std::time::Instant::now(),
                compositor: Default::default(),
            }),
        )?;
        Ok(())
    }

    pub(super) fn socket(self, dh: &mut DisplayHandle) -> io::Result<UnixStream> {
        let (server, client) = UnixStream::pair()?;
        self.insert(dh, server)?;
        Ok(client)
    }
}

/// A window of an Android application. Its app ID is the package.
pub fn android(surface: &WlSurface) -> bool {
    surface.client().as_ref().and_then(Role::of) == Some(Role::Android)
}

impl Server {
    /// Only the kernel's connection credentials can associate a directly
    /// launched child with its own windows. Helpers have separate roles.
    pub fn application_peer(&self, surface: &WlSurface) -> Option<ApplicationPeer> {
        let client = surface.client()?;
        if !Role::desktop(&client) {
            return None;
        }
        let pid = u32::try_from(client.get_credentials(&self.dh).ok()?.pid).ok()?;
        Some(ApplicationPeer {
            client: client.id(),
            pid,
            connected: client.get_data::<ClientState>()?.connected,
        })
    }

    pub fn accept(&mut self, listener: &ListeningSocket) -> io::Result<()> {
        while let Some(stream) = listener.accept()? {
            Role::ordinary(&stream).insert(&mut self.dh, stream)?;
        }
        Ok(())
    }

    #[cfg(feature = "phone")]
    pub fn editor_socket(&mut self) -> io::Result<UnixStream> {
        Role::Editor.socket(&mut self.dh)
    }

    pub fn spawn_keyboard(&mut self, program: &OsStr, display: &OsStr) -> io::Result<Child> {
        // Squeekboard has a dark style for this theme, to go with the shell.
        self.helper(Role::Keyboard, program, display)?
            .env("GTK_THEME", "Adwaita:dark")
            .spawn()
    }

    pub fn spawn_layer(&mut self, program: &OsStr, display: &OsStr) -> io::Result<Child> {
        self.helper(Role::Layer, program, display)?.spawn()
    }

    pub fn locker_command(&mut self, program: &OsStr, display: &OsStr) -> io::Result<Command> {
        self.helper(Role::Locker, program, display)
    }

    fn helper(&mut self, role: Role, program: &OsStr, display: &OsStr) -> io::Result<Command> {
        let socket = role.socket(&mut self.dh)?;
        // Squeekboard uses the GDK connection for all three globals. Pass
        // the socket as stdin in this child only. A second connection via
        // WAYLAND_DISPLAY always has the ordinary desktop role.
        let mut command = Command::new(program);
        command
            .stdin(Stdio::from(OwnedFd::from(socket)))
            .env("WAYLAND_SOCKET", "0")
            .env("WAYLAND_DISPLAY", display);
        Ok(command)
    }

    pub fn enable_session_lock(&mut self) {
        self.lock_manager = Some(SessionLockManagerState::new::<Self, _>(
            &self.dh,
            |client| Role::of(client) == Some(Role::Locker),
        ));
    }
}

impl SecurityContextHandler for Server {
    fn context_created(&mut self, source: SecurityContextListenerSource, _: SecurityContext) {
        // Smithay unregisters both descriptors on closure of the lifetime
        // FD. Existing clients retain their restricted role until disconnect.
        if let Err(e) = self
            .protocol_loop
            .insert_source(source, |socket, _, server| {
                if let Err(e) = Role::Restricted.insert(&mut server.dh, socket) {
                    tracing::warn!(%e, "accept restricted client");
                }
            })
        {
            tracing::warn!(%e, "register security context listener");
        }
    }
}

smithay::delegate_security_context!(Server);
