//! One local request per connection. Only the CLI sees screenshot paths.
use cheetah_shell::control_path;
#[path = "cheetahctl/replay.rs"]
mod replay;
#[path = "cheetahctl/timeline.rs"]
mod timeline;
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

const HELP: &str = "cheetahctl (live commands require cheetah-shell --test-mode)
  inspect [focus|tasks|lifecycle|scene|surfaces|textures|gesture|damage|stats|timeline]      JSON state
  pressure memory                  trim unused shell caches in test mode
  inspect hit X Y                   first contact and local coordinates
  overlay off|hit|surfaces|damage
  activate TASK_ID | close TASK_ID
  scene home|drawer|shade|overview|app|settings
  pause | resume | advance 100ms
  rotate 0|90|180|270
  mode 1440x3120|1080x2340        panel resolution
  status HH:MM PERCENT [SIGN ...] | status system
                                  SIGN: battery charging plugged no-wifi wifi1 to wifi4
                                  offline vpn no-vpn
  tune [reset | NAME NUMBER]
  touch down|move SLOT X Y | touch up SLOT | cancel
  pointer move X Y | pointer down|up | pointer scroll DY
  key EVDEV_CODE                  press and release
  volume up|down [press|release]  simulate a volume key without changing the host
  power press|release             the power key, held 500 ms for its menu
  record start | record stop FILE.json | replay FILE.json
  timeline FILE.html [--log SESSION.log | --json TIMELINE.json]
  screenshot FILE.png | quit
Coordinates are physical pixels in the current orientation.";

fn write_output(mut output: impl Write, bytes: &[u8]) -> Result<()> {
    match output.write_all(bytes).and_then(|_| output.flush()) {
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}

fn line(args: std::fmt::Arguments<'_>) -> Result<()> {
    write_output(std::io::stdout().lock(), format!("{args}\n").as_bytes())
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let Some(command) = args.next() else {
        return line(format_args!("{HELP}"));
    };
    if command == "-h" || command == "--help" {
        return line(format_args!("{HELP}"));
    }
    if command == "timeline" {
        return timeline::export(args);
    }
    if command == "replay" {
        let path = args.next().context("missing recording path")?;
        ensure!(args.next().is_none(), "expected a single recording");
        let state = replay::play(std::path::Path::new(&path))?;
        return line(format_args!("{state}"));
    }
    let mut request = command
        .into_string()
        .map_err(|_| anyhow::anyhow!("invalid command"))?;
    let mut output = None;
    if request == "record" {
        let op = args.next().context("expected start or stop")?;
        ensure!(op == "start" || op == "stop", "expected start or stop");
        request.push(' ');
        request.push_str(op.to_str().unwrap());
        if op == "stop" {
            output = Some(args.next().context("missing recording path")?);
        }
        ensure!(args.next().is_none(), "unexpected record argument");
    } else if request == "screenshot" {
        output = Some(args.next().context("missing output file")?);
        ensure!(args.next().is_none(), "expected a single output file");
    } else {
        for arg in args {
            request.push(' ');
            request.push_str(arg.to_str().context("invalid argument")?);
        }
    }
    let response = send(&request)?;
    if let Some(path) = output {
        if request == "screenshot" {
            ensure!(
                response.starts_with(b"\x89PNG\r\n\x1a\n") && response.ends_with(b"IEND\xaeB`\x82"),
                "incomplete PNG"
            );
        } else {
            let recording: cheetah_shell::recording::Recording = serde_json::from_slice(&response)?;
            recording.validate()?;
        }
        std::fs::write(path, response)?;
    } else {
        ensure!(response.ends_with(b"\n"), "incomplete reply");
        write_output(std::io::stdout().lock(), &response)?;
    }
    Ok(())
}

fn send(request: &str) -> Result<Vec<u8>> {
    ensure!(
        !request.contains(['\n', '\r']) && request.len() < 256,
        "invalid command"
    );
    let path = control_path::socket()?;
    let mut stream = UnixStream::connect(&path).with_context(|| {
        format!(
            "connect to {} (start cheetah-shell --test-mode)",
            path.display()
        )
    })?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    writeln!(stream, "{request}")?;
    let mut response = Vec::new();
    stream.take(32 * 1024 * 1024).read_to_end(&mut response)?;
    if let Some(error) = response.strip_prefix(b"ERR ") {
        bail!("{}", String::from_utf8_lossy(error))
    }
    Ok(response)
}

#[cfg(test)]
#[test]
fn an_early_reader_exit_is_not_a_command_failure() {
    use std::io::{Error, ErrorKind};
    struct Sink(ErrorKind);
    impl Write for Sink {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(Error::from(self.0))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    write_output(Sink(ErrorKind::BrokenPipe), b"test").unwrap();
    assert!(write_output(Sink(ErrorKind::PermissionDenied), b"test").is_err());
}
