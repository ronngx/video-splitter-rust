#![allow(dead_code)]

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct TestDir {
    pub path: PathBuf,
}

impl TestDir {
    pub fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = DIR_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "video-splitter-it-{}-{}-{}-{}",
            tag,
            std::process::id(),
            nanos,
            n
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    pub fn input(&self) -> PathBuf {
        let p = self.path.join("input");
        fs::create_dir_all(&p).unwrap();
        p
    }

    pub fn logs(&self) -> PathBuf {
        let p = self.path.join("logs");
        fs::create_dir_all(&p).unwrap();
        p
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub fn run_ffmpeg<I, S>(args: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = Command::new("ffmpeg")
        .args(args)
        .output()
        .expect("ffmpeg must be installed and on PATH for integration tests");
    if !output.status.success() {
        panic!(
            "ffmpeg failed: {}\n{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

/// Generate an H.264 + AAC MP4 with keyframes every second.
/// `duration_secs` and `video_kbps` control the approximate size.
pub fn generate_mp4(path: &Path, duration_secs: u32, video_kbps: u32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let video = format!(
        "testsrc2=size=320x240:rate=30:duration={}",
        duration_secs
    );
    let audio = format!("sine=frequency=440:duration={}", duration_secs);
    let bitrate = format!("{}k", video_kbps);
    run_ffmpeg([
        OsStr::new("-hide_banner"),
        OsStr::new("-loglevel"),
        OsStr::new("error"),
        OsStr::new("-y"),
        OsStr::new("-f"),
        OsStr::new("lavfi"),
        OsStr::new("-i"),
        OsStr::new(&video),
        OsStr::new("-f"),
        OsStr::new("lavfi"),
        OsStr::new("-i"),
        OsStr::new(&audio),
        OsStr::new("-c:v"),
        OsStr::new("libx264"),
        OsStr::new("-preset"),
        OsStr::new("ultrafast"),
        OsStr::new("-b:v"),
        OsStr::new(&bitrate),
        OsStr::new("-g"),
        OsStr::new("30"),
        OsStr::new("-keyint_min"),
        OsStr::new("30"),
        OsStr::new("-c:a"),
        OsStr::new("aac"),
        OsStr::new("-b:a"),
        OsStr::new("96k"),
        OsStr::new("-shortest"),
        path.as_os_str(),
    ]);
}

/// Generate a small valid MP4 (well below 1 MiB).
pub fn generate_small_mp4(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let video = "testsrc2=size=160x120:rate=15:duration=1";
    run_ffmpeg([
        OsStr::new("-hide_banner"),
        OsStr::new("-loglevel"),
        OsStr::new("error"),
        OsStr::new("-y"),
        OsStr::new("-f"),
        OsStr::new("lavfi"),
        OsStr::new("-i"),
        OsStr::new(video),
        OsStr::new("-c:v"),
        OsStr::new("libx264"),
        OsStr::new("-preset"),
        OsStr::new("ultrafast"),
        OsStr::new("-b:v"),
        OsStr::new("100k"),
        path.as_os_str(),
    ]);
}

/// Generate an MKV with one video stream and two audio streams.
pub fn generate_multi_stream_mkv(path: &Path, duration_secs: u32, video_kbps: u32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let video = format!(
        "testsrc2=size=320x240:rate=30:duration={}",
        duration_secs
    );
    let a1 = format!("sine=frequency=440:duration={}", duration_secs);
    let a2 = format!("sine=frequency=880:duration={}", duration_secs);
    let bitrate = format!("{}k", video_kbps);
    run_ffmpeg([
        OsStr::new("-hide_banner"),
        OsStr::new("-loglevel"),
        OsStr::new("error"),
        OsStr::new("-y"),
        OsStr::new("-f"),
        OsStr::new("lavfi"),
        OsStr::new("-i"),
        OsStr::new(&video),
        OsStr::new("-f"),
        OsStr::new("lavfi"),
        OsStr::new("-i"),
        OsStr::new(&a1),
        OsStr::new("-f"),
        OsStr::new("lavfi"),
        OsStr::new("-i"),
        OsStr::new(&a2),
        OsStr::new("-map"),
        OsStr::new("0:v"),
        OsStr::new("-map"),
        OsStr::new("1:a"),
        OsStr::new("-map"),
        OsStr::new("2:a"),
        OsStr::new("-c:v"),
        OsStr::new("libx264"),
        OsStr::new("-preset"),
        OsStr::new("ultrafast"),
        OsStr::new("-b:v"),
        OsStr::new(&bitrate),
        OsStr::new("-g"),
        OsStr::new("30"),
        OsStr::new("-keyint_min"),
        OsStr::new("30"),
        OsStr::new("-c:a"),
        OsStr::new("aac"),
        OsStr::new("-b:a"),
        OsStr::new("96k"),
        OsStr::new("-shortest"),
        path.as_os_str(),
    ]);
}

pub fn probe_duration(path: &Path) -> f64 {
    let output = Command::new("ffprobe")
        .args([
            OsStr::new("-v"),
            OsStr::new("error"),
            OsStr::new("-show_entries"),
            OsStr::new("format=duration"),
            OsStr::new("-of"),
            OsStr::new("default=noprint_wrappers=1:nokey=1"),
            path.as_os_str(),
        ])
        .output()
        .expect("ffprobe must be installed");
    assert!(
        output.status.success(),
        "ffprobe failed for {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<f64>()
        .expect("valid duration")
}

pub fn probe_stream_types(path: &Path) -> Vec<String> {
    let output = Command::new("ffprobe")
        .args([
            OsStr::new("-v"),
            OsStr::new("error"),
            OsStr::new("-show_entries"),
            OsStr::new("stream=codec_type"),
            OsStr::new("-of"),
            OsStr::new("csv=p=0"),
            path.as_os_str(),
        ])
        .output()
        .expect("ffprobe must be installed");
    assert!(
        output.status.success(),
        "ffprobe failed for {}: {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let mut types: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim().trim_end_matches(',').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    types.sort();
    types
}

pub fn probe_codecs(path: &Path) -> Vec<String> {
    let output = Command::new("ffprobe")
        .args([
            OsStr::new("-v"),
            OsStr::new("error"),
            OsStr::new("-show_entries"),
            OsStr::new("stream=codec_name"),
            OsStr::new("-of"),
            OsStr::new("csv=p=0"),
            path.as_os_str(),
        ])
        .output()
        .expect("ffprobe must be installed");
    assert!(output.status.success());
    let mut codecs: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|l| l.trim().trim_end_matches(',').to_string())
        .filter(|l| !l.is_empty())
        .collect();
    codecs.sort();
    codecs
}

pub fn has_temp_dirs(input: &Path) -> bool {
    fn walk(dir: &Path) -> bool {
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(".video-splitter-tmp-") {
                    return true;
                }
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) && walk(&entry.path()) {
                    return true;
                }
            }
        }
        false
    }
    walk(input)
}
