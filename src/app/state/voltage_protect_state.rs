use serde::{Deserialize, Serialize};

use super::status_snapshot_state::DcVoltageSnapshot;

/// Upper bound accepted by the Voltage Protect limit editors.
pub(crate) const VOLTAGE_PROTECT_LIMIT_MAX: f64 = 10_000.0;

/// Host-side Start interlock on the measured DC voltages. While enabled, the
/// user system Start command is available only when every DC channel reads
/// inside `[min_voltage, max_voltage]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct VoltageProtectConfig {
    pub enabled: bool,
    pub min_voltage: f64,
    pub max_voltage: f64,
}

impl Default for VoltageProtectConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            min_voltage: 10.0,
            max_voltage: 60.0,
        }
    }
}

impl VoltageProtectConfig {
    pub fn range_error(&self) -> Option<&'static str> {
        if !self.min_voltage.is_finite() || !self.max_voltage.is_finite() {
            Some("Voltage limits must be finite numbers")
        } else if self.min_voltage >= self.max_voltage {
            Some("Min voltage must be lower than max voltage")
        } else {
            None
        }
    }

    /// Inclusive range check; non-finite readings are never in range.
    pub fn contains(&self, voltage: f64) -> bool {
        voltage.is_finite() && (self.min_voltage..=self.max_voltage).contains(&voltage)
    }

    /// Reason the user system Start must stay disabled, or `None` when the
    /// interlock is off or every DC channel reads inside the range.
    pub fn start_block_reason(&self, snapshot: DcVoltageSnapshot) -> Option<String> {
        if !self.enabled {
            return None;
        }
        if let Some(error) = self.range_error() {
            return Some(format!("Voltage Protect: {error}"));
        }
        for (label, voltage) in snapshot.channels() {
            // 读不到电压时同样禁止 Start,保护以安全侧为准。
            let Some(voltage) = voltage.filter(|voltage| voltage.is_finite()) else {
                return Some(format!("Start requires a {label} voltage reading"));
            };
            if !self.contains(voltage) {
                return Some(format!(
                    "Start blocked: {label} {voltage:.2} V is outside {:.1}–{:.1} V",
                    self.min_voltage, self.max_voltage
                ));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enabled(min_voltage: f64, max_voltage: f64) -> VoltageProtectConfig {
        VoltageProtectConfig {
            enabled: true,
            min_voltage,
            max_voltage,
        }
    }

    fn snapshot(dc1: Option<f64>, dc2: Option<f64>) -> DcVoltageSnapshot {
        DcVoltageSnapshot { dc1, dc2 }
    }

    #[test]
    fn disabled_protect_never_blocks_start() {
        let config = VoltageProtectConfig::default();

        assert!(!config.enabled);
        assert_eq!(config.start_block_reason(snapshot(None, None)), None);
        assert_eq!(
            config.start_block_reason(snapshot(Some(0.0), Some(1000.0))),
            None
        );
    }

    #[test]
    fn start_is_allowed_only_inside_the_inclusive_range() {
        let config = enabled(20.0, 60.0);

        assert_eq!(
            config.start_block_reason(snapshot(Some(48.0), Some(48.0))),
            None
        );
        assert_eq!(
            config.start_block_reason(snapshot(Some(20.0), Some(60.0))),
            None
        );

        let below = config
            .start_block_reason(snapshot(Some(48.0), Some(19.5)))
            .unwrap();
        assert!(below.contains("DC 2"));

        let above = config
            .start_block_reason(snapshot(Some(60.5), Some(48.0)))
            .unwrap();
        assert!(above.contains("DC 1"));
    }

    #[test]
    fn missing_or_non_finite_reading_blocks_start() {
        let config = enabled(20.0, 60.0);

        assert!(
            config
                .start_block_reason(snapshot(Some(48.0), None))
                .unwrap()
                .contains("DC 2")
        );
        assert!(
            config
                .start_block_reason(snapshot(Some(f64::NAN), Some(48.0)))
                .unwrap()
                .contains("DC 1")
        );
    }

    #[test]
    fn invalid_range_blocks_start() {
        assert!(enabled(60.0, 20.0).range_error().is_some());
        assert!(enabled(40.0, 40.0).range_error().is_some());
        assert!(enabled(f64::NAN, 40.0).range_error().is_some());
        assert!(
            enabled(60.0, 20.0)
                .start_block_reason(snapshot(Some(40.0), Some(40.0)))
                .is_some()
        );
    }
}
