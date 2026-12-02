use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use globset::GlobBuilder;
use ignore::WalkBuilder;

use crate::HashlineEngine;
use crate::config::AutoReadAllMode;
use crate::error::{HashlineResult, format_anchor_row};
use crate::fs_util::load_text_file;
use crate::outline::{MAX_OUTLINE_ROWS, outline_single_file};

pub const MAX_AUTO_READ_FILES: usize = 500;
pub const MAX_AUTO_READ_FILE_BYTES: u64 = 200 * 1024;
pub const FULL_MODE_MAX_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_OUTLINE_BUDGET_BYTES: usize = 512 * 1024;
const AUTO_READ_OUTLINE_DEPTH: usize = 6;

const VENDORED_SEGMENTS: &[&str] = &[
    "vendor",
    "node_modules",
    "bower_components",
    "third_party",
    "thirdparty",
    "jspm_packages",
    ".venv",
    "venv",
    "site-packages",
    "__pycache__",
    ".tox",
    ".gradle",
    ".terraform",
    "pods",
    "carthage",
    "deriveddata",
    "coreui",
    "coreui-icons",
    "target",
    "dist",
    "build",
];

const IGNORED_EXACT_NAMES: &[&str] = &[
    "package-lock.json",
    "yarn.lock",
    "composer.lock",
    "gemfile.lock",
    "cargo.lock",
    "poetry.lock",
    "pipfile.lock",
    "go.sum",
    "flake.lock",
    "_ide_helper.php",
    "_ide_helper_models.php",
    ".phpstorm.meta.php",
    ".eslintcache",
    "coreui.css",
];

const IGNORED_IMAGE_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "ico", "tiff", "tif", "avif", "heic",
    "heif", "psd",
];

pub fn is_excluded_path(rel_path: &str, custom_ignores: &[String]) -> bool {
    let normalized = rel_path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();

    // Exception from upstream spec: `resources/views/vendor` stays attached.
    let is_laravel_vendor_view = lower.contains("resources/views/vendor/");
    for seg in lower.split('/') {
        if seg == "vendor" && is_laravel_vendor_view {
            continue;
        }
        if VENDORED_SEGMENTS.contains(&seg) {
            return true;
        }
    }

    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    if IGNORED_EXACT_NAMES.contains(&file_name) {
        return true;
    }

    if let Some(ext) = file_name.rsplit('.').next()
        && IGNORED_IMAGE_EXTS.contains(&ext)
    {
        return true;
    }

    for suffix in [
        ".min.js",
        ".min.css",
        ".min.mjs",
        "-min.js",
        "-min.css",
        ".umd.js",
        ".map",
        ".lock",
        "_pb2.py",
        ".pb.go",
        ".g.dart",
        ".freezed.dart",
        ".designer.cs",
        ".g.cs",
        ".snap",
    ] {
        if file_name.ends_with(suffix) {
            return true;
        }
    }

    if file_name.contains(".bundle.")
        || file_name.contains(".chunk.")
        || file_name.contains(".generated.")
        || file_name.contains(".gen.")
        || file_name.starts_with("coreui-icons.")
    {
        return true;
    }

    for pat in custom_ignores {
        let p = pat.trim();
        if p.is_empty() {
            continue;
        }
        if p.contains('*') || p.contains('?') || p.contains('[') || p.contains('{') {
            if let Ok(g) = GlobBuilder::new(p).literal_separator(false).build() {
                let m = g.compile_matcher();
                if p.contains('/') {
                    if m.is_match(&normalized) {
                        return true;
                    }
                } else if m.is_match(file_name) {
                    return true;
                }
            }
        } else if p.contains('/') {
            let p_norm = p.trim_start_matches('/').to_ascii_lowercase();
            if lower == p_norm || lower.starts_with(&format!("{p_norm}/")) {
                return true;
            }
        } else {
            let p_low = p.to_ascii_lowercase();
            if lower.split('/').any(|seg| seg == p_low) {
                return true;
            }
        }
    }

    false
}

