/// Minimum segment duration in seconds.
pub const MIN_SEGMENT_SECONDS: f64 = 1.0;
/// Maximum number of split attempts per split call.
pub const MAX_SPLIT_ATTEMPTS: usize = 8;
/// Safety factor applied to the raw duration estimate.
pub const ESTIMATE_FACTOR: f64 = 0.92;

/// Validate a parsed media duration.
pub fn validate_duration(duration: f64) -> Result<f64, String> {
    if duration.is_finite() && duration > 0.0 {
        Ok(duration)
    } else {
        Err(format!("无效的视频时长: {}", duration))
    }
}

/// Estimate the initial segment duration in seconds.
///
/// `total_duration * target_bytes / source_bytes * 0.92`, then:
/// 1. `< 1` => `1`
/// 2. `>= total_duration` => `max(1, total_duration / 2)`
/// 3. otherwise the estimate.
///
/// Returns `None` when inputs are invalid (non-finite, non-positive, or zero
/// source bytes).
pub fn estimate_segment_duration(
    total_duration: f64,
    target_bytes: u64,
    source_bytes: u64,
) -> Option<f64> {
    if !total_duration.is_finite() || total_duration <= 0.0 || target_bytes == 0 || source_bytes == 0
    {
        return None;
    }
    let raw = total_duration * (target_bytes as f64) / (source_bytes as f64) * ESTIMATE_FACTOR;
    let duration = if !raw.is_finite() || raw < MIN_SEGMENT_SECONDS {
        MIN_SEGMENT_SECONDS
    } else if raw >= total_duration {
        (total_duration / 2.0).max(MIN_SEGMENT_SECONDS)
    } else {
        raw
    };
    if duration.is_finite() && duration > 0.0 {
        Some(duration)
    } else {
        None
    }
}

/// Halve the segment duration for a retry, never going below 1 second.
pub fn next_retry_duration(current: f64) -> f64 {
    (current / 2.0).max(MIN_SEGMENT_SECONDS)
}

/// Format a segment duration for FFmpeg with millisecond precision.
/// Rejects non-finite or non-positive values.
pub fn format_segment_duration(seconds: f64) -> Option<String> {
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    Some(format!("{:.3}", seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_formula_normal_case() {
        // 100s * (1 MiB / 2 MiB) * 0.92 = 46s
        let d = estimate_segment_duration(100.0, 1024 * 1024, 2 * 1024 * 1024).unwrap();
        assert!((d - 46.0).abs() < 1e-9);
    }

    #[test]
    fn estimate_boundaries() {
        // Raw estimate below 1s => 1s.
        let d = estimate_segment_duration(2.0, 1, 4).unwrap();
        assert_eq!(d, 1.0);

        // Raw estimate >= total duration => max(1, total / 2).
        let d = estimate_segment_duration(10.0, 110, 100).unwrap();
        assert_eq!(d, 5.0);

        // Very short video where total/2 < 1 => 1s.
        let d = estimate_segment_duration(1.0, 110, 100).unwrap();
        assert_eq!(d, 1.0);
    }

    #[test]
    fn estimate_rejects_invalid_inputs() {
        assert!(estimate_segment_duration(0.0, 1, 2).is_none());
        assert!(estimate_segment_duration(-5.0, 1, 2).is_none());
        assert!(estimate_segment_duration(f64::NAN, 1, 2).is_none());
        assert!(estimate_segment_duration(f64::INFINITY, 1, 2).is_none());
        assert!(estimate_segment_duration(10.0, 0, 2).is_none());
        assert!(estimate_segment_duration(10.0, 1, 0).is_none());
    }

    #[test]
    fn retry_duration_halves_with_floor_of_one_second() {
        let mut d = 10.0;
        let mut seen = Vec::new();
        for _ in 0..MAX_SPLIT_ATTEMPTS {
            seen.push(d);
            d = next_retry_duration(d);
        }
        assert_eq!(seen, vec![10.0, 5.0, 2.5, 1.25, 1.0, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn duration_validity_and_formatting() {
        assert!(validate_duration(0.0).is_err());
        assert!(validate_duration(-1.0).is_err());
        assert!(validate_duration(f64::NAN).is_err());
        assert!(validate_duration(f64::INFINITY).is_err());
        assert_eq!(validate_duration(12.5).unwrap(), 12.5);

        assert_eq!(format_segment_duration(1.0).unwrap(), "1.000");
        assert_eq!(format_segment_duration(1.23456).unwrap(), "1.235");
        assert!(format_segment_duration(0.0).is_none());
        assert!(format_segment_duration(f64::NAN).is_none());
        assert!(format_segment_duration(f64::INFINITY).is_none());
    }
}
