//! Where the user's files live.
//!
//! Resolution order for each value: environment variable, then the config
//! file (`VICTORY_CONFIG`, else `./scarturtlett.toml`), then the default.
//! See `scarturtlett.example.toml` at the repository root.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::policy::ensure_outside_repo;

#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The user's dump of the title.
    pub game_dir: Option<PathBuf>,
    /// Root for all derived data. Always outside the repository.
    pub cache_dir: PathBuf,
    /// What titles write and must keep (persistent local storage). Never
    /// inside the cache, which may be deleted at any time.
    pub data_dir: PathBuf,
    /// Other titles used to exercise platform-level code.
    pub test_titles: Vec<PathBuf>,
    /// The config file that was read, if any.
    pub source: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default)]
    paths: FilePaths,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePaths {
    game_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    #[serde(default)]
    test_titles: Vec<PathBuf>,
}

impl Config {
    /// Loads configuration from the environment and the config file.
    pub fn load() -> Result<Self> {
        if let Some(base) = user_base() {
            move_old_user_folder(&base);
        }
        let explicit = explicit_config_path(|k| std::env::var_os(k));
        let path = explicit
            .clone()
            .unwrap_or_else(|| default_config_file(Path::new(".")));
        let file = if path.is_file() {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))?;
            Some((path, text))
        } else if let Some(p) = explicit {
            anyhow::bail!(
                "VICTORY_CONFIG points at {}, which does not exist",
                p.display()
            );
        } else {
            None
        };
        let (source, parsed) = match file {
            Some((path, text)) => {
                let parsed: FileConfig =
                    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
                (Some(path), parsed)
            }
            None => (None, FileConfig::default()),
        };
        Self::resolve(parsed.paths, source, |k| std::env::var_os(k))
    }

    fn resolve(
        file: FilePaths,
        source: Option<PathBuf>,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self> {
        let env_path = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        let test_titles = match env("VICTORY_TEST_TITLES") {
            Some(v) if !v.is_empty() => std::env::split_paths(&v)
                .filter(|p| !p.as_os_str().is_empty())
                .collect(),
            _ => file.test_titles,
        };
        let cache_dir = env_path("VICTORY_CACHE_DIR")
            .or(file.cache_dir)
            .map_or_else(|| default_dir("cache"), Ok)?;
        let data_dir = env_path("VICTORY_DATA_DIR")
            .or(file.data_dir)
            .map_or_else(|| default_dir("data"), Ok)?;
        Ok(Config {
            game_dir: env_path("VICTORY_GAME_DIR").or(file.game_dir),
            cache_dir,
            data_dir,
            test_titles,
            source,
        })
    }

    /// The game directory, or a helpful error if it is not configured.
    pub fn require_game_dir(&self) -> Result<&Path> {
        self.game_dir.as_deref().context(
            "no game directory configured: set VICTORY_GAME_DIR or [paths].game_dir in \
             scarturtlett.toml (see scarturtlett.example.toml)",
        )
    }

    /// Returns `<cache>/<sub>`, creating it, after checking the asset policy.
    pub fn cache_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.cache_dir, sub)
    }

    /// Returns `<data>/<sub>`, creating it, after checking the asset policy.
    pub fn data_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.data_dir, sub)
    }
}

