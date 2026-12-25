//! A short conversation with the sound server. PipeWire speaks PulseAudio's
//! protocol. A server that does not answer costs a few seconds, not a thread
//! that asks without end.
use anyhow::{Context as _, Result, ensure};
use libpulse_binding::{
    callbacks::ListResult,
    context::{Context, FlagSet, State},
    def::{SinkState, SourceState},
    mainloop::standard::Mainloop,
    operation::{self, Operation},
    proplist::Proplist,
    time::MicroSeconds,
    volume::ChannelVolumes,
};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};

/// For everything that is asked in one conversation.
const LIMIT: Duration = Duration::from_secs(3);

pub struct Sink {
    pub index: u32,
    pub name: String,
    pub description: Option<String>,
    pub mute: bool,
    pub volume: ChannelVolumes,
    pub properties: Proplist,
    running: bool,
}

pub struct Server {
    // Dropped before the loop that it belongs to.
    context: Context,
    mainloop: Mainloop,
    until: Instant,
}

impl Server {
    pub fn connect() -> Result<Self> {
        Self::connect_to(None, LIMIT)
    }

    fn connect_to(address: Option<&str>, limit: Duration) -> Result<Self> {
        let mainloop = Mainloop::new().context("sound client")?;
        let context = Context::new(&mainloop, "Cheetah Shell").context("sound client")?;
        let mut server = Self {
            context,
            mainloop,
            until: Instant::now() + limit,
        };
        server
            .context
            .connect(address, FlagSet::NOAUTOSPAWN, None)
            .context("reach the sound server")?;
        loop {
            match server.context.get_state() {
                State::Ready => return Ok(server),
                State::Failed | State::Terminated => {
                    anyhow::bail!("the sound server refuses: {}", server.context.errno())
                }
                _ => server.turn()?,
            }
        }
    }

    /// Sleeps until the server says something, or for the rest of the limit.
    fn turn(&mut self) -> Result<()> {
        let left = self.until.saturating_duration_since(Instant::now());
        ensure!(!left.is_zero(), "the sound server does not answer");
        self.mainloop
            .prepare(Some(MicroSeconds(left.as_micros() as u64)))?;
        self.mainloop.poll()?;
        self.mainloop.dispatch()?;
        Ok(())
    }

    fn wait<G: ?Sized>(&mut self, operation: Operation<G>) -> Result<()> {
        loop {
            match operation.get_state() {
                operation::State::Done => return Ok(()),
                operation::State::Cancelled => anyhow::bail!("the sound server went away"),
                operation::State::Running => self.turn()?,
            }
        }
    }

    pub fn sinks(&mut self) -> Result<Vec<Sink>> {
        let found = Rc::new(RefCell::new(Vec::new()));
        let list = found.clone();
        let asked = self.context.introspect().get_sink_info_list(move |entry| {
            if let ListResult::Item(sink) = entry
                && let Some(name) = &sink.name
            {
                list.borrow_mut().push(Sink {
                    index: sink.index,
                    name: name.to_string(),
                    description: sink.description.as_ref().map(ToString::to_string),
                    mute: sink.mute,
                    volume: sink.volume,
                    properties: sink.proplist.clone(),
                    running: sink.state == SinkState::Running,
                });
            }
        });
        self.wait(asked)?;
        Ok(found.take())
    }

    pub fn default_sink(&mut self) -> Result<String> {
        let found = Rc::new(RefCell::new(None));
        let name = found.clone();
        let asked = self.context.introspect().get_server_info(move |info| {
            *name.borrow_mut() = info.default_sink_name.as_ref().map(ToString::to_string);
        });
        self.wait(asked)?;
        found.take().context("no default output")
    }

    /// Something is heard or recorded. Reading along with an output is not.
    pub fn busy(&mut self) -> Result<bool> {
        if self.sinks()?.iter().any(|sink| sink.running) {
            return Ok(true);
        }
        let found = Rc::new(RefCell::new(false));
        let recording = found.clone();
        let asked = self
            .context
            .introspect()
            .get_source_info_list(move |entry| {
                if let ListResult::Item(source) = entry {
                    *recording.borrow_mut() |=
                        source.monitor_of_sink.is_none() && source.state == SourceState::Running;
                }
            });
        self.wait(asked)?;
        Ok(found.take())
    }

    fn change<G: ?Sized>(
        &mut self,
        ask: impl FnOnce(&mut Context, Box<dyn FnMut(bool)>) -> Operation<G>,
    ) -> Result<()> {
        let accepted = Rc::new(RefCell::new(false));
        let answer = accepted.clone();
        let asked = ask(
            &mut self.context,
            Box::new(move |ok| *answer.borrow_mut() = ok),
        );
        self.wait(asked)?;
        ensure!(accepted.take(), "the sound server refuses the change");
        Ok(())
    }

    pub fn set_mute(&mut self, sink: u32, mute: bool) -> Result<()> {
        self.change(|c, done| {
            c.introspect()
                .set_sink_mute_by_index(sink, mute, Some(done))
        })
    }

    pub fn set_volume(&mut self, sink: u32, volume: &ChannelVolumes) -> Result<()> {
        self.change(|c, done| {
            c.introspect()
                .set_sink_volume_by_index(sink, volume, Some(done))
        })
    }

    pub fn set_default_sink(&mut self, name: &str) -> Result<()> {
        self.change(|c, done| c.set_default_sink(name, done))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.context.disconnect();
    }
}

#[test]
fn a_server_that_does_not_answer_costs_the_limit_and_no_more() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pulse");
    let _silent = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let start = Instant::now();
    let limit = Duration::from_millis(300);
    let address = format!("unix:{}", path.display());
    let error = Server::connect_to(Some(&address), limit).err().unwrap();
    assert!(error.to_string().contains("does not answer"), "{error}");
    assert!((limit..limit * 5).contains(&start.elapsed()));
}
