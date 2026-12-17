//! Pure Go-style duration and HTTP-429 quota reset delay parsing helpers.

use std::time::Duration;

/// Parses a Go-style duration prefix (e.g. `1h14m24.123s`, `24.5s`, `373.801628ms`, `500ms`,
/// `100us`, `100µs`, `50ns`, `0s`). Bare numbers default to seconds (e.g. `Retry-After`).
pub fn parse_go_duration(s: &str) -> Option<Duration> {
    let mut rest = s.trim_start();
    if rest.is_empty() {
        return None;
    }
    let (mut total_secs, mut any_unit, mut bare_num) = (0.0f64, false, None);
    while !rest.is_empty() {
        let Some(num_len) = rest
            .char_indices()
            .take_while(|&(_, c)| c.is_ascii_digit() || c == '.')
            .map(|(i, c)| i + c.len_utf8())
            .last()
        else {
            break;
        };
        let num_str = &rest[..num_len];
        if num_str.is_empty() || num_str == "." || num_str.bytes().filter(|&b| b == b'.').count() > 1
        {
            break;
        }
        let val: f64 = num_str.parse().ok()?;
        if !val.is_finite() || val < 0.0 {
            return None;
        }
        rest = &rest[num_len..];
        let (mult, unit_len) = if rest.starts_with("ms") {
            (1e-3, 2)
        } else if rest.starts_with("us") {
            (1e-6, 2)
        } else if rest.starts_with("µs") {
            (1e-6, "µs".len())
        } else if rest.starts_with("μs") {
            (1e-6, "μs".len())
        } else if rest.starts_with("ns") {
            (1e-9, 2)
        } else if rest.starts_with('h') || rest.starts_with('H') {
            (3600.0, 1)
        } else if rest.starts_with('m') || rest.starts_with('M') {
            (60.0, 1)
        } else if rest.starts_with('s') || rest.starts_with('S') {
            (1.0, 1)
        } else {
            if !any_unit {
                bare_num = Some(val);
            }
            break;
        };
        total_secs += val * mult;
        any_unit = true;
        rest = &rest[unit_len..];
    }
    let secs = if any_unit { total_secs } else { bare_num? };
    secs.is_finite().then(|| Duration::from_secs_f64(secs.clamp(0.0, 86_400.0)))
}

/// Extracts an explicit reset/retry delay from quota exhaustion messages (`Resets in ...` or
/// `quotaResetDelay`).
pub fn parse_quota_reset_delay(text: &str) -> Option<Duration> {
    let lc = text.to_ascii_lowercase();
    if let Some(pos) = lc.find("resets in ") {
        if let Some(d) = parse_go_duration(&lc[pos + "resets in ".len()..]) {
            return Some(d);
        }
    }
    if let Some(pos) = lc.find("quotaresetdelay") {
        let tail = lc[pos + "quotaresetdelay".len()..]
            .trim_start_matches([':', '"', '\'', ' ', '\t']);
        if let Some(d) = parse_go_duration(tail) {
            return Some(d);
        }
    }
    None
}

/// Returns `true` when an HTTP 429 body reflects multi-second/hour individual quota exhaustion
/// (`>= 10s`) rather than a sub-second or burst rate limit (`500ms`, `373.801628ms`, `0s`).
pub fn is_long_term_quota_exhausted(body: &str) -> bool {
    if let Some(d) = parse_quota_reset_delay(body) {
        return d >= Duration::from_secs(10);
    }
    body.to_ascii_lowercase().contains("individual quota reached")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_go_durations_and_quota_reset_delays() {
        assert_eq!(parse_go_duration(""), None);
        assert_eq!(parse_go_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_go_duration("373.801628ms"), Some(Duration::from_secs_f64(0.373801628)));
        assert_eq!(parse_go_duration("24.5s"), Some(Duration::from_secs_f64(24.5)));
        assert_eq!(parse_go_duration("1h14m24.123s"), Some(Duration::from_secs_f64(4464.123)));
        assert_eq!(parse_go_duration("0s"), Some(Duration::ZERO));
        assert_eq!(parse_go_duration("100us"), Some(Duration::from_micros(100)));
        assert_eq!(parse_go_duration("100µs"), Some(Duration::from_micros(100)));
        assert_eq!(parse_go_duration("50ns"), Some(Duration::from_nanos(50)));
        assert_eq!(parse_go_duration("15"), Some(Duration::from_secs(15)));

        assert_eq!(parse_quota_reset_delay("Resets in 500ms."), Some(Duration::from_millis(500)));
        assert_eq!(
            parse_quota_reset_delay(r#"{"quotaResetDelay": "373.801628ms"}"#),
            Some(Duration::from_secs_f64(0.373801628))
        );
        assert!(
            parse_quota_reset_delay("Resets in 1h14m24.123s.").unwrap() >= Duration::from_secs(4464)
        );
        assert_eq!(parse_quota_reset_delay("rate limited"), None);

        assert!(!is_long_term_quota_exhausted("rate limited"));
        assert!(!is_long_term_quota_exhausted("Resets in 0s."));
        assert!(!is_long_term_quota_exhausted("Resets in 500ms."));
        assert!(!is_long_term_quota_exhausted(r#"{"quotaResetDelay": "373.801628ms"}"#));
        assert!(is_long_term_quota_exhausted("Resets in 24.5s."));
        assert!(is_long_term_quota_exhausted("Resets in 1h14m24.123s."));
        assert!(is_long_term_quota_exhausted("Individual quota reached."));
    }
}
