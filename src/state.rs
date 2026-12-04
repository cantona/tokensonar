// SPDX-FileCopyrightText: 2026 Su Kang Yin <paradyse@gmail.com>
// SPDX-License-Identifier: GPL-2.0-or-later

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::provider::Provider;

pub const VERSION: u32 = 1;

/// Progress through one watched X account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_match: Option<LastMatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    /// Keyed by `provider:username`, as in WATCH.
    #[serde(default)]
    pub accounts: BTreeMap<String, Account>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: VERSION,
            accounts: BTreeMap::new(),
        }
    }
}

impl State {
    pub fn last_matches(&self) -> Vec<LastMatch> {
        self.accounts
            .values()
            .filter_map(|a| a.last_match.clone())
            .collect()
    }
}

/// The newest reset post that was delivered, for `usage` and the GNOME extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastMatch {
    pub provider: Provider,
    pub username: String,
    pub id: String,
    pub url: String,
    pub label: String,
    pub text: String,
    pub created_at: DateTime<Utc>,
}

pub struct StateStore {
    path: PathBuf,
}

impl StateStore {
    pub fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
        }
    }

    pub fn load(&self) -> Result<State> {
        if !self.path.exists() {
            return Ok(State::default());
        }
        let shown = self.path.display();
        let raw = fs::read_to_string(&self.path)
            .with_context(|| format!("cannot read state file {shown}"))?;
        let value: serde_json::Value = serde_json::from_str(&raw)
            .with_context(|| format!("cannot parse state file {shown}"))?;
        if !value.is_object() {
            bail!("state file {shown} must contain a JSON object");
        }
        let Some(version) = value.get("version") else {
            bail!("state file {shown} has no version");
        };
        if version.as_u64() != Some(u64::from(VERSION)) {
            bail!(
                "state file {shown} has version {version}; this program reads {VERSION}"
            );
        }
        serde_json::from_value(value).with_context(|| {
            format!("state file {shown} does not have the expected layout")
        })
    }

    fn create_parent(&self) -> Result<()> {
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        Ok(())
    }

    /// Holds `<state>.lock` until the returned file is dropped. A second
    /// watcher (the timer next to "Check Now", or the timer next to a
    /// daemon) waits here instead of mailing the same post twice.
    pub fn lock(&self) -> Result<File> {
        self.create_parent()?;
        let mut path = self.path.clone().into_os_string();
        path.push(".lock");
        let path = PathBuf::from(path);
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        file.lock()
            .with_context(|| format!("cannot lock {}", path.display()))?;
        Ok(file)
    }

    pub fn save(&self, state: &State) -> Result<()> {
        self.create_parent()?;
        // Per process, so a writer that does not hold the lock cannot
        // interleave with this one in the same temporary file.
        let mut temporary = self.path.clone().into_os_string();
        temporary.push(format!(".{}.tmp", std::process::id()));
        let temporary = PathBuf::from(temporary);
        let body = serde_json::to_string_pretty(state)? + "\n";
        fs::write(&temporary, body)
            .with_context(|| format!("cannot write {}", temporary.display()))?;
        fs::rename(&temporary, &self.path)
            .with_context(|| format!("cannot replace {}", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_creates_parent() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(&dir.path().join("nested").join("state.json"));
        let mut state = State::default();
        state.accounts.insert(
            "claude:someone".into(),
            Account {
                last_seen_id: Some("123".into()),
                ..Account::default()
            },
        );
        store.save(&state).unwrap();
        assert_eq!(store.load().unwrap(), state);
    }

    #[test]
    fn lock_is_exclusive_until_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(&dir.path().join("nested").join("state.json"));
        let held = store.lock().unwrap();
        let other = File::options()
            .write(true)
            .open(dir.path().join("nested").join("state.json.lock"))
            .unwrap();
        assert!(other.try_lock().is_err());
        drop(held);
        assert!(other.try_lock().is_ok());
    }

    #[test]
    fn missing_file_is_empty_state() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            StateStore::new(&dir.path().join("none.json"))
                .load()
                .unwrap(),
            State::default()
        );
    }

    #[test]
    fn rejects_garbage_and_other_versions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        fs::write(&path, "[1, 2]").unwrap();
        assert!(StateStore::new(&path).load().is_err());
        fs::write(&path, "{not json").unwrap();
        assert!(StateStore::new(&path).load().is_err());
        fs::write(&path, r#"{"version": 2}"#).unwrap();
        assert!(StateStore::new(&path).load().is_err());
        fs::write(&path, r#"{"accounts": {}}"#).unwrap();
        assert!(StateStore::new(&path).load().is_err());
        fs::write(&path, r#"{"version": "1"}"#).unwrap();
        let err = StateStore::new(&path).load().unwrap_err().to_string();
        assert!(err.contains(r#"has version "1""#), "{err}");
        fs::write(&path, r#"{"version": 1, "accounts": []}"#).unwrap();
        assert!(StateStore::new(&path).load().is_err());
    }

    #[test]
    fn last_matches_skips_accounts_without_one() {
        let last = LastMatch {
            provider: Provider::Codex,
            username: "someone".into(),
            id: "98".into(),
            url: "u".into(),
            label: "Banked reset".into(),
            text: "t".into(),
            created_at: "2026-01-01T00:00:00Z".parse().unwrap(),
        };
        let mut state = State::default();
        state.accounts.insert(
            "codex:someone".into(),
            Account {
                last_match: Some(last.clone()),
                ..Account::default()
            },
        );
        state
            .accounts
            .insert("claude:other".into(), Account::default());
        assert_eq!(state.last_matches(), [last]);
    }
}
