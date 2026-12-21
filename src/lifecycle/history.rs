//! Store only launchable desktop entry IDs. On startup re-resolve each ID
//! against the installed catalog. A record can never contain a launch command.
use super::*;
use crate::{launcher::SETTINGS_ID, services::preferences::Edit};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub(super) const LIMIT: usize = 12;
const MAX_BYTES: u64 = 8192;
const FILE: &str = "tasks-v1.json";

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Saved {
    desktop_ids: Vec<String>,
}

#[derive(Default)]
pub(super) struct History {
    dir: Option<PathBuf>,
    last: Vec<String>,
}

fn valid(id: &str) -> bool {
    id != SETTINGS_ID
        && id.len() <= 512
        && !id.contains('/')
        && crate::services::preferences::valid_id(id)
}

fn directory() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .map(|p| p.join("cheetah-shell"))
}

fn load(dir: &Path) -> anyhow::Result<Vec<String>> {
    let file = match fs::File::open(dir.join(FILE)) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= MAX_BYTES as usize,
        "oversized session history"
    );
    let saved: Saved = serde_json::from_slice(&bytes)?;
    Ok(saved.desktop_ids)
}

pub(crate) fn write(dir: &Path, ids: Vec<String>) -> anyhow::Result<()> {
    anyhow::ensure!(
        ids.len() <= LIMIT && ids.iter().all(|s| valid(s)),
        "invalid task history"
    );
    fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    let data = serde_json::to_vec(&Saved { desktop_ids: ids })?;
    anyhow::ensure!(
        data.len() <= MAX_BYTES as usize,
        "oversized session history"
    );
    file.write_all(&data)?;
    file.persist(dir.join(FILE))?;
    Ok(())
}

fn resolve<'a>(saved: &[String], catalog: impl Iterator<Item = &'a str> + Clone) -> Vec<Reopen> {
    let mut seen = HashSet::new();
    saved
        .iter()
        .filter(|s| valid(s) && seen.insert(*s))
        .filter_map(|id| {
            let app = AppKey(catalog.clone().position(|name| name == id)?);
            Some(Reopen {
                app,
                reason: Recovery::PreviousSession,
            })
        })
        .take(LIMIT)
        .collect()
}

impl History {
    pub fn init(&mut self, apps: &[App]) -> Vec<Reopen> {
        self.dir = directory();
        let Some(dir) = self.dir.as_deref() else {
            return vec![];
        };
        self.last = load(dir).unwrap_or_else(|e| {
            tracing::warn!(%e,"restore task list");
            vec![]
        });
        resolve(&self.last, apps.iter().map(|a| a.id.as_str()))
    }

    pub fn publish(
        &mut self,
        ids: impl Iterator<Item = AppKey>,
        apps: &[App],
        services: &Services,
    ) {
        let Some(dir) = &self.dir else {
            return;
        };
        let mut seen = HashSet::new();
        let ids: Vec<_> = ids
            .filter(|a| seen.insert(*a))
            .map(|a| &apps[a.0].id)
            .filter(|s| valid(s))
            .take(LIMIT)
            .cloned()
            .collect();
        if ids != self.last {
            self.last = ids.clone();
            services.save(Edit::TaskHistory(dir.clone(), ids));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn previous_session_is_data_only_private_and_catalog_bound() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let missing = "org.example.Missing";
        let id = "org.example.Photo";
        write(dir, vec![missing.into(), id.into(), id.into()]).unwrap();
        assert_eq!(
            fs::metadata(dir.join(FILE)).unwrap().permissions().mode() & 0o077,
            0
        );
        let saved = load(dir).unwrap();
        assert_eq!(
            resolve(&saved, [SETTINGS_ID, id].into_iter()),
            [Reopen {
                app: AppKey(1),
                reason: Recovery::PreviousSession
            }]
        );
        assert!(write(dir, vec!["/bin/program".into()]).is_err());
        assert_eq!(load(dir).unwrap(), saved);
        fs::write(dir.join(FILE), br#"{"desktop_ids":[],"command":"ignored"}"#).unwrap();
        assert!(load(dir).is_err());
        fs::write(dir.join(FILE), vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        assert!(load(dir).is_err());
    }
}
