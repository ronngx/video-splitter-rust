mod common;

use common::*;
use std::cell::Cell;
use std::fs;
use std::path::{Path, PathBuf};

use video_splitter_rust::config::{validate_config, RawConfig};
use video_splitter_rust::logger::Logger;
use video_splitter_rust::media::{MediaEngine, MediaError, SystemMediaEngine};
use video_splitter_rust::publish::{FsPublisher, PublishOutcome, Publisher};
use video_splitter_rust::task::{run_task, run_validated_task_with, FailureKind};
use video_splitter_rust::ValidatedConfig;

fn raw_config(input: PathBuf, logs: PathBuf, target_mib: u64) -> RawConfig {
    RawConfig {
        input_dir: input,
        target_mib,
        ffmpeg: None,
        ffprobe: None,
        log_dir: Some(logs),
    }
}

#[test]
fn single_video_split_into_compliant_readable_parts() {
    let dir = TestDir::new("single");
    let input = dir.input();
    let logs = dir.logs();
    let source = input.join("main.mp4");
    generate_mp4(&source, 6, 2500);
    let source_size = fs::metadata(&source).unwrap().len();
    assert!(source_size > 1024 * 1024);
    let original_types = probe_stream_types(&source);
    let original_codecs = probe_codecs(&source);

    let report = run_task(raw_config(input.clone(), logs.clone(), 1)).unwrap();

    assert_eq!(report.discovered, 1);
    assert_eq!(report.skipped, 0);
    assert_eq!(report.succeeded, 1);
    assert_eq!(report.failed, 0);
    assert!(!source.exists(), "source must be deleted after publishing");
    assert!(report.outputs.len() >= 2);
    assert!(!has_temp_dirs(&input));

    for (i, out) in report.outputs.iter().enumerate() {
        assert_eq!(out.parent().unwrap(), input.as_path());
        assert_eq!(
            out.file_name().unwrap().to_string_lossy(),
            format!("main_part{:04}.mp4", i + 1)
        );
        let size = fs::metadata(out).unwrap().len();
        assert!(size > 0 && size <= 1024 * 1024, "invalid part size {}", size);
        let duration = probe_duration(out);
        assert!(duration.is_finite() && duration > 0.0);
        assert_eq!(probe_stream_types(out), original_types);
        assert_eq!(probe_codecs(out), original_codecs);
    }

    let log = fs::read_to_string(&report.log_file).unwrap();
    assert!(log.lines().all(|l| l.contains(&report.task_id)));
    for needle in [
        "任务开始",
        "参数摘要",
        "FFprobe",
        "FFmpeg",
        "分割规划",
        "分割尝试",
        "已发布最终分片",
        "源文件删除成功",
        "任务结束",
    ] {
        assert!(log.contains(needle), "log missing {:?}", needle);
    }
}

#[test]
fn small_video_is_skipped_and_unchanged() {
    let dir = TestDir::new("small");
    let input = dir.input();
    let logs = dir.logs();
    let source = input.join("tiny.mp4");
    generate_small_mp4(&source);
    let before = fs::read(&source).unwrap();
    assert!(before.len() < 1024 * 1024);

    let report = run_task(raw_config(input.clone(), logs, 1)).unwrap();
    assert_eq!(report.discovered, 1);
    assert_eq!(report.skipped, 1);
    assert_eq!(report.succeeded, 0);
    assert_eq!(report.failed, 0);
    assert!(report.outputs.is_empty());
    assert_eq!(fs::read(&source).unwrap(), before);
    assert_eq!(fs::read_dir(&input).unwrap().count(), 1);
}

