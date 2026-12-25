//! Settings of other programs, through the `dconf` command that comes with
//! their database. The values are GVariant text.
use crate::services::Services;
use anyhow::{Context, Result, ensure};
use std::{process::Command, sync::mpsc::Receiver, time::Duration};

async fn run(args: Vec<String>) -> Result<String> {
    let mut command = Command::new("dconf");
    command
        .args(&args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped());
    let child = crate::services::spawn_process(command, true).await?;
    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .context("dconf does not answer")??;
    ensure!(output.status.success(), "dconf {args:?}: {}", output.status);
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Empty if nobody has set it. `change` is written first.
pub fn request(
    services: &Services,
    key: &'static str,
    change: Option<String>,
) -> Receiver<Result<String>> {
    services.request(move |_| async move {
        if let Some(value) = change {
            run(vec!["write".into(), key.into(), value]).await?;
        }
        run(vec!["read".into(), key.into()]).await
    })
}

/// One key for a page. It is read when the page opens, and again after each
/// change, so the page shows what applications see.
#[derive(Default)]
pub struct Key {
    looking: bool,
    reply: Option<Receiver<Result<String>>>,
    change: Option<String>,
}

impl Key {
    pub fn set(&mut self, value: String) {
        self.change = Some(value);
    }

    /// A value that has just been read.
    pub fn update(
        &mut self,
        services: &Services,
        key: &'static str,
        looking: bool,
    ) -> Option<Result<String>> {
        let entered = looking && !self.looking;
        self.looking = looking;
        let answer = self.reply.as_ref().and_then(|r| r.try_recv().ok());
        if answer.is_some() {
            self.reply = None;
        }
        if self.reply.is_none() && (entered || self.change.is_some()) {
            self.reply = Some(request(services, key, self.change.take()));
            // What was read before the change is old.
            return None;
        }
        answer
    }
}
