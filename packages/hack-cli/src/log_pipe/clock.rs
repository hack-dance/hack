//! Native needs a Unix timestamp. Docker gets the user's time expression,
//! except that its duration parser requires hours for days and weeks.
use crate::settings;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(crate) struct Bound {
    pub millis: i128,
    pub docker: String,
}

impl Bound {
    /// Keep the permissive date parser in the compatibility CLI responsible
    /// for spellings outside the documented RFC3339 and duration forms.
    pub fn parse(raw: &str, now: i128) -> Option<Self> {
        let value = settings::trim(raw);
        if value.eq_ignore_ascii_case("now") {
            return Some(Self {
                millis: now,
                docker: value.into(),
            });
        }
        let suffix = value.chars().last()?;
        let unit = suffix.to_ascii_lowercase();
        let seconds = match unit {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86400,
            'w' => 604800,
            _ => {
                // ECMAScript Date rejects leap seconds.
                if value.get(17..19) == Some("60") {
                    return None;
                }
                let stamp = OffsetDateTime::parse(value, &Rfc3339).ok()?;
                return Some(Self {
                    millis: stamp.unix_timestamp_nanos().div_euclid(1_000_000),
                    docker: value.into(),
                });
            }
        };
        let digits = settings::trim(value.strip_suffix(suffix)?);
        if !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let amount = digits.parse::<u64>().ok()?.checked_mul(seconds)?;
        if amount == 0 {
            return None;
        }
        let millis = now - i128::from(amount) * 1000;
        if millis.abs() > 8_640_000_000_000_000 {
            return None;
        }
        let docker = if matches!(unit, 'd' | 'w') {
            format!("{}h", amount / 3600)
        } else {
            format!("{digits}{unit}")
        };
        Some(Self { millis, docker })
    }
}
