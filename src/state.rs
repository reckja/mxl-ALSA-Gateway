//! The IS-05 connections, kept in `STATE_DIR` so they survive a restart (the
//! platform expects a function to come back as it was).

use std::path::Path;

use mxl_nmos::SavedConnection;

const FILE: &str = "connections.json";

/// Write the connections atomically (temporary file, then rename).
pub fn save_connections(dir: &Path, all: &[SavedConnection]) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let text = serde_json::to_vec_pretty(all).map_err(|e| e.to_string())?;
    let tmp = dir.join(format!("{FILE}.tmp"));
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, dir.join(FILE)).map_err(|e| e.to_string())
}

/// The saved connections; none when the file is missing or unreadable.
pub fn load_connections(dir: &Path) -> Vec<SavedConnection> {
    std::fs::read(dir.join(FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mxl_nmos::{ActiveConnection, Role};

    #[test]
    fn connections_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_connections(dir.path()).is_empty());
        let saved = vec![SavedConnection {
            role: Role::Sender,
            key: "capture-1".into(),
            active: ActiveConnection {
                master_enable: true,
                ..Default::default()
            },
        }];
        save_connections(dir.path(), &saved).unwrap();
        assert_eq!(load_connections(dir.path()), saved);
    }

    #[test]
    fn a_broken_file_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), b"{not json").unwrap();
        assert!(load_connections(dir.path()).is_empty());
    }
}
