use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, HashlineError, HashlineResult};

pub const MIN_AUTO_READ_ALL_MAX_BYTES: usize = 200 * 1024;
pub const MAX_AUTO_READ_ALL_MAX_BYTES: usize = 2 * 1024 * 1024;
pub const MIN_GREP_TIMEOUT_MS: u64 = 500;
pub const MAX_GREP_TIMEOUT_MS: u64 = 300_000;
pub const DEFAULT_GREP_TIMEOUT_MS: u64 = 10_000;

pub const fn clamp_grep_timeout_ms(ms: u64) -> u64 {
    if ms < MIN_GREP_TIMEOUT_MS {
        MIN_GREP_TIMEOUT_MS
    } else if ms > MAX_GREP_TIMEOUT_MS {
        MAX_GREP_TIMEOUT_MS
    } else {
        ms
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum AutoReadWriteMode {
    #[default]
    Full,
    Summary,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum AutoReadAllMode {
    #[default]
    Off,
    Outline,
    Full,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    #[serde(default = "default_true")]
    pub auto_read: bool,
    #[serde(default)]
    pub auto_read_write: AutoReadWriteMode,
    #[serde(default)]
    pub auto_read_all: AutoReadAllMode,
    #[serde(default = "default_true")]
    pub auto_read_all_require_git: bool,
    #[serde(default)]
    pub auto_read_all_ignore: Vec<String>,
    #[serde(default)]
    pub auto_read_all_max_bytes: Option<usize>,
    #[serde(default = "default_true")]
    pub anchor_grep_enabled: bool,
    #[serde(default = "default_true")]
    pub copy_move_enabled: bool,
    #[serde(default = "default_true")]
    pub replace_match_enabled: bool,
    #[serde(default = "default_true")]
    pub outline_enabled: bool,
    #[serde(default)]
    pub require_path: bool,
    #[serde(default)]
    pub strict_input: bool,
    #[serde(default = "default_diff_context_lines")]
    pub diff_context_lines: usize,
    #[serde(default = "default_undo_retention_days")]
    pub undo_retention_days: u32,
    #[serde(default = "default_grep_timeout_ms")]
    pub grep_timeout_ms: u64,
    #[serde(default = "default_true")]
    pub default_anchors: bool,
}

const fn default_true() -> bool {
    true
}

const fn default_diff_context_lines() -> usize {
    1
}

const fn default_undo_retention_days() -> u32 {
    30
}

const fn default_grep_timeout_ms() -> u64 {
    DEFAULT_GREP_TIMEOUT_MS
}

impl Default for Config {
    fn default() -> Self {
        Self {
            auto_read: true,
            auto_read_write: AutoReadWriteMode::Full,
            auto_read_all: AutoReadAllMode::Off,
            auto_read_all_require_git: true,
            auto_read_all_ignore: Vec::new(),
            auto_read_all_max_bytes: None,
            anchor_grep_enabled: true,
            copy_move_enabled: true,
            replace_match_enabled: true,
            outline_enabled: true,
            require_path: false,
            strict_input: false,
            diff_context_lines: 1,
            undo_retention_days: 30,
            grep_timeout_ms: DEFAULT_GREP_TIMEOUT_MS,
            default_anchors: true,
        }
    }
}

impl Config {
    pub fn clamp(&mut self) {
        self.diff_context_lines = self.diff_context_lines.min(10);
        self.undo_retention_days = self.undo_retention_days.min(3650);
        if let Some(max_bytes) = self.auto_read_all_max_bytes {
            self.auto_read_all_max_bytes =
                Some(max_bytes.clamp(MIN_AUTO_READ_ALL_MAX_BYTES, MAX_AUTO_READ_ALL_MAX_BYTES));
        }
        self.grep_timeout_ms = clamp_grep_timeout_ms(self.grep_timeout_ms);
    }
}

pub fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .or_else(|| {
            let drive = env::var_os("HOMEDRIVE")?;
            let path = env::var_os("HOMEPATH")?;
            let mut full = PathBuf::from(drive);
            full.push(path);
            Some(full)
        })
}

/// Resolves the state directory.
/// Honors `HASHLINE_DIR` (or fallback `PI_HASHLINE_DIR` if unset/empty).
/// Non-empty relative paths are rejected with `[E_CONFIG]`.
pub fn resolve_state_dir(explicit: Option<&Path>) -> HashlineResult<PathBuf> {
    if let Some(dir) = explicit {
        if !dir.is_absolute() {
            return Err(HashlineError::new(
                ErrorCode::Config,
                format!(
                    "State directory `{}` must be an absolute path.",
                    dir.display()
                ),
            ));
        }
        return Ok(dir.to_path_buf());
    }

    for var in ["HASHLINE_DIR", "PI_HASHLINE_DIR"] {
        if let Ok(val) = env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let path = PathBuf::from(trimmed);
                if !path.is_absolute() {
                    return Err(HashlineError::new(
                        ErrorCode::Config,
                        format!("{var} must be an absolute path; got `{trimmed}`."),
                    ));
                }
                return Ok(path);
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_absolute() {
                    return Ok(p.join("hashline"));
                }
            }
        }
    }

    let home = home_dir().ok_or_else(|| {
        HashlineError::new(
            ErrorCode::Config,
            "Could not resolve user home directory for hashline state.",
        )
    })?;
    Ok(home.join(".config").join("hashline"))
}

