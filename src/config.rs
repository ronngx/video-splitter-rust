use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::task::TaskError;

/// Bytes in one MiB (binary megabyte).
pub const MIB_BYTES: u64 = 1024 * 1024;
pub const MIN_TARGET_MIB: u64 = 1;
pub const MAX_TARGET_MIB: u64 = 4096;
pub const DEFAULT_TARGET_MIB: u64 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SizeError {
    Overflow,
    OutOfRange(u64),
}

impl fmt::Display for SizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SizeError::Overflow => write!(f, "目标分片大小换算字节时发生整数溢出"),
            SizeError::OutOfRange(v) => write!(
                f,
                "目标分片大小 {} MiB 超出允许范围 {} - {} MiB",
                v, MIN_TARGET_MIB, MAX_TARGET_MIB
            ),
        }
    }
}

impl std::error::Error for SizeError {}

/// Convert MiB to bytes using checked integer arithmetic.
///
/// The allowed range is 1..=4096 MiB. Multiplication overflow is checked
/// before the range check so extreme inputs are reported as overflow.
pub fn mib_to_bytes(mib: u64) -> Result<u64, SizeError> {
    let bytes = mib.checked_mul(MIB_BYTES).ok_or(SizeError::Overflow)?;
    if !(MIN_TARGET_MIB..=MAX_TARGET_MIB).contains(&mib) {
        return Err(SizeError::OutOfRange(mib));
    }
    Ok(bytes)
}

/// Raw user-supplied configuration before validation.
#[derive(Debug, Clone)]
pub struct RawConfig {
    pub input_dir: PathBuf,
    pub target_mib: u64,
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    pub log_dir: Option<PathBuf>,
}

impl RawConfig {
    pub fn new(input_dir: PathBuf) -> Self {
        Self {
            input_dir,
            target_mib: DEFAULT_TARGET_MIB,
            ffmpeg: None,
            ffprobe: None,
            log_dir: None,
        }
    }
}

/// Configuration that has passed all validation checks.
#[derive(Debug, Clone)]
pub struct ValidatedConfig {
    pub input_dir: PathBuf,
    pub target_mib: u64,
    pub target_bytes: u64,
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub log_dir: PathBuf,
}

/// Strip Windows verbatim path prefixes (`\\?\` / `\\?\UNC\`) for readable output.
pub fn simplify_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{}", rest));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

/// Validate all task parameters in one central entry point.
pub fn validate_config(raw: &RawConfig) -> Result<ValidatedConfig, TaskError> {
    let target_bytes = mib_to_bytes(raw.target_mib).map_err(|e| TaskError::Config(e.to_string()))?;

    let input_meta = fs::metadata(&raw.input_dir).map_err(|e| {
        TaskError::Config(format!(
            "输入目录不可用: {} ({})",
            raw.input_dir.display(),
            e
        ))
    })?;
    if !input_meta.is_dir() {
        return Err(TaskError::Config(format!(
            "输入路径不是目录: {}",
            raw.input_dir.display()
        )));
    }
    let input_dir = simplify_path(fs::canonicalize(&raw.input_dir).map_err(|e| {
        TaskError::Config(format!(
            "无法规范化输入目录 {}: {}",
            raw.input_dir.display(),
            e
        ))
    })?);
    // Verify the directory can actually be read (listing it).
    let mut listing = fs::read_dir(&input_dir).map_err(|e| {
        TaskError::Config(format!("输入目录不可读取: {} ({})", input_dir.display(), e))
    })?;
    if let Some(entry) = listing.next() {
        entry.map_err(|e| {
            TaskError::Config(format!("输入目录不可读取: {} ({})", input_dir.display(), e))
        })?;
    }

    let ffmpeg = validate_tool(raw.ffmpeg.as_deref(), "ffmpeg")?;
    let ffprobe = validate_tool(raw.ffprobe.as_deref(), "ffprobe")?;

    let log_dir = match &raw.log_dir {
        Some(p) => p.clone(),
        None => std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("video-splitter-logs"),
    };

    Ok(ValidatedConfig {
        input_dir,
        target_mib: raw.target_mib,
        target_bytes,
        ffmpeg,
        ffprobe,
        log_dir,
    })
}

/// Validate that a tool can be launched with `-version`.
///
/// An explicitly supplied path is never silently replaced with a tool found on
/// PATH; if it cannot be launched validation fails.
fn validate_tool(explicit: Option<&Path>, default_name: &str) -> Result<PathBuf, TaskError> {
    let program = match explicit {
        Some(p) => {
            if p.as_os_str().is_empty() {
                return Err(TaskError::Config(format!(
                    "{} 可执行文件路径不能为空",
                    default_name
                )));
            }
            p.to_path_buf()
        }
        None => PathBuf::from(default_name),
    };

    let output = Command::new(&program).arg("-version").output().map_err(|e| {
        if explicit.is_some() {
            TaskError::Config(format!(
                "指定的 {} 可执行文件无法启动: {} ({})",
                default_name,
                program.display(),
                e
            ))
        } else {
            TaskError::Config(format!(
                "未找到可用的 {} 可执行文件，请安装并加入 PATH 或通过参数指定路径: {}",
                default_name, e
            ))
        }
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(TaskError::Config(format!(
            "{} 可执行文件校验失败 (退出码 {:?}): {} {}",
            default_name,
            output.status.code(),
            program.display(),
            stderr.trim()
        )));
    }
    Ok(program)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mib_conversion_is_binary_and_checked() {
        assert_eq!(mib_to_bytes(1).unwrap(), 1_048_576);
        assert_eq!(mib_to_bytes(100).unwrap(), 104_857_600);
        assert_eq!(mib_to_bytes(4096).unwrap(), 4_294_967_296);
    }

    #[test]
    fn mib_conversion_rejects_out_of_range_and_overflow() {
        assert_eq!(mib_to_bytes(0), Err(SizeError::OutOfRange(0)));
        assert_eq!(mib_to_bytes(4097), Err(SizeError::OutOfRange(4097)));
        assert_eq!(mib_to_bytes(u64::MAX), Err(SizeError::Overflow));
    }

    #[test]
    fn explicit_missing_tool_does_not_fall_back() {
        let err = validate_tool(Some(Path::new("definitely-not-a-real-tool-xyz")), "ffmpeg")
            .unwrap_err()
            .to_string();
        assert!(err.contains("ffmpeg"));
    }
}