#[test]
fn batch_recursive_directories_and_special_character_paths() {
    let dir = TestDir::new("batch");
    let input = dir.input();
    let logs = dir.logs();

    let fixture = dir.path.join("fixture.mp4");
    generate_mp4(&fixture, 6, 2500);

    let nested = input.join("a").join("b");
    let special_dir = input.join("中文 目录 [测试] #1");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir_all(&special_dir).unwrap();
    let source_a = nested.join("alpha.mp4");
    let source_b = special_dir.join("视频 片段 (demo) & [1].mp4");
    fs::copy(&fixture, &source_a).unwrap();
    fs::copy(&fixture, &source_b).unwrap();
    fs::remove_file(&fixture).unwrap();

    let small = special_dir.join("small.MOV");
    generate_small_mp4(&small);
    fs::write(input.join("notes.txt"), b"not a video").unwrap();

    let report = run_task(raw_config(input.clone(), logs, 1)).unwrap();

    assert_eq!(report.discovered, 3);
    assert_eq!(report.skipped, 1);
    assert_eq!(report.succeeded, 2);
    assert_eq!(report.failed, 0);
    assert!(!source_a.exists());
    assert!(!source_b.exists());
    assert!(small.exists());
    assert!(input.join("notes.txt").exists());
    assert!(report.outputs.len() >= 4);
    assert!(!has_temp_dirs(&input));

    let mut count_a = 0;
    let mut count_b = 0;
    for out in &report.outputs {
        let size = fs::metadata(out).unwrap().len();
        assert!(size > 0 && size <= 1024 * 1024);
        assert!(probe_duration(out) > 0.0);
        if out.parent().unwrap() == nested.as_path() {
            count_a += 1;
            let name = out.file_name().unwrap().to_string_lossy();
            assert!(name.starts_with("alpha_part") && name.ends_with(".mp4"));
        } else if out.parent().unwrap() == special_dir.as_path() {
            count_b += 1;
            let name = out.file_name().unwrap().to_string_lossy();
            assert!(name.starts_with("视频 片段 (demo) & [1]_part"));
            assert!(name.ends_with(".mp4"));
        } else {
            panic!("unexpected output location: {}", out.display());
        }
    }
    assert!(count_a >= 2 && count_b >= 2);
}

#[test]
fn existing_output_names_are_never_overwritten() {
    let dir = TestDir::new("collision");
    let input = dir.input();
    let logs = dir.logs();
    let source = input.join("lecture.mp4");
    generate_mp4(&source, 6, 2500);

    let marker1 = input.join("lecture_part0001.mp4");
    let marker2 = input.join("lecture_part0001_dup001.mp4");
    fs::write(&marker1, b"EXISTING-FILE-1").unwrap();
    fs::write(&marker2, b"EXISTING-FILE-2").unwrap();

    let report = run_task(raw_config(input.clone(), logs, 1)).unwrap();
    assert_eq!(report.succeeded, 1);
    assert_eq!(report.failed, 0);
    assert!(!source.exists());
    assert_eq!(fs::read(&marker1).unwrap(), b"EXISTING-FILE-1");
    assert_eq!(fs::read(&marker2).unwrap(), b"EXISTING-FILE-2");
    assert!(!report.outputs.contains(&marker1));
    assert!(!report.outputs.contains(&marker2));
    let dup2 = input.join("lecture_part0001_dup002.mp4");
    assert!(report.outputs.contains(&dup2), "expected dup002 in outputs: {:?}", report.outputs);
    assert!(report.outputs.len() >= 2);
    for out in &report.outputs {
        assert!(fs::metadata(out).unwrap().len() <= 1024 * 1024);
    }
}

#[test]
fn multi_audio_and_video_streams_are_preserved_in_mkv() {
    let dir = TestDir::new("streams");
    let input = dir.input();
    let logs = dir.logs();
    let source = input.join("multi.mkv");
    generate_multi_stream_mkv(&source, 6, 2500);
    assert!(fs::metadata(&source).unwrap().len() > 1024 * 1024);
    let original_types = probe_stream_types(&source);
    assert_eq!(original_types.iter().filter(|t| *t == "video").count(), 1);
    assert_eq!(original_types.iter().filter(|t| *t == "audio").count(), 2);
    let original_codecs = probe_codecs(&source);

    let report = run_task(raw_config(input.clone(), logs, 1)).unwrap();
    assert_eq!(report.succeeded, 1, "failures: {:?}", report.failures);
    assert!(!source.exists());
    assert!(report.outputs.len() >= 2);
    for (i, out) in report.outputs.iter().enumerate() {
        assert_eq!(
            out.file_name().unwrap().to_string_lossy(),
            format!("multi_part{:04}.mkv", i + 1)
        );
        let size = fs::metadata(out).unwrap().len();
        assert!(size > 0 && size <= 1024 * 1024);
        assert_eq!(probe_stream_types(out), original_types);
        assert_eq!(probe_codecs(out), original_codecs);
        assert!(probe_duration(out) > 0.0);
    }
}