pub fn ensure_state_dir(dir: &Path) -> HashlineResult<()> {
    fs::create_dir_all(dir).map_err(|err| {
        HashlineError::new(
            ErrorCode::Access,
            format!(
                "Failed to create state directory `{}`: {err}",
                dir.display()
            ),
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub fn config_path(state_dir: &Path) -> PathBuf {
    state_dir.join("config.json")
}

pub fn load_config(state_dir: &Path) -> HashlineResult<(Config, bool)> {
    let path = config_path(state_dir);
    if !path.exists() {
        return Ok((Config::default(), false));
    }
    let raw = fs::read_to_string(&path).map_err(|err| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to read config `{}`: {err}", path.display()),
        )
    })?;
    match serde_json::from_str::<Config>(&raw) {
        Ok(mut cfg) => {
            cfg.clamp();
            Ok((cfg, false))
        }
        Err(_) => {
            let defaults = Config::default();
            let _ = save_config(state_dir, &defaults);
            Ok((defaults, true))
        }
    }
}

pub fn save_config(state_dir: &Path, config: &Config) -> HashlineResult<()> {
    ensure_state_dir(state_dir)?;
    let mut clamped = config.clone();
    clamped.clamp();
    let encoded = serde_json::to_string_pretty(&clamped).map_err(|err| {
        HashlineError::new(
            ErrorCode::Config,
            format!("Failed to serialize config: {err}"),
        )
    })?;
    let path = config_path(state_dir);
    let tmp = state_dir.join(format!("config.json.tmp.{}", std::process::id()));
    fs::write(&tmp, format!("{encoded}\n")).map_err(|err| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to write temp config `{}`: {err}", tmp.display()),
        )
    })?;
    fs::rename(&tmp, &path).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to persist config `{}`: {err}", path.display()),
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn rejects_relative_explicit_state_dir() {
        let err = resolve_state_dir(Some(Path::new("relative/dir"))).unwrap_err();
        assert_eq!(err.code, ErrorCode::Config);
    }

    #[test]
    fn saves_loads_and_recovers_corrupt_config() {
        let dir = TempDir::new().unwrap();
        let cfg = Config {
            strict_input: true,
            diff_context_lines: 42,
            ..Default::default()
        };
        save_config(dir.path(), &cfg).unwrap();

        let (loaded, corrupted) = load_config(dir.path()).unwrap();
        assert!(!corrupted);
        assert!(loaded.strict_input);
        assert_eq!(loaded.diff_context_lines, 10);

        fs::write(config_path(dir.path()), "{corrupt json").unwrap();
        let (recovered, corrupted) = load_config(dir.path()).unwrap();
        assert!(corrupted);
        assert!(!recovered.strict_input);
    }

    #[test]
    fn auto_read_all_max_bytes_defaults_none_and_clamps_bounds() {
        let dir = TempDir::new().unwrap();

        // Legacy JSON without autoReadAllMaxBytes deserializes cleanly as None.
        fs::write(config_path(dir.path()), r#"{"autoReadAll":"outline"}"#).unwrap();
        let (legacy, corrupted) = load_config(dir.path()).unwrap();
        assert!(!corrupted);
        assert_eq!(legacy.auto_read_all, AutoReadAllMode::Outline);
        assert_eq!(legacy.auto_read_all_max_bytes, None);

        // Below minimum clamps to 200 KiB.
        let low = Config {
            auto_read_all_max_bytes: Some(1024),
            ..Default::default()
        };
        save_config(dir.path(), &low).unwrap();
        let (loaded_low, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            loaded_low.auto_read_all_max_bytes,
            Some(MIN_AUTO_READ_ALL_MAX_BYTES)
        );

        // Above maximum clamps to 2 MiB.
        let high = Config {
            auto_read_all_max_bytes: Some(10 * 1024 * 1024),
            ..Default::default()
        };
        save_config(dir.path(), &high).unwrap();
        let (loaded_high, _) = load_config(dir.path()).unwrap();
        assert_eq!(
            loaded_high.auto_read_all_max_bytes,
            Some(MAX_AUTO_READ_ALL_MAX_BYTES)
        );

        // In-range value roundtrips unchanged.
        let mid = Config {
            auto_read_all_max_bytes: Some(512 * 1024),
            ..Default::default()
        };
        save_config(dir.path(), &mid).unwrap();
        let (loaded_mid, _) = load_config(dir.path()).unwrap();
        assert_eq!(loaded_mid.auto_read_all_max_bytes, Some(512 * 1024));
    }

    #[test]
    fn grep_timeout_ms_defaults_to_10s_and_clamps_bounds() {
        let dir = TempDir::new().unwrap();

        fs::write(config_path(dir.path()), r#"{}"#).unwrap();
        let (legacy, _) = load_config(dir.path()).unwrap();
        assert_eq!(legacy.grep_timeout_ms, DEFAULT_GREP_TIMEOUT_MS);

        let low = Config {
            grep_timeout_ms: 10,
            ..Default::default()
        };
        save_config(dir.path(), &low).unwrap();
        let (loaded_low, _) = load_config(dir.path()).unwrap();
        assert_eq!(loaded_low.grep_timeout_ms, MIN_GREP_TIMEOUT_MS);

        let high = Config {
            grep_timeout_ms: 999_999,
            ..Default::default()
        };
        save_config(dir.path(), &high).unwrap();
        let (loaded_high, _) = load_config(dir.path()).unwrap();
        assert_eq!(loaded_high.grep_timeout_ms, MAX_GREP_TIMEOUT_MS);
    }

    #[test]
    fn default_anchors_defaults_true_and_roundtrips() {
        let dir = TempDir::new().unwrap();

        // Legacy JSON without defaultAnchors deserializes cleanly as true.
        fs::write(config_path(dir.path()), r#"{}"#).unwrap();
        let (legacy, corrupted) = load_config(dir.path()).unwrap();
        assert!(!corrupted);
        assert!(legacy.default_anchors);

        let off = Config {
            default_anchors: false,
            ..Default::default()
        };
        save_config(dir.path(), &off).unwrap();
        let (loaded_off, _) = load_config(dir.path()).unwrap();
        assert!(!loaded_off.default_anchors);
    }
}