/// The config file explicitly named by the environment, if any. An empty
/// `VICTORY_CONFIG` means unset, like the other path variables.
fn explicit_config_path(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    env("VICTORY_CONFIG")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn subdir(root: &Path, sub: &str) -> Result<PathBuf> {
    let dir = root.join(sub);
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// The config file read when `VICTORY_CONFIG` names none: `scarturtlett.toml`
/// in `dir`, or the `victory.toml` of a set-up from before the rename when
/// only that one is there.
fn default_config_file(dir: &Path) -> PathBuf {
    let current = dir.join("scarturtlett.toml");
    let old = dir.join("victory.toml");
    if !current.is_file() && old.is_file() {
        old
    } else {
        current
    }
}

/// The user folder's name before the rename (`%LOCALAPPDATA%\victory`).
const OLD_USER_FOLDER: &str = "victory";
/// The F1 menu's file before the rename, and now.
const OLD_MENU_FILE: &str = "victory-settings.txt";
const MENU_FILE: &str = "scarturtlett-settings.txt";

/// `<base>\scarturtlett`, the user's folder (settings, logs, cache, saves,
/// NVIDIA's files). Only the path: nothing is moved or made here.
pub fn user_folder(base: &Path) -> PathBuf {
    base.join("scarturtlett")
}

/// The user's base folder (`%LOCALAPPDATA%`, elsewhere the XDG or home cache).
fn user_base() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
}

/// A set-up from before the rename kept the user's folder in
/// `<base>\victory`: while there is no `scarturtlett` folder yet, that one is
/// moved to the new name, with the F1 menu's file renamed in it, so that the
/// saves and the settings follow. Says what it moved on stderr. Called by the
/// program at start ([`Config::load`], `scarturtlett play`), never by
/// [`Config::resolve`], so tests do not touch the user's folder.
pub fn move_old_user_folder(base: &Path) {
    let current = user_folder(base);
    let old = base.join(OLD_USER_FOLDER);
    if !current.exists() && old.is_dir() {
        match std::fs::rename(&old, &current) {
            Ok(()) => eprintln!(
                "moved {} to {} (the name before the rename)",
                old.display(),
                current.display()
            ),
            Err(e) => eprintln!(
                "could not move {} to {} ({e}); its saves and settings are not used",
                old.display(),
                current.display()
            ),
        }
    }
    let (old_menu, menu) = (current.join(OLD_MENU_FILE), current.join(MENU_FILE));
    if !menu.exists() && old_menu.is_file() {
        let _ = std::fs::rename(&old_menu, &menu);
    }
}

/// `%LOCALAPPDATA%/scarturtlett/<name>` (elsewhere the XDG or home cache).
fn default_dir(name: &str) -> Result<PathBuf> {
    let base = user_base()
        .context("cannot determine a user directory; set VICTORY_CACHE_DIR and VICTORY_DATA_DIR")?;
    Ok(user_folder(&base).join(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn the_old_user_folder_is_moved_with_its_saves_and_menu_file() {
        let base = tempfile::tempdir().unwrap();
        let old = base.path().join("victory");
        std::fs::create_dir_all(old.join("data")).unwrap();
        std::fs::write(old.join("data").join("save.bin"), b"s").unwrap();
        std::fs::write(old.join("victory-settings.txt"), b"VICTORY_MENU_FPS=30").unwrap();

        move_old_user_folder(base.path());
        let folder = user_folder(base.path());

        assert_eq!(folder, base.path().join("scarturtlett"));
        assert!(!old.exists());
        assert_eq!(std::fs::read(folder.join("data").join("save.bin")).unwrap(), b"s");
        assert_eq!(
            std::fs::read(folder.join("scarturtlett-settings.txt")).unwrap(),
            b"VICTORY_MENU_FPS=30"
        );
    }

    #[test]
    fn an_existing_user_folder_is_never_replaced() {
        let base = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(base.path().join("victory")).unwrap();
        std::fs::create_dir_all(base.path().join("scarturtlett")).unwrap();
        std::fs::write(base.path().join("scarturtlett").join("scarturtlett-settings.txt"), b"new").unwrap();
        std::fs::write(base.path().join("scarturtlett").join("victory-settings.txt"), b"old").unwrap();

        move_old_user_folder(base.path());
        let folder = user_folder(base.path());

        assert!(base.path().join("victory").exists());
        assert_eq!(std::fs::read(folder.join("scarturtlett-settings.txt")).unwrap(), b"new");
    }

    #[test]
    fn the_old_config_file_is_read_only_when_the_new_one_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(default_config_file(dir.path()), dir.path().join("scarturtlett.toml"));
        std::fs::write(dir.path().join("victory.toml"), b"").unwrap();
        assert_eq!(default_config_file(dir.path()), dir.path().join("victory.toml"));
        std::fs::write(dir.path().join("scarturtlett.toml"), b"").unwrap();
        assert_eq!(default_config_file(dir.path()), dir.path().join("scarturtlett.toml"));
    }

    #[test]
    fn environment_overrides_file() {
        let file = FilePaths {
            game_dir: Some("from-file".into()),
            cache_dir: Some("cache-from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| (k == "VICTORY_GAME_DIR").then(|| OsString::from("from-env"));
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.game_dir.unwrap(), PathBuf::from("from-env"));
        assert_eq!(cfg.cache_dir, PathBuf::from("cache-from-file"));
    }

    #[test]
    fn empty_env_values_are_ignored() {
        let file = FilePaths {
            game_dir: Some("from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| (k == "VICTORY_GAME_DIR").then(OsString::new);
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.game_dir.unwrap(), PathBuf::from("from-file"));
    }

    #[test]
    fn empty_test_titles_env_is_ignored() {
        let file = FilePaths {
            test_titles: vec!["from-file".into()],
            ..Default::default()
        };
        let env = |k: &str| (k == "VICTORY_TEST_TITLES").then(OsString::new);
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.test_titles, vec![PathBuf::from("from-file")]);
    }

    #[test]
    fn test_titles_env_splits_paths() {
        let value = std::env::join_paths(["first", "second"]).unwrap();
        let file = FilePaths::default();
        let env = |k: &str| (k == "VICTORY_TEST_TITLES").then(|| value.clone());
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(
            cfg.test_titles,
            vec![PathBuf::from("first"), PathBuf::from("second")]
        );
    }

    #[test]
    fn empty_config_env_is_ignored() {
        let empty = |k: &str| (k == "VICTORY_CONFIG").then(OsString::new);
        assert_eq!(explicit_config_path(empty), None);
        let set = |k: &str| (k == "VICTORY_CONFIG").then(|| OsString::from("custom.toml"));
        assert_eq!(
            explicit_config_path(set),
            Some(PathBuf::from("custom.toml"))
        );
    }

    #[test]
    fn example_config_parses() {
        let text = include_str!("../../../scarturtlett.example.toml");
        let parsed: FileConfig = toml::from_str(text).unwrap();
        assert!(parsed.paths.game_dir.is_some());
    }

    #[test]
    fn cache_inside_repo_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("cache");
        let cfg = Config {
            cache_dir: inside,
            ..Default::default()
        };
        assert!(cfg.cache_subdir("x").is_err());
    }

    #[test]
    fn data_inside_repo_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let cfg = Config {
            data_dir: inside,
            ..Default::default()
        };
        assert!(cfg.data_subdir("x").is_err());
    }
}
