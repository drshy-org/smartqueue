//! Sizes as people read them.

/// One decimal from 1 GB on, and whole megabytes below that.
#[allow(clippy::cast_precision_loss)]
pub fn size(mb: u64) -> String {
    if mb < 1024 {
        format!("{mb} MB")
    } else {
        format!("{:.1} GB", mb as f64 / 1024.0)
    }
}

/// How long, in words.
pub fn time(secs: u64) -> String {
    match secs {
        0..120 => format!("{secs} s"),
        120..7_200 => format!("{} min", secs / 60),
        _ => format!("{} h {} min", secs / 3_600, secs / 60 % 60),
    }
}

/// For answers that programs read: gigabytes with two decimals.
#[allow(clippy::cast_precision_loss)]
pub fn gb(mb: u64) -> f64 {
    (mb as f64 / 1024.0 * 1_000.0).round() / 1_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_short() {
        assert_eq!(size(0), "0 MB");
        assert_eq!(size(1_023), "1023 MB");
        assert_eq!(size(1_024), "1.0 GB");
        assert_eq!(size(11_878), "11.6 GB");
        assert!((gb(11_878) - 11.6).abs() < 1e-9);
        assert!((gb(1) - 0.001).abs() < 1e-9);
    }

    #[test]
    fn small_sizes_come_back_as_they_were_given() {
        for mb in [1, 50, 100, 500, 640, 1_000, 1_500] {
            assert_eq!((gb(mb) * 1024.0).round(), mb as f64);
        }
    }
}