#[test]
fn corrupt_media_fails_without_stopping_batch() {
    let dir = TestDir::new("corrupt");
    let input = dir.input();
    let logs = dir.logs();
    let broken = input.join("broken.mp4");
    fs::write(&broken, vec![0u8; 1024 * 1024 + 5000]).unwrap();
    let good = input.join("good.mp4");
    generate_mp4(&good, 6, 2500);

    let report = run_task(raw_config(input.clone(), logs, 1)).unwrap();
    assert_eq!(report.discovered, 2);
    assert_eq!(report.failed, 1);
    assert_eq!(report.succeeded, 1);
    assert!(broken.exists());
    assert!(!good.exists());
    assert_eq!(report.failures[0].source, broken);
    assert_eq!(report.failures[0].kind, FailureKind::Metadata);
    assert!(report.outputs.len() >= 2);
    assert!(!has_temp_dirs(&input));
}

struct FailingPublisher {
    inner: FsPublisher,
    fail_on_call: usize,
    calls: Cell<usize>,
}

impl Publisher for FailingPublisher {
    fn publish_new(&self, src: &Path, dest: &Path) -> Result<PublishOutcome, String> {
        let n = self.calls.get() + 1;
        self.calls.set(n);
        if n == self.fail_on_call {
            return Err("simulated disk full during publish".to_string());
        }
        self.inner.publish_new(src, dest)
    }

    fn remove_published(&self, path: &Path) -> Result<(), String> {
        self.inner.remove_published(path)
    }
}

#[test]
fn publish_failure_rolls_back_and_keeps_source() {
    let dir = TestDir::new("publish-fail");
    let input = dir.input();
    let logs = dir.logs();
    let source = input.join("clip.mp4");
    generate_mp4(&source, 6, 2500);
    let source_bytes = fs::read(&source).unwrap();

    let raw = raw_config(input.clone(), logs, 1);
    let validated: ValidatedConfig = validate_config(&raw).unwrap();
    let mut engine = SystemMediaEngine::new(validated.ffmpeg.clone(), validated.ffprobe.clone());
    let publisher = FailingPublisher {
        inner: FsPublisher,
        fail_on_call: 2,
        calls: Cell::new(0),
    };

    let report = run_validated_task_with(&validated, &mut engine, &publisher).unwrap();
    assert_eq!(report.failed, 1);
    assert_eq!(report.succeeded, 0);
    assert_eq!(report.failures[0].kind, FailureKind::Publish);
    assert!(report.outputs.is_empty());
    assert!(source.exists());
    assert_eq!(fs::read(&source).unwrap(), source_bytes);
    let leftovers: Vec<PathBuf> = fs::read_dir(&input)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p != &source)
        .collect();
    assert!(
        leftovers.is_empty(),
        "all published parts must be rolled back: {:?}",
        leftovers
    );
    assert!(!has_temp_dirs(&input));
}

struct SwapSourcePublisher {
    inner: FsPublisher,
    source: PathBuf,
    backup: PathBuf,
    swapped: Cell<bool>,
}

impl Publisher for SwapSourcePublisher {
    fn publish_new(&self, src: &Path, dest: &Path) -> Result<PublishOutcome, String> {
        let outcome = self.inner.publish_new(src, dest)?;
        if outcome == PublishOutcome::Published && !self.swapped.get() {
            self.swapped.set(true);
            fs::rename(&self.source, &self.backup).unwrap();
            fs::create_dir(&self.source).unwrap();
        }
        Ok(outcome)
    }

