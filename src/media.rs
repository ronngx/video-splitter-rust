use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::logger::Logger;
use crate::planning::format_segment_duration;

#[derive(Debug, Clone)]
pub struct MediaError {
    pub message: String,
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl MediaError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Abstraction over media probing and segmentation so failure scenarios can be
/// tested deterministically without invoking real tools.
pub trait MediaEngine {
    fn probe_duration(&mut self, input: &Path, logger: &mut Logger) -> Result<f64, MediaError>;

    /// Run a stream-copy segment operation writing to `output_pattern`
    /// (a path containing an FFmpeg `%05d` pattern).
    fn segment(
        &mut self,
        input: &Path,
        output_pattern: &Path,
        segment_seconds: f64,
        logger: &mut Logger,
    ) -> Result<(), MediaError>;
}

/// Parse FFprobe output for `format=duration`.
pub fn parse_duration_output(text: &str) -> Result<f64, String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| "FFprobe 未返回有效时长".to_string())?;
    let value = line
        .parse::<f64>()
        .map_err(|_| format!("无法解析 FFprobe 返回的时长: {:?}", line))?;
    if !value.is_finite() || value <= 0.0 {
        return Err(format!("FFprobe 返回的时长无效: {:?}", line));
    }
    Ok(value)
}

fn format_args(args: &[OsString]) -> String {
    let parts: Vec<String> = args
        .iter()
        .map(|a| format!("{:?}", a.to_string_lossy()))
        .collect();
    format!("[{}]", parts.join(", "))
}

fn stderr_trimmed(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.trim().to_string()
}

/// Real FFmpeg/FFprobe implementation.
pub struct SystemMediaEngine {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

impl SystemMediaEngine {
    pub fn new(ffmpeg: PathBuf, ffprobe: PathBuf) -> Self {
        Self { ffmpeg, ffprobe }
    }
}

impl MediaEngine for SystemMediaEngine {
    fn probe_duration(&mut self, input: &Path, logger: &mut Logger) -> Result<f64, MediaError> {
        let args: Vec<OsString> = vec![
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-show_entries"),
            OsString::from("format=duration"),
            OsString::from("-of"),
            OsString::from("default=noprint_wrappers=1:nokey=1"),
            input.as_os_str().to_os_string(),
        ];
        logger.info(format!(
            "FFprobe 执行: program={:?} args={}",
            self.ffprobe.to_string_lossy(),
            format_args(&args)
        ));
        let output = Command::new(&self.ffprobe)
            .args(&args)
            .output()
            .map_err(|e| {
                MediaError::new(format!(
                    "无法启动 FFprobe ({}): {}",
                    self.ffprobe.display(),
                    e
                ))
            })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = stderr_trimmed(&output.stderr);
        logger.info(format!(
            "FFprobe 结束: 返回码={:?}, stdout={:?}, stderr={:?}",
            output.status.code(),
            stdout.trim(),
            stderr
        ));
        if !output.status.success() {
            return Err(MediaError::new(format!(
                "FFprobe 执行失败 (返回码 {:?}): {}",
                output.status.code(),
                stderr
            )));
        }
        parse_duration_output(&stdout).map_err(MediaError::new)
    }

    fn segment(
        &mut self,
        input: &Path,
        output_pattern: &Path,
        segment_seconds: f64,
        logger: &mut Logger,
    ) -> Result<(), MediaError> {
        let seconds = format_segment_duration(segment_seconds)
            .ok_or_else(|| MediaError::new(format!("无效的分段时长: {}", segment_seconds)))?;
        let args: Vec<OsString> = vec![
            OsString::from("-hide_banner"),
            OsString::from("-nostdin"),
            OsString::from("-loglevel"),
            OsString::from("error"),
            OsString::from("-y"),
            OsString::from("-i"),
            input.as_os_str().to_os_string(),
            OsString::from("-map"),
            OsString::from("0"),
            OsString::from("-c"),
            OsString::from("copy"),
            OsString::from("-reset_timestamps"),
            OsString::from("1"),
            OsString::from("-f"),
            OsString::from("segment"),
            OsString::from("-segment_time"),
            OsString::from(seconds),
            output_pattern.as_os_str().to_os_string(),
        ];
        logger.info(format!(
            "FFmpeg 执行: program={:?} args={}",
            self.ffmpeg.to_string_lossy(),
            format_args(&args)
        ));
        let output = Command::new(&self.ffmpeg)
            .args(&args)
            .output()
            .map_err(|e| {
                MediaError::new(format!("无法启动 FFmpeg ({}): {}", self.ffmpeg.display(), e))
            })?;
        let stderr = stderr_trimmed(&output.stderr);
        logger.info(format!(
            "FFmpeg 结束: 返回码={:?}, stderr={:?}",
            output.status.code(),
            stderr
        ));
        if !output.status.success() {
            return Err(MediaError::new(format!(
                "FFmpeg 执行失败 (返回码 {:?}): {}",
                output.status.code(),
                stderr
            )));
        }
        Ok(())
    }
}

/// Helper to build an ffmpeg output pattern path in `dir` with given extension.
pub fn segment_pattern(dir: &Path, ext_with_dot: &str) -> PathBuf {
    dir.join(format!("seg_%05d{}", ext_with_dot))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_duration_output() {
        assert_eq!(parse_duration_output("12.5\n").unwrap(), 12.5);
        assert_eq!(parse_duration_output("\n 7.25 \n").unwrap(), 7.25);
    }

    #[test]
    fn rejects_invalid_duration_outputs() {
        for bad in ["", "   ", "N/A", "0", "-1", "nan", "NaN", "inf", "-inf", "abc"] {
            assert!(parse_duration_output(bad).is_err(), "should reject {:?}", bad);
        }
    }
}
