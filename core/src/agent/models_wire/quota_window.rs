//! Canonical `QuotaWindow` enum (Layer 0.5 pure data) shared across telemetry rollups, model
//! routing/quota projections, UI routes, and downstream provider/harness adapters.

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub const DEFAULT_USAGE_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

/// Unified canonical observation & quota window across telemetry rollups, UI routes,
/// and shared-slot guardrail summaries (`5m`, `15m`, `1h`, `6h`, `24h`, `7d`, `30d`, `all`,
/// and `peak_hour`). `20h` is retired as a global window enum and expressed via
/// `RollingBudget.window_ms`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, JsonSchema)]
pub enum QuotaWindow {
    W5m,
    W15m,
    W1h,
    W6h,
    W24h,
    W7d,
    W30d,
    WAll,
    PeakHour,
}

impl QuotaWindow {
    pub const ALL: &'static [Self] = &[
        Self::W5m,
        Self::W15m,
        Self::W1h,
        Self::W6h,
        Self::W24h,
        Self::W7d,
        Self::W30d,
        Self::WAll,
        Self::PeakHour,
    ];

    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::W1h);
        };
        match trimmed.to_ascii_lowercase().as_str() {
            "5m" | "w5m" => Ok(Self::W5m),
            "15m" | "w15m" => Ok(Self::W15m),
            "1h" | "w1h" => Ok(Self::W1h),
            "6h" | "w6h" => Ok(Self::W6h),
            "24h" | "w24h" => Ok(Self::W24h),
            "7d" | "w7d" => Ok(Self::W7d),
            "30d" | "w30d" => Ok(Self::W30d),
            "all" | "wall" => Ok(Self::WAll),
            "peak_hour" => Ok(Self::PeakHour),
            other => Err(format!(
                "invalid window '{other}'; expected one of 5m, 15m, 1h, 6h, 24h, 7d, 30d, all, peak_hour"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::W5m => "5m",
            Self::W15m => "15m",
            Self::W1h => "1h",
            Self::W6h => "6h",
            Self::W24h => "24h",
            Self::W7d => "7d",
            Self::W30d => "30d",
            Self::WAll => "all",
            Self::PeakHour => "peak_hour",
        }
    }

    /// Canonical map-key wire spelling used inside `QuotaGuardrail.windows`
    /// (`w5m`, `w15m`, `w1h`, `w6h`, `w24h`, `w7d`, `w30d`, `all`, `peak_hour`).
    pub const fn slot_key(self) -> &'static str {
        match self {
            Self::W5m => "w5m",
            Self::W15m => "w15m",
            Self::W1h => "w1h",
            Self::W6h => "w6h",
            Self::W24h => "w24h",
            Self::W7d => "w7d",
            Self::W30d => "w30d",
            Self::WAll => "all",
            Self::PeakHour => "peak_hour",
        }
    }

    pub const fn duration_ms(self) -> Option<i64> {
        match self {
            Self::W5m => Some(5 * 60_000),
            Self::W15m => Some(15 * 60_000),
            Self::W1h => Some(3_600_000),
            Self::W6h => Some(6 * 3_600_000),
            Self::W24h => Some(DEFAULT_USAGE_WINDOW_MS),
            Self::W7d => Some(7 * 86_400_000),
            Self::W30d => Some(30 * 86_400_000),
            Self::WAll | Self::PeakHour => None,
        }
    }

    pub const fn fixed_step_ms(self) -> Option<i64> {
        match self {
            Self::W5m | Self::W15m | Self::W1h => Some(60_000),
            Self::W6h => Some(3 * 60_000),
            Self::W24h => Some(12 * 60_000),
            Self::W7d => Some(3_600_000),
            Self::W30d => Some(6 * 3_600_000),
            Self::WAll => None,
            Self::PeakHour => Some(60_000),
        }
    }
}

impl Serialize for QuotaWindow {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.slot_key())
    }
}

impl<'de> Deserialize<'de> for QuotaWindow {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(Some(&raw)).map_err(serde::de::Error::custom)
    }
}

/// Serde helper for `BTreeMap<QuotaWindow, V>` using `slot_key` (`w5m`, `w1h`, ...).
pub mod slot_windows_serde {
    use super::QuotaWindow;
    use serde::ser::SerializeMap;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S, V>(map: &BTreeMap<QuotaWindow, V>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        V: Serialize,
    {
        let mut ser = serializer.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            ser.serialize_entry(k.slot_key(), v)?;
        }
        ser.end()
    }

    pub fn deserialize<'de, D, V>(deserializer: D) -> Result<BTreeMap<QuotaWindow, V>, D::Error>
    where
        D: Deserializer<'de>,
        V: Deserialize<'de>,
    {
        let raw: BTreeMap<String, V> = BTreeMap::deserialize(deserializer)?;
        let mut out = BTreeMap::new();
        for (k, v) in raw {
            let win = QuotaWindow::parse(Some(&k)).map_err(serde::de::Error::custom)?;
            out.insert(win, v);
        }
        Ok(out)
    }
}
