use std::ffi::OsStr;
use std::path::Path;

/// Build `<stem>_part<index padded to at least 4 digits><ext>`.
///
/// `ext` includes the leading dot (e.g. `.mp4`) and may be empty.
pub fn part_filename(stem: &str, ext: &str, index: u64) -> String {
    format!("{stem}_part{index:04}{ext}")
}

/// Build the `dup` collision-avoidance variant:
/// `<stem>_part<index>_dup<dup padded to at least 3 digits><ext>`.
pub fn dup_filename(stem: &str, ext: &str, index: u64, dup: u64) -> String {
    format!("{stem}_part{index:04}_dup{dup:03}{ext}")
}

/// Candidate name for a part index; `dup == 0` is the standard name, any
/// larger value is the corresponding duplication suffix.
pub fn candidate_filename(stem: &str, ext: &str, index: u64, dup: u64) -> String {
    if dup == 0 {
        part_filename(stem, ext, index)
    } else {
        dup_filename(stem, ext, index, dup)
    }
}

/// Split a source path into naming base (stem) and extension including dot.
pub fn naming_parts(source: &Path) -> (String, String) {
    let stem = source
        .file_stem()
        .and_then(OsStr::to_str)
        .map(|s| s.to_string())
        .unwrap_or_else(|| source.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "video".to_string()));
    let ext = source
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (stem, ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_names_pad_to_four_digits() {
        assert_eq!(part_filename("lecture", ".mp4", 1), "lecture_part0001.mp4");
        assert_eq!(part_filename("lecture", ".mp4", 9), "lecture_part0009.mp4");
        assert_eq!(part_filename("lecture", ".mp4", 10), "lecture_part0010.mp4");
        assert_eq!(part_filename("lecture", ".mp4", 9999), "lecture_part9999.mp4");
    }

    #[test]
    fn numbers_above_four_digits_are_not_truncated() {
        assert_eq!(part_filename("lecture", ".mp4", 10000), "lecture_part10000.mp4");
    }

    #[test]
    fn dup_suffixes_increment_with_padding() {
        assert_eq!(
            dup_filename("lecture", ".mp4", 1, 1),
            "lecture_part0001_dup001.mp4"
        );
        assert_eq!(
            dup_filename("lecture", ".mp4", 1, 2),
            "lecture_part0001_dup002.mp4"
        );
        assert_eq!(
            dup_filename("lecture", ".mp4", 1, 1000),
            "lecture_part0001_dup1000.mp4"
        );
        assert_eq!(
            candidate_filename("lecture", ".mp4", 3, 0),
            "lecture_part0003.mp4"
        );
        assert_eq!(
            candidate_filename("lecture", ".mp4", 3, 1),
            "lecture_part0003_dup001.mp4"
        );
    }

    #[test]
    fn naming_parts_preserve_original_extension_and_dots() {
        let (stem, ext) = naming_parts(Path::new("dir/my.lecture.MP4"));
        assert_eq!(stem, "my.lecture");
        assert_eq!(ext, ".MP4");
        assert_eq!(part_filename(&stem, &ext, 2), "my.lecture_part0002.MP4");
    }
}