fn is_git_repo(cwd: &Path) -> bool {
    let mut cur = Some(cwd);
    while let Some(d) = cur {
        if d.join(".git").exists() {
            return true;
        }
        cur = d.parent();
    }
    false
}

fn git_dirty_paths(cwd: &Path) -> HashSet<String> {
    let Ok(out) = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(cwd)
        .output()
    else {
        return HashSet::new();
    };
    if !out.status.success() {
        return HashSet::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.get(3..))
        .map(|p| p.trim().replace('\\', "/"))
        .collect()
}

fn file_priority(rel: &str, dirty: &HashSet<String>) -> u8 {
    if dirty.contains(rel) {
        return 0;
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if matches!(
        name,
        "Cargo.toml"
            | "package.json"
            | "pyproject.toml"
            | "go.mod"
            | "README.md"
            | "AGENTS.md"
            | "main.rs"
            | "lib.rs"
            | "index.ts"
            | "index.js"
            | "main.go"
            | "main.py"
    ) {
        return 1;
    }
    if rel.starts_with("src/") || rel.starts_with("crates/") || rel.starts_with("lib/") {
        return 2;
    }
    3
}

/// Build an optional `autoReadAll` anchor attachment string for `SessionStart` injection.
/// Returns `Ok(None)` when `autoReadAll == Off` or when `autoReadAllRequireGit` is true outside a git repo.
pub fn build_auto_read_all_injection(engine: &HashlineEngine) -> HashlineResult<Option<String>> {
    let (mode, require_git, custom_ignores, max_bytes_override) = engine
        .config
        .lock()
        .map(|c| {
            (
                c.auto_read_all,
                c.auto_read_all_require_git,
                c.auto_read_all_ignore.clone(),
                c.auto_read_all_max_bytes.map(|b| {
                    b.clamp(
                        crate::config::MIN_AUTO_READ_ALL_MAX_BYTES,
                        crate::config::MAX_AUTO_READ_ALL_MAX_BYTES,
                    )
                }),
            )
        })
        .unwrap_or((AutoReadAllMode::Off, true, Vec::new(), None));

    if mode == AutoReadAllMode::Off {
        return Ok(None);
    }
    if require_git && !is_git_repo(&engine.host.cwd) {
        return Ok(None);
    }

    let mut discovered: Vec<(PathBuf, String)> = Vec::new();
    let mut skipped_filtered = 0usize;

    let mut builder = WalkBuilder::new(&engine.host.cwd);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|e| e.file_name() != ".git");

    for entry in builder.build().flatten() {
        if entry.file_type().map(|ft| ft.is_symlink()).unwrap_or(false) {
            continue;
        }
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.into_path();
        let rel = engine.host.display_path(&path);
        if is_excluded_path(&rel, &custom_ignores) {
            skipped_filtered += 1;
            continue;
        }
        if let Ok(meta) = fs::metadata(&path)
            && meta.len() > MAX_AUTO_READ_FILE_BYTES
        {
            skipped_filtered += 1;
            continue;
        }
        discovered.push((path, rel));
    }

    if discovered.is_empty() {
        return Ok(None);
    }

    let dirty = git_dirty_paths(&engine.host.cwd);
    discovered.sort_by(|a, b| {
        let pa = file_priority(&a.1, &dirty);
        let pb = file_priority(&b.1, &dirty);
        pa.cmp(&pb).then_with(|| a.1.cmp(&b.1))
    });

    let total_budget = match mode {
        AutoReadAllMode::Full => max_bytes_override.unwrap_or(FULL_MODE_MAX_BYTES),
        AutoReadAllMode::Outline => max_bytes_override.unwrap_or(DEFAULT_OUTLINE_BUDGET_BYTES),
        AutoReadAllMode::Off => return Ok(None),
    };
    let per_dir_cap = (total_budget * 2) / 5; // 40% fairness cap per top-level directory

    let mut used_bytes = 0usize;
    let mut dir_bytes: HashMap<String, usize> = HashMap::new();
    let mut sections: Vec<String> = Vec::new();
    let mut complete_files = 0usize;
    let mut not_attached: Vec<String> = Vec::new();

    for (path, rel) in discovered {
        if sections.len() >= MAX_AUTO_READ_FILES
            || (used_bytes >= total_budget && !sections.is_empty())
        {
            not_attached.push(rel);
            continue;
        }
        let top_dir = rel.split('/').next().unwrap_or("").to_string();
        if !sections.is_empty() && dir_bytes.get(&top_dir).copied().unwrap_or(0) >= per_dir_cap {
            not_attached.push(rel);
            continue;
        }

        match mode {
            AutoReadAllMode::Outline => {
                match outline_single_file(
                    engine,
                    &path,
                    AUTO_READ_OUTLINE_DEPTH,
                    MAX_OUTLINE_ROWS,
                    total_budget.saturating_sub(used_bytes).max(4096),
                    true,
                ) {
                    Ok(item) => {
                        let len = item.rendered.len();
                        if !sections.is_empty() && used_bytes + len > total_budget {
                            not_attached.push(rel);
                            continue;
                        }
                        if item.complete {
                            complete_files += 1;
                        }
                        used_bytes += len;
                        *dir_bytes.entry(top_dir).or_insert(0) += len;
                        sections.push(item.rendered);
                    }
                    Err(_) => {
                        skipped_filtered += 1;
                    }
                }
            }
            AutoReadAllMode::Full => {
                let Ok(tf) = load_text_file(&path) else {
                    skipped_filtered += 1;
                    continue;
                };
                let (anchors, _) = {
                    let Ok(store) = engine.store.lock() else {
                        continue;
                    };
                    let Ok(mut reg) = engine.registry.lock() else {
                        continue;
                    };
                    match reg.ensure_file_anchors(
                        &store,
                        &path,
                        &tf.lines,
                        tf.fingerprint.content_hash,
                    ) {
                        Ok(v) => v,
                        Err(_) => continue,
                    }
                };
                let mut rows = Vec::with_capacity(tf.lines.len() + 1);
                rows.push(format!("=== {rel} ==="));
                let mut served_idxs = Vec::with_capacity(tf.lines.len());
                for (i, line) in tf.lines.iter().enumerate() {
                    rows.push(format_anchor_row(&anchors[i], line));
                    served_idxs.push(i);
                }
                let block = rows.join("\n");
                if !sections.is_empty() && used_bytes + block.len() > total_budget {
                    not_attached.push(rel);
                    continue;
                }
                if let Ok(mut reg) = engine.registry.lock() {
                    reg.mark_served(&path, &served_idxs);
                }
                used_bytes += block.len();
                *dir_bytes.entry(top_dir).or_insert(0) += block.len();
                complete_files += 1;
                sections.push(block);
            }
            AutoReadAllMode::Off => unreachable!(),
        }
    }

    if sections.is_empty() {
        return Ok(None);
    }

    let mode_str = match mode {
        AutoReadAllMode::Outline => "outline",
        AutoReadAllMode::Full => "full",
        AutoReadAllMode::Off => "off",
    };

    let mut out = format!(
        "[hashline auto-read-all ({mode_str}): attached {} file(s), {complete_files} complete; {skipped_filtered} skipped by filters]\n\n{}",
        sections.len(),
        sections.join("\n\n")
    );
    if !not_attached.is_empty() {
        let preview: Vec<String> = not_attached.iter().take(30).cloned().collect();
        let more = if not_attached.len() > 30 {
            format!(" (+{} more)", not_attached.len() - 30)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "\n\n[Not attached due to budget: {}{more}. Call `read` on demand.]",
            preview.join(", ")
        ));
    }

    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn filters_vendored_generated_and_custom_ignore_paths() {
        assert!(is_excluded_path("node_modules/pkg/index.js", &[]));
        assert!(is_excluded_path("Cargo.lock", &[]));
        assert!(is_excluded_path("assets/logo.png", &[]));
        assert!(!is_excluded_path(
            "resources/views/vendor/mail/html.blade.php",
            &[]
        ));
        assert!(is_excluded_path("docs/notes.md", &["docs".to_string()]));
        assert!(is_excluded_path(
            "src/foo.test.ts",
            &["*.test.ts".to_string()]
        ));
    }

    #[test]
    fn builds_outline_and_full_auto_read_all_injections() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::create_dir(ws.path().join(".git")).unwrap();
        fs::write(ws.path().join("main.rs"), "pub fn main() {}\n").unwrap();
        fs::write(ws.path().join("Cargo.lock"), "ignored lock\n").unwrap();

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            None,
            false,
            Some(state.path()),
            "ara-sess",
        )
        .unwrap();

        // Off by default
        assert!(build_auto_read_all_injection(&eng).unwrap().is_none());

        // Outline mode
        eng.update_config_kv(&["autoReadAll=outline".into()], false)
            .unwrap();
        let out_outline = build_auto_read_all_injection(&eng).unwrap().unwrap();
        assert!(out_outline.contains("main.rs"));
        assert!(!out_outline.contains("Cargo.lock"));

        // Full mode
        eng.update_config_kv(&["autoReadAll=full".into()], false)
            .unwrap();
        let out_full = build_auto_read_all_injection(&eng).unwrap().unwrap();
        assert!(out_full.contains("=== main.rs ==="));
        assert!(out_full.contains("│pub fn main() {}"));
    }

    #[test]
    fn honors_configurable_auto_read_all_max_bytes_and_scales_per_dir_cap() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::create_dir(ws.path().join(".git")).unwrap();

        // Create 3 top-level directories, each with 3 files of ~45 KiB (~405 KiB total).
        // Under default full mode (2 MiB, 800 KiB per dir) all 9 files attach.
        // Under autoReadAllMaxBytes = 204800 (200 KiB, 81920 B per dir), only 1-2 files per dir fit
        // and overflow files are listed in `[Not attached due to budget: ...]`.
        let payload = "pub fn demo_line() -> usize { 42 }\n".repeat(1300); // ~45.5 KiB per file
        for dir_name in ["alpha", "beta", "gamma"] {
            let sub = ws.path().join(dir_name);
            fs::create_dir(&sub).unwrap();
            for i in 1..=3 {
                fs::write(sub.join(format!("f{i}.rs")), &payload).unwrap();
            }
        }

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            None,
            false,
            Some(state.path()),
            "ara-budget",
        )
        .unwrap();

        // Default full mode (autoReadAllMaxBytes == None -> 2 MiB) attaches all 9 files.
        eng.update_config_kv(&["autoReadAll=full".into()], false)
            .unwrap();
        let full_default = build_auto_read_all_injection(&eng).unwrap().unwrap();
        assert!(full_default.contains("attached 9 file(s)"));
        assert!(!full_default.contains("[Not attached due to budget:"));

        // Explicit 200 KiB budget caps total output and scales 40% per-dir cap (81,920 bytes).
        let cfg = eng
            .update_config_kv(&["autoReadAllMaxBytes=204800".into()], false)
            .unwrap();
        assert_eq!(cfg.auto_read_all_max_bytes, Some(204_800));
        let full_capped = build_auto_read_all_injection(&eng).unwrap().unwrap();
        assert!(full_capped.contains("[Not attached due to budget:"));
        assert!(!full_capped.contains("attached 9 file(s)"));
        // Each dir has 45.5 KiB files (+ 6-byte anchors/line => ~53 KiB rendered per file).
        // 40% of 204,800 = 81,920 bytes, so at most 2 files per dir, and total <= ~200 KiB.
        assert!(full_capped.len() < 230 * 1024);

        // Outline mode also honors autoReadAllMaxBytes when set.
        // Create large outline-heavy files across dirs to verify outline truncation under 200 KiB.
        let mut outline_src = String::new();
        for i in 0..800 {
            outline_src.push_str(&format!("pub fn func_symbol_{i}() {{}}\n"));
        }
        for dir_name in ["alpha", "beta", "gamma"] {
            let sub = ws.path().join(dir_name);
            for i in 1..=3 {
                fs::write(sub.join(format!("o{i}.rs")), &outline_src).unwrap();
            }
        }
        eng.update_config_kv(&["autoReadAll=outline".into()], false)
            .unwrap();
        let outline_capped = build_auto_read_all_injection(&eng).unwrap().unwrap();
        assert!(outline_capped.contains("auto-read-all (outline)"));
        assert!(outline_capped.len() < 230 * 1024);

        // Resetting with `default` / `none` / `null` restores None (2 MiB full default).
        for reset_val in ["default", "none", "null", ""] {
            eng.update_config_kv(&["autoReadAllMaxBytes=300000".into()], false)
                .unwrap();
            let cleared = eng
                .update_config_kv(&[format!("autoReadAllMaxBytes={reset_val}")], false)
                .unwrap();
            assert_eq!(cleared.auto_read_all_max_bytes, None);
        }

        // Invalid non-integer fails with ErrorCode::Config.
        let err = eng
            .update_config_kv(&["autoReadAllMaxBytes=notanumber".into()], false)
            .unwrap_err();
        assert_eq!(err.code, crate::error::ErrorCode::Config);
    }

    #[test]
    fn auto_read_all_stays_anchored_when_default_anchors_is_false() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::create_dir(ws.path().join(".git")).unwrap();
        fs::write(
            ws.path().join("lib.rs"),
            "pub fn keep_anchored() -> usize {\n    42\n}\n",
        )
        .unwrap();

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            Some(ws.path().to_path_buf()),
            true,
            Some(state.path()),
            "auto-read-anchors",
        )
        .unwrap();
        eng.update_config_kv(
            &["defaultAnchors=false".into(), "autoReadAll=outline".into()],
            false,
        )
        .unwrap();

        let out = build_auto_read_all_injection(&eng).unwrap().unwrap();
        assert!(out.contains("auto-read-all (outline)"));
        assert!(
            out.contains('│'),
            "expected anchored outline rows, got:\n{out}"
        );
        assert!(eng.registry.lock().unwrap().allocated_count() > 0);
    }

    #[test]
    fn auto_read_all_outline_structurally_outlines_manifests_and_skips_lockfiles() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::create_dir(ws.path().join(".git")).unwrap();
        fs::write(
            ws.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1\"\n",
        )
        .unwrap();
        fs::write(
            ws.path().join("package.json"),
            "{\n  \"name\": \"demo\",\n  \"scripts\": {\n    \"test\": \"vitest\"\n  }\n}\n",
        )
        .unwrap();
        fs::write(ws.path().join("Cargo.lock"), "version = 3\n").unwrap();
        fs::write(ws.path().join("package-lock.json"), "{}\n").unwrap();

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            Some(ws.path().to_path_buf()),
            true,
            Some(state.path()),
            "auto-read-manifests",
        )
        .unwrap();
        eng.update_config_kv(&["autoReadAll=outline".into()], false)
            .unwrap();

        let out = build_auto_read_all_injection(&eng).unwrap().unwrap();
        assert!(out.contains("Cargo.toml (TOML)"));
        assert!(out.contains("package.json (JSON)"));
        assert!(!out.contains("unsupported language"));
        assert!(!out.contains("Cargo.lock"));
        assert!(!out.contains("package-lock.json"));
    }
}
