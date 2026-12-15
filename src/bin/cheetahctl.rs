//! One local request per connection. Only the CLI sees screenshot paths.
#[path = "../control_path.rs"]
mod control_path;
use anyhow::{Context, Result, bail, ensure};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

const HELP: &str = "cheetahctl (requires cheetah-shell --test-mode)
  inspect [focus|tasks|scene|textures|gesture]           JSON state
  activate TASK_ID | close TASK_ID
  scene home|drawer|shade|overview|app|settings
  pause | resume | advance 100ms
  rotate 0|90|180|270
  status HH:MM PERCENT | status system
  tune [reset | NAME NUMBER]
  touch down|move SLOT X Y | touch up SLOT | touch cancel
  pointer move X Y | pointer down|up | pointer scroll DY
  key EVDEV_CODE                  press and release
  screenshot FILE.png | quit
Coordinates are physical pixels in the current orientation.";

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let Some(command) = args.next() else {
        println!("{HELP}");
        return Ok(());
    };
    if command == "-h" || command == "--help" {
        println!("{HELP}");
        return Ok(());
    }
    let mut request = command
        .into_string()
        .map_err(|_| anyhow::anyhow!("invalid command"))?;
    let output = if request == "screenshot" {
        let path = args.next().context("missing output file")?;
        ensure!(args.next().is_none(), "expected a single output file");
        Some(path)
    } else {
        for arg in args {
            request.push(' ');
            request.push_str(arg.to_str().context("invalid argument")?);
        }
        None
    };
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
    if let Some(path) = output {
        ensure!(
            response.starts_with(b"\x89PNG\r\n\x1a\n") && response.ends_with(b"IEND\xaeB`\x82"),
            "incomplete PNG"
        );
        std::fs::write(path, response)?;
    } else {
        ensure!(response.ends_with(b"\n"), "incomplete reply");
        std::io::stdout().write_all(&response)?;
    }
    Ok(())
}
