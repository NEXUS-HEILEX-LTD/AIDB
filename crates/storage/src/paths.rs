//! Data directory resolution shared by the AIDB binaries
//!
//! Every binary honours `AIDB_DATA_DIR`. Without it, each uses its own default under
//! `~/.aidb`: the server (`aidb`) uses `~/.aidb/server`; the MCP server (`aidb-mcp`) and its
//! migration tools use `~/.aidb/mcp`. They need separate stores because RocksDB lets only one
//! process open a store at a time.
//!
//! Earlier versions used other defaults. If a binary's old default exists and the new one
//! does not, the binary keeps using the old one and says so, so no data is stranded.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Environment variable that overrides every binary's data directory
pub const DATA_DIR_ENV: &str = "AIDB_DATA_DIR";

/// The user's home directory: `$HOME`, or `%USERPROFILE%` on Windows
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// `~/.aidb/<name>`, the default data directory of one kind of binary
pub fn aidb_home(name: &str) -> PathBuf {
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".aidb")
        .join(name)
}

/// Default data directory of the REST server (`aidb`)
pub fn default_server_data_dir() -> PathBuf {
    aidb_home("server")
}

/// Default data directory of the MCP server (`aidb-mcp`) and its migration tools
pub fn default_mcp_data_dir() -> PathBuf {
    aidb_home("mcp")
}

/// Where a resolved data directory came from
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataDirSource {
    /// A command-line argument
    Argument,
    /// The `AIDB_DATA_DIR` environment variable
    Env,
    /// The binary's default
    Default,
    /// An old default that still exists while the new default does not
    Legacy,
}

/// A resolved data directory
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDir {
    pub path: PathBuf,
    pub source: DataDirSource,
    /// A message to show the user, set when an old default is in use
    pub notice: Option<String>,
}

/// Expand a leading `~` to the home directory (environment values in JSON configs are not
/// expanded by a shell)
fn expand_home(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    match (text.strip_prefix('~'), home_dir()) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) if rest.starts_with('/') || rest.starts_with('\\') => {
            home.join(&rest[1..])
        }
        _ => path.to_path_buf(),
    }
}

/// Resolve a binary's data directory
///
/// In order: `argument` (a command-line value), `env` (the value of `AIDB_DATA_DIR`), then
/// `default`, unless `default` does not exist and one of `legacy` does, in which case that
/// old directory is used and `notice` says so.
pub fn resolve_data_dir(
    argument: Option<PathBuf>,
    env: Option<OsString>,
    default: PathBuf,
    legacy: &[PathBuf],
) -> DataDir {
    if let Some(path) = argument {
        return DataDir {
            path: expand_home(&path),
            source: DataDirSource::Argument,
            notice: None,
        };
    }
    if let Some(value) = env.filter(|v| !v.is_empty()) {
        return DataDir {
            path: expand_home(Path::new(&value)),
            source: DataDirSource::Env,
            notice: None,
        };
    }
    if !default.exists() {
        if let Some(old) = legacy.iter().find(|dir| dir.exists()) {
            return DataDir {
                path: old.clone(),
                source: DataDirSource::Legacy,
                notice: Some(format!(
                    "Using the old default data directory {} because the new default {} \
                     does not exist. Move it there to adopt the new default, or set {} to \
                     keep this location.",
                    old.display(),
                    default.display(),
                    DATA_DIR_ENV
                )),
            };
        }
    }
    DataDir {
        path: default,
        source: DataDirSource::Default,
        notice: None,
    }
}

/// Resolve a data directory from the real environment (`AIDB_DATA_DIR`)
pub fn resolve_data_dir_from_env(
    argument: Option<PathBuf>,
    default: PathBuf,
    legacy: &[PathBuf],
) -> DataDir {
    resolve_data_dir(argument, std::env::var_os(DATA_DIR_ENV), default, legacy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_argument_beats_env_beats_default() {
        let root = TempDir::new().unwrap();
        let default = root.path().join("new");
        let arg = root.path().join("arg");
        let env = root.path().join("env");

        let dir = resolve_data_dir(
            Some(arg.clone()),
            Some(env.clone().into_os_string()),
            default.clone(),
            &[],
        );
        assert_eq!((dir.path, dir.source), (arg, DataDirSource::Argument));

        let dir = resolve_data_dir(
            None,
            Some(env.clone().into_os_string()),
            default.clone(),
            &[],
        );
        assert_eq!((dir.path, dir.source), (env, DataDirSource::Env));

        // An empty AIDB_DATA_DIR counts as unset
        let dir = resolve_data_dir(None, Some(OsString::new()), default.clone(), &[]);
        assert_eq!((dir.path, dir.source), (default, DataDirSource::Default));
    }

    #[test]
    fn test_old_default_is_kept_until_the_new_one_exists() {
        let root = TempDir::new().unwrap();
        let default = root.path().join("new");
        let missing = root.path().join("never-created");
        let old = root.path().join("old");
        std::fs::create_dir(&old).unwrap();
        let legacy = [missing, old.clone()];

        let dir = resolve_data_dir(None, None, default.clone(), &legacy);
        assert_eq!((dir.path.clone(), dir.source), (old, DataDirSource::Legacy));
        assert!(dir.notice.unwrap().contains("new"));

        // Once the new default exists it wins, and there is nothing to report
        std::fs::create_dir(&default).unwrap();
        let dir = resolve_data_dir(None, None, default.clone(), &legacy);
        assert_eq!((dir.path, dir.source), (default, DataDirSource::Default));
        assert!(dir.notice.is_none());
    }

    #[test]
    fn test_tilde_is_expanded() {
        let Some(home) = home_dir() else { return };
        let dir = resolve_data_dir(
            None,
            Some(OsString::from("~/somewhere")),
            PathBuf::from("unused"),
            &[],
        );
        assert_eq!(dir.path, home.join("somewhere"));
    }

    #[test]
    fn test_defaults_live_under_dot_aidb() {
        assert!(default_server_data_dir().ends_with(".aidb/server"));
        assert!(default_mcp_data_dir().ends_with(".aidb/mcp"));
    }
}
