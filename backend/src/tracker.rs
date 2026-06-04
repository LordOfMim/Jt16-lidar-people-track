use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::config::{TrackingAlgorithm, TrackingConfig};
use crate::geometry::{LidarPoint, Point2};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cluster {
    pub id: u64,
    pub centroid: Point2,
    pub point_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Track {
    pub id: u64,
    pub centroid: Point2,
    pub point_count: usize,
    pub last_seen_ms: u64,
    pub zone_history: VecDeque<ZoneVisit>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneVisit {
    pub zone_id: String,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrackingDiagnostics {
    pub frames: u64,
    pub foreground_points_last: usize,
    pub clusters_last: usize,
    pub tracks_last: usize,
    pub tracks_created_total: u64,
    pub tracks_matched_total: u64,
    pub tracks_expired_total: u64,
}

#[derive(Debug)]
pub struct Tracker {
    cfg: TrackingConfig,
    next_track_id: u64,
    tracks: HashMap<u64, Track>,
    diagnostics: TrackingDiagnostics,
}

impl Tracker {
    pub fn new(cfg: TrackingConfig) -> Self {
        Self {
            cfg,
            next_track_id: 1,
            tracks: HashMap::new(),
            diagnostics: TrackingDiagnostics::default(),
        }
    }

    pub fn update(&mut self, points: &[LidarPoint], now_ms: u64) -> Vec<Track> {
        let clusters = match self.cfg.algorithm {
            TrackingAlgorithm::EuclideanCluster => euclidean_clusters(points, &self.cfg),
            TrackingAlgorithm::GridOccupancy => grid_occupancy_clusters(points, &self.cfg),
        };
        let cluster_count = clusters.len();
        let mut assigned_tracks = HashSet::new();
        let mut matched_count = 0_u64;
        let mut created_count = 0_u64;

        for cluster in clusters {
            if let Some(track_id) = self.best_track_for(&cluster, &assigned_tracks) {
                let track = self.tracks.get_mut(&track_id).expect("track exists");
                track.centroid = cluster.centroid;
                track.point_count = cluster.point_count;
                track.last_seen_ms = now_ms;
                assigned_tracks.insert(track_id);
                matched_count += 1;
            } else {
                let id = self.next_track_id;
                self.next_track_id += 1;
                self.tracks.insert(
                    id,
                    Track {
                        id,
                        centroid: cluster.centroid,
                        point_count: cluster.point_count,
                        last_seen_ms: now_ms,
                        zone_history: VecDeque::new(),
                    },
                );
                assigned_tracks.insert(id);
                created_count += 1;
            }
        }

        let timeout = self.cfg.track_timeout_ms;
        let mut expired_count = 0_u64;
        self.tracks.retain(|_, track| {
            let keep = now_ms.saturating_sub(track.last_seen_ms) <= timeout;
            if !keep {
                expired_count += 1;
            }
            keep
        });

        self.diagnostics.frames += 1;
        self.diagnostics.foreground_points_last = points.len();
        self.diagnostics.clusters_last = cluster_count;
        self.diagnostics.tracks_last = self.tracks.len();
        self.diagnostics.tracks_created_total += created_count;
        self.diagnostics.tracks_matched_total += matched_count;
        self.diagnostics.tracks_expired_total += expired_count;

        self.tracks.values().cloned().collect()
    }

    pub fn diagnostics(&self) -> TrackingDiagnostics {
        self.diagnostics.clone()
    }

    fn best_track_for(&self, cluster: &Cluster, assigned_tracks: &HashSet<u64>) -> Option<u64> {
        let max_d2 = self.cfg.max_association_distance_m * self.cfg.max_association_distance_m;
        self.tracks
            .values()
            .filter(|track| !assigned_tracks.contains(&track.id))
            .filter_map(|track| {
                let d2 = track.centroid.distance2(cluster.centroid);
                (d2 <= max_d2).then_some((track.id, d2))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
    }
}

pub fn euclidean_clusters(points: &[LidarPoint], cfg: &TrackingConfig) -> Vec<Cluster> {
    let radius2 = cfg.cluster_radius_m * cfg.cluster_radius_m;
    let grid = SpatialGrid::build(points, cfg.cluster_radius_m);
    let mut visited = vec![false; points.len()];
    let mut clusters = Vec::new();

    for seed_idx in 0..points.len() {
        if visited[seed_idx] {
            continue;
        }

        let mut queue = VecDeque::from([seed_idx]);
        let mut members = Vec::new();
        visited[seed_idx] = true;

        while let Some(idx) = queue.pop_front() {
            members.push(idx);
            let p = Point2::from(points[idx]);

            for candidate_idx in grid.neighbor_indices(p) {
                if visited[candidate_idx] {
                    continue;
                }
                let candidate = Point2::from(points[candidate_idx]);
                if p.distance2(candidate) <= radius2 {
                    visited[candidate_idx] = true;
                    queue.push_back(candidate_idx);
                }
            }
        }

        if members.len() < cfg.min_points || members.len() > cfg.max_points {
            continue;
        }

        let mut sx = 0.0;
        let mut sy = 0.0;
        for idx in &members {
            sx += points[*idx].x;
            sy += points[*idx].y;
        }

        clusters.push(Cluster {
            id: clusters.len() as u64 + 1,
            centroid: Point2 {
                x: sx / members.len() as f32,
                y: sy / members.len() as f32,
            },
            point_count: members.len(),
        });
    }

    clusters
}

pub fn grid_occupancy_clusters(points: &[LidarPoint], cfg: &TrackingConfig) -> Vec<Cluster> {
    let grid = OccupancyGrid::build(points, cfg.grid_cell_size_m);
    let mut visited = HashSet::new();
    let mut clusters = Vec::new();

    for cell in grid.cells.keys().copied() {
        if visited.contains(&cell) {
            continue;
        }

        let mut queue = VecDeque::from([cell]);
        let mut member_cells = Vec::new();
        visited.insert(cell);

        while let Some(current) = queue.pop_front() {
            member_cells.push(current);
            for neighbor in neighboring_cells(current) {
                if visited.contains(&neighbor) || !grid.cells.contains_key(&neighbor) {
                    continue;
                }
                visited.insert(neighbor);
                queue.push_back(neighbor);
            }
        }

        let mut sx = 0.0;
        let mut sy = 0.0;
        let mut point_count = 0;

        for member_cell in member_cells {
            if let Some(summary) = grid.cells.get(&member_cell) {
                sx += summary.sum_x;
                sy += summary.sum_y;
                point_count += summary.point_count;
            }
        }

        if point_count < cfg.min_points || point_count > cfg.max_points {
            continue;
        }

        clusters.push(Cluster {
            id: clusters.len() as u64 + 1,
            centroid: Point2 {
                x: sx / point_count as f32,
                y: sy / point_count as f32,
            },
            point_count,
        });
    }

    clusters
}

#[derive(Debug)]
struct SpatialGrid {
    cell_size_m: f32,
    cells: HashMap<(i32, i32), Vec<usize>>,
}

impl SpatialGrid {
    fn build(points: &[LidarPoint], cell_size_m: f32) -> Self {
        let mut cells: HashMap<(i32, i32), Vec<usize>> = HashMap::new();

        for (idx, point) in points.iter().enumerate() {
            cells.entry(cell_for(point.x, point.y, cell_size_m)).or_default().push(idx);
        }

        Self { cell_size_m, cells }
    }

    fn neighbor_indices(&self, point: Point2) -> impl Iterator<Item = usize> + '_ {
        let (ix, iy) = cell_for(point.x, point.y, self.cell_size_m);
        (-1..=1).flat_map(move |dx| {
            (-1..=1).flat_map(move |dy| {
                self.cells
                    .get(&(ix + dx, iy + dy))
                    .into_iter()
                    .flat_map(|indices| indices.iter().copied())
            })
        })
    }
}

fn cell_for(x: f32, y: f32, cell_size_m: f32) -> (i32, i32) {
    ((x / cell_size_m).floor() as i32, (y / cell_size_m).floor() as i32)
}

#[derive(Debug)]
struct OccupancyGrid {
    cells: HashMap<(i32, i32), OccupancyCell>,
}

#[derive(Debug, Default)]
struct OccupancyCell {
    sum_x: f32,
    sum_y: f32,
    point_count: usize,
}

impl OccupancyGrid {
    fn build(points: &[LidarPoint], cell_size_m: f32) -> Self {
        let mut cells: HashMap<(i32, i32), OccupancyCell> = HashMap::new();

        for point in points {
            let cell = cells.entry(cell_for(point.x, point.y, cell_size_m)).or_default();
            cell.sum_x += point.x;
            cell.sum_y += point.y;
            cell.point_count += 1;
        }

        Self { cells }
    }
}

fn neighboring_cells((ix, iy): (i32, i32)) -> impl Iterator<Item = (i32, i32)> {
    (-1..=1).flat_map(move |dx| (-1..=1).map(move |dy| (ix + dx, iy + dy)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TrackingAlgorithm;

    fn cfg() -> TrackingConfig {
        TrackingConfig {
            algorithm: TrackingAlgorithm::EuclideanCluster,
            cluster_radius_m: 0.5,
            grid_cell_size_m: 0.5,
            min_points: 2,
            max_points: 50,
            max_association_distance_m: 0.8,
            track_timeout_ms: 500,
            sequence_timeout_ms: 3000,
            counter_debounce_ms: 1000,
        }
    }

    fn point(x: f32, y: f32) -> LidarPoint {
        LidarPoint {
            x,
            y,
            z: 1.0,
            distance_m: 1.0,
            reflectivity: 10,
            channel: 1,
        }
    }

    #[test]
    fn clusters_nearby_points() {
        let clusters = euclidean_clusters(&[point(0.0, 0.0), point(0.1, 0.0), point(4.0, 4.0)], &cfg());
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].point_count, 2);
    }

    #[test]
    fn clusters_points_across_neighboring_grid_cells() {
        let clusters = euclidean_clusters(
            &[
                point(0.49, 0.0),
                point(0.51, 0.0),
                point(0.52, 0.05),
                point(5.0, 5.0),
            ],
            &cfg(),
        );
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].point_count, 3);
    }

    #[test]
    fn grid_occupancy_clusters_connected_cells() {
        let mut cfg = cfg();
        cfg.algorithm = TrackingAlgorithm::GridOccupancy;
        cfg.grid_cell_size_m = 0.5;

        let clusters = grid_occupancy_clusters(
            &[
                point(0.1, 0.1),
                point(0.2, 0.1),
                point(0.55, 0.1),
                point(5.0, 5.0),
            ],
            &cfg,
        );
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].point_count, 3);
    }

    #[test]
    fn diagnostics_count_created_matched_and_expired_tracks() {
        let mut tracker = Tracker::new(cfg());

        tracker.update(&[point(0.0, 0.0), point(0.1, 0.0)], 100);
        let diagnostics = tracker.diagnostics();
        assert_eq!(diagnostics.frames, 1);
        assert_eq!(diagnostics.clusters_last, 1);
        assert_eq!(diagnostics.tracks_created_total, 1);
        assert_eq!(diagnostics.tracks_matched_total, 0);
        assert_eq!(diagnostics.tracks_expired_total, 0);

        tracker.update(&[point(0.2, 0.0), point(0.25, 0.0)], 200);
        let diagnostics = tracker.diagnostics();
        assert_eq!(diagnostics.tracks_created_total, 1);
        assert_eq!(diagnostics.tracks_matched_total, 1);
        assert_eq!(diagnostics.tracks_expired_total, 0);

        tracker.update(&[], 800);
        let diagnostics = tracker.diagnostics();
        assert_eq!(diagnostics.foreground_points_last, 0);
        assert_eq!(diagnostics.clusters_last, 0);
        assert_eq!(diagnostics.tracks_last, 0);
        assert_eq!(diagnostics.tracks_expired_total, 1);
    }
}
