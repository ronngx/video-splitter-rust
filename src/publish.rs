use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::logger::Logger;
use crate::naming::{candidate_filename, naming_parts};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishOutcome {
    Published,
    Exists,
}

/// File publishing backend. Implementations must never overwrite an existing
/// destination; they report `Exists` instead.
pub trait Publisher {
    fn publish_new(&self, src: &Path, dest: &Path) -> Result<PublishOutcome, String>;
    fn remove_published(&self, path: &Path) -> Result<(), String>;
}

/// Real filesystem publisher.
///
/// Primary strategy is an atomic hard link (fails with `AlreadyExists` if the
/// destination exists, on both Unix and Windows). If hard links are not
/// supported by the filesystem, it falls back to a race-safe
/// `create_new` reservation followed by a copy.
pub struct FsPublisher;

impl FsPublisher {
    fn publish_via_copy(&self, src: &Path, dest: &Path) -> Result<PublishOutcome, String> {
        let mut dest_file = match OpenOptions::new().write(true).create_new(true).open(dest) {
            Ok(f) => f,
            Err(e) if is_already_exists(&e) => return Ok(PublishOutcome::Exists),
            Err(e) => return Err(format!("无法创建目标文件 {}: {}", dest.display(), e)),
        };
        let copy_result = (|| -> io::Result<()> {
            let mut src_file = File::open(src)?;
            io::copy(&mut src_file, &mut dest_file)?;
            dest_file.sync_all()?;
            Ok(())
        })();
        if let Err(e) = copy_result {
            drop(dest_file);
            let _ = fs::remove_file(dest);
            return Err(format!("复制到目标文件失败 {}: {}", dest.display(), e));
        }
        Ok(PublishOutcome::Published)
    }
}

impl Publisher for FsPublisher {
    fn publish_new(&self, src: &Path, dest: &Path) -> Result<PublishOutcome, String> {
        match fs::hard_link(src, dest) {
            Ok(()) => Ok(PublishOutcome::Published),
            Err(e) if is_already_exists(&e) => Ok(PublishOutcome::Exists),
            Err(link_err) => {
                // Destination might exist but have produced an unmapped error.
                if dest.exists() {
                    return Ok(PublishOutcome::Exists);
                }
                self.publish_via_copy(src, dest).map_err(|copy_err| {
                    format!("发布失败 (hard_link: {}; fallback: {})", link_err, copy_err)
                })
            }
        }
    }

    fn remove_published(&self, path: &Path) -> Result<(), String> {
        fs::remove_file(path).map_err(|e| format!("无法删除 {}: {}", path.display(), e))
    }
}

fn is_already_exists(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::AlreadyExists {
        return true;
    }
    #[cfg(unix)]
    {
        if e.raw_os_error() == Some(17) {
            return true;
        }
    }
    #[cfg(windows)]
    {
        if matches!(e.raw_os_error(), Some(80) | Some(183)) {
            return true;
        }
    }
    false
}

/// Validate final parts, publish them with collision avoidance, and roll back
/// all files published by this call if any publish step fails.
///
/// Returns published destination paths sorted by final file name.
pub fn publish_final_parts<P: Publisher + ?Sized>(
    parts: &[PathBuf],
    source: &Path,
    target_bytes: u64,
    publisher: &P,
    logger: &mut Logger,
) -> Result<Vec<PathBuf>, String> {
    if parts.is_empty() {
        return Err("没有可发布的最终分片".to_string());
    }
    // Validate every final part before touching the destination directory.
    for part in parts {
        let meta = fs::metadata(part)
            .map_err(|e| format!("最终分片验证失败 {}: {}", part.display(), e))?;
        if !meta.is_file() {
            return Err(format!("最终分片不是普通文件: {}", part.display()));
        }
        if meta.len() == 0 {
            return Err(format!("最终分片为空文件: {}", part.display()));
        }
        if meta.len() > target_bytes {
            return Err(format!(
                "最终分片超过目标大小: {} ({} > {} 字节)",
                part.display(),
                meta.len(),
                target_bytes
            ));
        }
    }

    let source_dir = source.parent().unwrap_or_else(|| Path::new("."));
    let (stem, ext) = naming_parts(source);
    let mut published: Vec<PathBuf> = Vec::new();

    for (i, part) in parts.iter().enumerate() {
        let part_index = (i as u64) + 1;
        let mut dup: u64 = 0;
        let max_dup: u64 = 1_000_000;
        loop {
            if dup > max_dup {
                let err = format!(
                    "无法为第 {} 个分片找到可用文件名 ({}_part{:04})",
                    part_index, stem, part_index
                );
                rollback(publisher, &published, logger);
                return Err(err);
            }
            let name = candidate_filename(&stem, &ext, part_index, dup);
            let dest = source_dir.join(&name);
            match publisher.publish_new(part, &dest) {
                Ok(PublishOutcome::Published) => {
                    let size = fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
                    logger.info(format!(
                        "已发布最终分片: {} ({} 字节)",
                        dest.display(),
                        size
                    ));
                    published.push(dest);
                    break;
                }
                Ok(PublishOutcome::Exists) => {
                    logger.warn(format!(
                        "输出文件名已存在，尝试重名后缀: {}",
                        dest.display()
                    ));
                    dup += 1;
                }
                Err(e) => {
                    logger.error(format!(
                        "发布最终分片失败 {} -> {}: {}",
                        part.display(),
                        dest.display(),
                        e
                    ));
                    rollback(publisher, &published, logger);
                    return Err(format!("发布最终分片失败: {}", e));
                }
            }
        }
    }

    published.sort_by(|a, b| {
        let an = a.file_name().map(|n| n.to_string_lossy().into_owned());
        let bn = b.file_name().map(|n| n.to_string_lossy().into_owned());
        an.cmp(&bn)
    });
    logger.info(format!("全部 {} 个最终分片发布成功", published.len()));
    Ok(published)
}

fn rollback<P: Publisher + ?Sized>(publisher: &P, published: &[PathBuf], logger: &mut Logger) {
    for path in published.iter().rev() {
        match publisher.remove_published(path) {
            Ok(()) => logger.warn(format!("回滚: 已删除本次发布的分片 {}", path.display())),
            Err(e) => logger.error(format!(
                "回滚: 删除本次发布的分片失败 {}: {}",
                path.display(),
                e
            )),
        }
    }
}
