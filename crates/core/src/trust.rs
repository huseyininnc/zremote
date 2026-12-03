use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::Fingerprint;

/// Devices allowed to connect, kept as `<fingerprint hex> <device name>` lines.
pub struct TrustStore {
    path: PathBuf,
    entries: BTreeMap<String, String>,
}

impl TrustStore {
    pub fn load(path: PathBuf) -> Result<Self> {
        let mut entries = BTreeMap::new();
        match fs::read_to_string(&path) {
            Ok(text) => {
                for line in text.lines() {
                    let (fp, name) = line.split_once(' ').unwrap_or((line, ""));
                    if Fingerprint::from_hex(fp).is_some() {
                        entries.insert(fp.to_owned(), name.to_owned());
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("reading {path:?}")),
        }
        Ok(Self { path, entries })
    }

    pub fn contains(&self, fp: &Fingerprint) -> bool {
        self.entries.contains_key(&fp.to_hex())
    }

    pub fn add(&mut self, fp: &Fingerprint, name: &str) -> Result<()> {
        let name = name.replace(['\n', '\r'], " ");
        self.entries.insert(fp.to_hex(), name);
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let text: String = self
            .entries
            .iter()
            .map(|(fp, name)| format!("{fp} {name}\n"))
            .collect();
        fs::write(&self.path, text).with_context(|| format!("writing {:?}", self.path))
    }

    pub fn devices(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn added_device_survives_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted");
        let fp = Fingerprint([3; 32]);
        let mut store = TrustStore::load(path.clone()).unwrap();
        assert!(!store.contains(&fp));
        store.add(&fp, "CMF Phone 1").unwrap();
        let store = TrustStore::load(path).unwrap();
        assert!(store.contains(&fp));
        assert_eq!(store.devices().next().unwrap().1, "CMF Phone 1");
    }
}
