use std::fs;
use std::path::Path;

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};

use crate::geometry::{LidarPoint, Point2};
use crate::mask::MaskCell;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub version: u32,
    pub source: SourceConfig,
    pub web: WebConfig,
    pub sensor: SensorConfig,
    pub mask: MaskConfig,
    pub tracking: TrackingConfig,
    #[serde(default)]
    pub calibration: CalibrationConfig,
    pub zones: Vec<ZoneConfig>,
    pub counters: Vec<CounterConfig>,
    #[serde(default)]
    pub reporting: ReportingConfig,
}

/// Periodic upload of entry/exit deltas to the central server, plus the
/// timezone used for the local-midnight daily reset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportingConfig {
    pub enabled: bool,
    pub url: String,
    pub api_key: String,
    pub device_id: String,
    pub interval_minutes: u64,
    pub timezone: String,
}

impl Default for ReportingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            api_key: String::new(),
            device_id: String::new(),
            interval_minutes: 30,
            timezone: "Europe/Berlin".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Serial,
    Replay,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceConfig {
    pub kind: SourceKind,
    pub path: Option<String>,
    pub speed: f64,
    pub loop_replay: bool,
    pub serial_port: String,
    pub baud: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebConfig {
    pub host: String,
    pub port: u16,
    pub static_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SensorConfig {
    pub min_distance_m: f32,
    pub max_distance_m: f32,
    pub min_z_m: f32,
    pub max_z_m: f32,
    pub frame_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaskConfig {
    pub enabled: bool,
    pub cell_size_m: f32,
    pub tolerance_m: f32,
    pub cells: Vec<MaskCell>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackingAlgorithm {
    EuclideanCluster,
    GridOccupancy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackingConfig {
    pub algorithm: TrackingAlgorithm,
    pub cluster_radius_m: f32,
    pub grid_cell_size_m: f32,
    pub min_points: usize,
    pub max_points: usize,
    pub max_association_distance_m: f32,
    pub track_timeout_ms: u64,
    pub sequence_timeout_ms: u64,
    pub counter_debounce_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CalibrationConfig {
    pub room_snapshot: Vec<LidarPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneConfig {
    pub id: String,
    pub name: String,
    pub polygon: Vec<Point2>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CounterConfig {
    pub id: String,
    pub name: String,
    pub sequence: Vec<String>,
    pub delta: i32,
}

impl AppConfig {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let raw = fs::read_to_string(path)?;
        let cfg: Self = serde_json::from_str(&raw)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        self.validate()?;
        let raw = serde_json::to_string_pretty(self)?;
        fs::write(path, raw).with_context(|| format!("writing {}", path.display()))
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if self.version != 1 {
            bail!("unsupported config version {}", self.version);
        }
        match self.source.kind {
            SourceKind::Replay => {
                let Some(path) = &self.source.path else {
                    bail!("source.path is required for replay mode");
                };
                if path.trim().is_empty() {
                    bail!("source.path must not be empty for replay mode");
                }
            }
            SourceKind::Serial => {
                if self.source.serial_port.trim().is_empty() {
                    bail!("source.serial_port must not be empty for serial mode");
                }
                if self.source.baud == 0 {
                    bail!("source.baud must be > 0");
                }
            }
        }
        if !self.source.speed.is_finite() || self.source.speed <= 0.0 {
            bail!("source.speed must be a finite value > 0");
        }
        if self.web.host.trim().is_empty() {
            bail!("web.host must not be empty");
        }
        if self.web.static_dir.trim().is_empty() {
            bail!("web.static_dir must not be empty");
        }
        if self.sensor.frame_ms == 0 {
            bail!("sensor.frame_ms must be > 0");
        }
        if !self.sensor.min_distance_m.is_finite()
            || !self.sensor.max_distance_m.is_finite()
            || !self.sensor.min_z_m.is_finite()
            || !self.sensor.max_z_m.is_finite()
        {
            bail!("sensor limits must be finite");
        }
        if self.sensor.min_distance_m < 0.0 {
            bail!("sensor.min_distance_m must be >= 0");
        }
        if self.sensor.min_distance_m >= self.sensor.max_distance_m {
            bail!("sensor min distance must be smaller than max distance");
        }
        if self.sensor.min_z_m >= self.sensor.max_z_m {
            bail!("sensor min z must be smaller than max z");
        }
        if self.mask.cell_size_m <= 0.0 {
            bail!("mask.cell_size_m must be > 0");
        }
        if !self.mask.cell_size_m.is_finite() || !self.mask.tolerance_m.is_finite() {
            bail!("mask distances must be finite");
        }
        if self.mask.tolerance_m < 0.0 {
            bail!("mask.tolerance_m must be >= 0");
        }
        if self.tracking.cluster_radius_m <= 0.0 {
            bail!("tracking.cluster_radius_m must be > 0");
        }
        if self.tracking.grid_cell_size_m <= 0.0 {
            bail!("tracking.grid_cell_size_m must be > 0");
        }
        if !self.tracking.cluster_radius_m.is_finite()
            || !self.tracking.grid_cell_size_m.is_finite()
            || !self.tracking.max_association_distance_m.is_finite()
        {
            bail!("tracking distances must be finite");
        }
        if self.tracking.max_association_distance_m <= 0.0 {
            bail!("tracking.max_association_distance_m must be > 0");
        }
        if self.tracking.min_points == 0 || self.tracking.min_points > self.tracking.max_points {
            bail!("tracking min/max points are invalid");
        }
        if self.tracking.track_timeout_ms == 0 {
            bail!("tracking.track_timeout_ms must be > 0");
        }
        if self.tracking.sequence_timeout_ms == 0 {
            bail!("tracking.sequence_timeout_ms must be > 0");
        }
        if self.calibration.room_snapshot.iter().any(|point| {
            !point.x.is_finite()
                || !point.y.is_finite()
                || !point.z.is_finite()
                || !point.distance_m.is_finite()
        }) {
            bail!("calibration room snapshot points must be finite");
        }
        let mut zone_ids = std::collections::HashSet::new();
        for zone in &self.zones {
            if zone.id.trim().is_empty() {
                bail!("zone id must not be empty");
            }
            if !zone_ids.insert(zone.id.as_str()) {
                bail!("duplicate zone id {}", zone.id);
            }
            if zone.polygon.len() < 3 {
                bail!("zone {} needs at least 3 polygon points", zone.id);
            }
            if zone
                .polygon
                .iter()
                .any(|point| !point.x.is_finite() || !point.y.is_finite())
            {
                bail!("zone {} polygon points must be finite", zone.id);
            }
            if polygon_area_abs(&zone.polygon) <= f32::EPSILON {
                bail!("zone {} polygon area must be > 0", zone.id);
            }
        }
        if self.reporting.timezone.trim().is_empty()
            || self.reporting.timezone.parse::<chrono_tz::Tz>().is_err()
        {
            bail!("reporting.timezone must be a valid IANA timezone (e.g. Europe/Berlin)");
        }
        if self.reporting.enabled {
            if self.reporting.url.trim().is_empty() {
                bail!("reporting.url must not be empty when reporting is enabled");
            }
            if self.reporting.api_key.trim().is_empty() {
                bail!("reporting.api_key must not be empty when reporting is enabled");
            }
            if self.reporting.device_id.trim().is_empty() {
                bail!("reporting.device_id must not be empty when reporting is enabled");
            }
            if self.reporting.interval_minutes == 0 {
                bail!("reporting.interval_minutes must be > 0 when reporting is enabled");
            }
        }
        let mut counter_ids = std::collections::HashSet::new();
        for counter in &self.counters {
            if counter.id.trim().is_empty() {
                bail!("counter id must not be empty");
            }
            if !counter_ids.insert(counter.id.as_str()) {
                bail!("duplicate counter id {}", counter.id);
            }
            if counter.sequence.len() < 2 {
                bail!("counter {} needs at least 2 zones in its sequence", counter.id);
            }
            if counter.delta == 0 {
                bail!("counter {} delta must not be zero", counter.id);
            }
            for zone_id in &counter.sequence {
                if !zone_ids.contains(zone_id.as_str()) {
                    bail!("counter {} references unknown zone {}", counter.id, zone_id);
                }
            }
        }
        Ok(())
    }
}

fn polygon_area_abs(points: &[Point2]) -> f32 {
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .map(|(a, b)| a.x * b.y - b.x * a.y)
        .sum::<f32>()
        .abs()
        * 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_config() -> AppConfig {
        AppConfig {
            version: 1,
            source: SourceConfig {
                kind: SourceKind::Replay,
                path: Some("recording.jt16.jsonl.gz".to_string()),
                speed: 1.0,
                loop_replay: false,
                serial_port: "/dev/ttyUSB0".to_string(),
                baud: 3_000_000,
            },
            web: WebConfig {
                host: "127.0.0.1".to_string(),
                port: 8080,
                static_dir: "frontend/dist".to_string(),
            },
            sensor: SensorConfig {
                min_distance_m: 0.2,
                max_distance_m: 25.0,
                min_z_m: -0.5,
                max_z_m: 2.5,
                frame_ms: 100,
            },
            mask: MaskConfig {
                enabled: false,
                cell_size_m: 0.1,
                tolerance_m: 0.18,
                cells: Vec::new(),
            },
            tracking: TrackingConfig {
                algorithm: TrackingAlgorithm::EuclideanCluster,
                cluster_radius_m: 0.45,
                grid_cell_size_m: 0.35,
                min_points: 8,
                max_points: 800,
                max_association_distance_m: 0.8,
                track_timeout_ms: 900,
                sequence_timeout_ms: 3500,
                counter_debounce_ms: 1500,
            },
            calibration: CalibrationConfig::default(),
            zones: vec![
                ZoneConfig {
                    id: "a".to_string(),
                    name: "A".to_string(),
                    polygon: vec![
                        Point2 { x: 0.0, y: 0.0 },
                        Point2 { x: 1.0, y: 0.0 },
                        Point2 { x: 1.0, y: 1.0 },
                    ],
                },
                ZoneConfig {
                    id: "b".to_string(),
                    name: "B".to_string(),
                    polygon: vec![
                        Point2 { x: 1.0, y: 0.0 },
                        Point2 { x: 2.0, y: 0.0 },
                        Point2 { x: 2.0, y: 1.0 },
                    ],
                },
            ],
            counters: vec![CounterConfig {
                id: "in".to_string(),
                name: "In".to_string(),
                sequence: vec!["a".to_string(), "b".to_string()],
                delta: 1,
            }],
            reporting: ReportingConfig::default(),
        }
    }

    #[test]
    fn accepts_valid_config() {
        valid_config().validate().expect("valid config");
    }

    #[test]
    fn rejects_counter_referencing_unknown_zone() {
        let mut cfg = valid_config();
        cfg.counters[0].sequence = vec!["a".to_string(), "missing".to_string()];
        let err = cfg.validate().expect_err("counter references missing zone");
        assert!(err.to_string().contains("unknown zone"));
    }

    #[test]
    fn rejects_replay_source_without_path() {
        let mut cfg = valid_config();
        cfg.source.path = Some("   ".to_string());
        let err = cfg.validate().expect_err("blank replay path rejected");
        assert!(err.to_string().contains("source.path"));
    }

    #[test]
    fn rejects_serial_source_without_port_or_baud() {
        let mut cfg = valid_config();
        cfg.source.kind = SourceKind::Serial;
        cfg.source.serial_port = String::new();
        let err = cfg.validate().expect_err("blank serial port rejected");
        assert!(err.to_string().contains("serial_port"));

        cfg.source.serial_port = "/dev/ttyUSB0".to_string();
        cfg.source.baud = 0;
        let err = cfg.validate().expect_err("zero baud rejected");
        assert!(err.to_string().contains("baud"));
    }

    #[test]
    fn rejects_invalid_sensor_ranges() {
        let mut cfg = valid_config();
        cfg.sensor.min_z_m = 2.0;
        cfg.sensor.max_z_m = 1.0;
        let err = cfg.validate().expect_err("inverted z rejected");
        assert!(err.to_string().contains("min z"));

        cfg = valid_config();
        cfg.sensor.min_distance_m = f32::NAN;
        let err = cfg.validate().expect_err("nan distance rejected");
        assert!(err.to_string().contains("finite"));
    }

    #[test]
    fn rejects_duplicate_or_degenerate_zones() {
        let mut cfg = valid_config();
        cfg.zones[1].id = "a".to_string();
        let err = cfg.validate().expect_err("duplicate zone rejected");
        assert!(err.to_string().contains("duplicate zone"));

        cfg = valid_config();
        cfg.zones[0].polygon = vec![
            Point2 { x: 0.0, y: 0.0 },
            Point2 { x: 1.0, y: 1.0 },
            Point2 { x: 2.0, y: 2.0 },
        ];
        let err = cfg.validate().expect_err("degenerate polygon rejected");
        assert!(err.to_string().contains("area"));
    }

    #[test]
    fn rejects_invalid_tracking_values() {
        let mut cfg = valid_config();
        cfg.tracking.max_association_distance_m = 0.0;
        let err = cfg.validate().expect_err("zero association rejected");
        assert!(err.to_string().contains("max_association_distance"));

        cfg = valid_config();
        cfg.tracking.sequence_timeout_ms = 0;
        let err = cfg.validate().expect_err("zero sequence timeout rejected");
        assert!(err.to_string().contains("sequence_timeout_ms"));
    }

    #[test]
    fn rejects_non_finite_calibration_snapshot_points() {
        let mut cfg = valid_config();
        cfg.calibration.room_snapshot.push(LidarPoint {
            x: f32::NAN,
            y: 0.0,
            z: 0.0,
            distance_m: 1.0,
            reflectivity: 0,
            channel: 0,
        });

        let err = cfg.validate().expect_err("nan snapshot rejected");

        assert!(err.to_string().contains("room snapshot"));
    }
}