    fn remove_published(&self, path: &Path) -> Result<(), String> {
        self.inner.remove_published(path)
    }
}

#[test]
fn source_cleanup_failure_keeps_published_parts_and_reports_failure() {
    let dir = TestDir::new("cleanup-fail");
    let input = dir.input();
    let logs = dir.logs();
    let source = input.join("locked.mp4");
    generate_mp4(&source, 6, 2500);

    let raw = raw_config(input.clone(), logs, 1);
    let validated = validate_config(&raw).unwrap();
    let mut engine = SystemMediaEngine::new(validated.ffmpeg.clone(), validated.ffprobe.clone());
    let backup = input.join("locked_source_backup.mp4");
    let publisher = SwapSourcePublisher {
        inner: FsPublisher,
        source: source.clone(),
        backup: backup.clone(),
        swapped: Cell::new(false),
    };

    let report = run_validated_task_with(&validated, &mut engine, &publisher).unwrap();
    assert_eq!(report.failed, 1);
    assert_eq!(report.succeeded, 0);
    assert_eq!(report.failures[0].kind, FailureKind::SourceCleanup);
    assert!(report.outputs.len() >= 2);
    assert!(report.outputs.iter().all(|p| p.exists()));
    assert!(backup.exists());
}

struct DiskFullEngine;

impl MediaEngine for DiskFullEngine {
    fn probe_duration(&mut self, _input: &Path, _logger: &mut Logger) -> Result<f64, MediaError> {
        Ok(10.0)
    }
    fn segment(
        &mut self,
        _input: &Path,
        _output_pattern: &Path,
        _segment_seconds: f64,
        _logger: &mut Logger,
    ) -> Result<(), MediaError> {
        Err(MediaError::new(
            "No space left on device (simulated disk full)",
        ))
    }
}

#[test]
fn simulated_disk_full_preserves_source_and_cleans_temp() {
    let dir = TestDir::new("diskfull");
    let input = dir.input();
    let logs = dir.logs();
    let source = input.join("big.mp4");
    fs::write(&source, vec![1u8; 1024 * 1024 + 100]).unwrap();

    let raw = raw_config(input.clone(), logs, 1);
    let validated = validate_config(&raw).unwrap();
    let publisher = FsPublisher;
    let report =
        run_validated_task_with(&validated, &mut DiskFullEngine, &publisher).unwrap();

    assert_eq!(report.failed, 1);
    assert_eq!(report.succeeded, 0);
    assert_eq!(report.outputs.len(), 0);
    assert!(source.exists());
    assert!(report.failures[0]
        .reason
        .contains("No space left on device"));
    assert!(!has_temp_dirs(&input));
    let leftovers: Vec<_> = fs::read_dir(&input)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p != &source)
        .collect();
    assert!(leftovers.is_empty());
}

struct InvalidDurationEngine;

impl MediaEngine for InvalidDurationEngine {
    fn probe_duration(&mut self, _input: &Path, _logger: &mut Logger) -> Result<f64, MediaError> {
        Ok(f64::NAN)
    }
    fn segment(
        &mut self,
        _input: &Path,
        _output_pattern: &Path,
        _segment_seconds: f64,
        _logger: &mut Logger,
    ) -> Result<(), MediaError> {
        panic!("segment must not be called with invalid duration");
    }
}

#[test]
fn invalid_duration_marks_failure_without_touching_source() {
    let dir = TestDir::new("invaliddur");
    let input = dir.input();
    let logs = dir.logs();
    let source = input.join("bad.mp4");
    fs::write(&source, vec![2u8; 1024 * 1024 + 100]).unwrap();

    let raw = raw_config(input.clone(), logs, 1);
    let validated = validate_config(&raw).unwrap();
    let publisher = FsPublisher;
    let report =
        run_validated_task_with(&validated, &mut InvalidDurationEngine, &publisher).unwrap();
    assert_eq!(report.failed, 1);
    assert_eq!(report.failures[0].kind, FailureKind::Metadata);
    assert!(source.exists());
    assert!(report.outputs.is_empty());
    assert!(!has_temp_dirs(&input));
}
