use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::simplify_path;
use crate::logger::Logger;
use crate::task::TaskError;

/// Supported video extensions (lowercase).
pub const SUPPORTED_EXTENSIONS: [&str; 12] = [
    "mp4", "mkv", "mov", "avi", "flv", "wmv", "m4v", "ts", "webm", "mpeg", "mpg", "3gp",
];

/// Prefix used for task-isolated temporary directories created by this tool.
pub const TEMP_DIR_PREFIX: &str = ".video-splitter-tmp-";

/// Case-insensitive check against the supported extension whitelist.
pub fn is_supported_video(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => SUPPORTED_EXTENSIONS
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(ext)),
        None => false,
    }
}

/// Return a normalized (canonical when possible) path for deterministic sorting.
pub fn normalize_path(path: &Path) -> PathBuf {
    match fs::canonicalize(path) {
        Ok(p) => simplify_path(p),
        Err(_) => path.to_path_buf(),
    }
}

fn sort_key(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    s.to_lowercase()
}

/// Recursively scan `root` for supported regular video files.
///
/// - Symlinks are not followed or processed.
/// - Non-video files are ignored.
/// - Tool temp directories (`TEMP_DIR_PREFIX`) are excluded.
/// - The returned list is sorted by normalized path.
pub fn scan_videos(root: &Path, logger: &mut Logger) -> Result<Vec<PathBuf>, TaskError> {
    let mut found = Vec::new();
    scan_dir(root, &mut found, logger, true).map_err(|e| {
        TaskError::Scan(format!("扫描输入目录失败 {}: {}", root.display(), e))
    })?;
    for p in &mut found {
        *p = normalize_path(p);
    }
    found.sort_by_key(|p| sort_key(p));
    found.dedup();
    Ok(found)
}

fn scan_dir(
    dir: &Path,
    out: &mut Vec<PathBuf>,
    logger: &mut Logger,
    is_root: bool,
) -> io::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            if is_root {
                return Err(e);
            }
            logger.warn(format!("无法读取子目录，已跳过 {}: {}", dir.display(), e));
            return Ok(());
        }
    };

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                if is_root {
                    return Err(e);
                }
                logger.warn(format!("读取目录项失败，已跳过 ({}): {}", dir.display(), e));
                continue;
            }
        };
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(TEMP_DIR_PREFIX) {
            continue;
        }
        let file_type = match entry.file_type() {
            Ok(t) => t,
            Err(e) => {
                logger.warn(format!(
                    "无法读取文件类型，已跳过 {}: {}",
                    entry.path().display(),
                    e
                ));
                continue;
            }
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            scan_dir(&entry.path(), out, logger, false)?;
        } else if file_type.is_file() {
            let path = entry.path();
            if is_supported_video(&path) {
                out.push(path);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "video-splitter-scan-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn whitelist_is_case_insensitive_and_complete() {
        for ext in SUPPORTED_EXTENSIONS {
            assert!(is_supported_video(Path::new(&format!("a.{}", ext))));
            assert!(is_supported_video(Path::new(&format!(
                "a.{}",
                ext.to_uppercase()
            ))));
        }
        assert!(is_supported_video(Path::new("clip.Mp4")));
        assert!(!is_supported_video(Path::new("notes.txt")));
        assert!(!is_supported_video(Path::new("no_extension")));
        assert!(!is_supported_video(Path::new("archive.mp4.zip")));
    }

    #[test]
    fn scan_recurses_sorts_and_excludes_temp_and_non_video() {
        let root = unique_dir("walk");
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(root.join("b.MP4"), b"x").unwrap();
        fs::write(sub.join("a.mkv"), b"x").unwrap();
        fs::write(root.join("readme.txt"), b"x").unwrap();
        fs::create_dir_all(root.join(format!("{}old", TEMP_DIR_PREFIX))).unwrap();
        fs::write(
            root.join(format!("{}old", TEMP_DIR_PREFIX)).join("hidden.mp4"),
            b"x",
        )
        .unwrap();

        let log_dir = unique_dir("log");
        let mut logger = Logger::new(&log_dir, "scan-test").unwrap();
        let found = scan_videos(&root, &mut logger).unwrap();
        assert_eq!(found.len(), 2);
        // Sorted by normalized absolute path: <root>/b.MP4 < <root>/sub/a.mkv
        assert!(found[0].ends_with("b.MP4"));
        assert!(found[1].ends_with("sub/a.mkv"));
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&log_dir);
    }
}
