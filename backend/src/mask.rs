use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::geometry::LidarPoint;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MaskCell {
    pub ix: i32,
    pub iy: i32,
}

#[derive(Debug, Clone)]
pub struct BackgroundMask {
    enabled: bool,
    cell_size_m: f32,
    tolerance_cells: i32,
    cells: HashSet<MaskCell>,
}

impl BackgroundMask {
    pub fn new(enabled: bool, cell_size_m: f32, tolerance_m: f32, cells: Vec<MaskCell>) -> Self {
        let tolerance_cells = (tolerance_m / cell_size_m).ceil().max(0.0) as i32;
        Self {
            enabled,
            cell_size_m,
            tolerance_cells,
            cells: cells.into_iter().collect(),
        }
    }

    pub fn capture(points: &[LidarPoint], cell_size_m: f32) -> Vec<MaskCell> {
        let mut cells = HashSet::new();
        for point in points {
            cells.insert(cell_for(point.x, point.y, cell_size_m));
        }
        cells.into_iter().collect()
    }

    pub fn filter<'a>(&self, points: impl IntoIterator<Item = &'a LidarPoint>) -> Vec<LidarPoint> {
        if !self.enabled {
            return points.into_iter().copied().collect();
        }

        points
            .into_iter()
            .copied()
            .filter(|point| !self.contains(point.x, point.y))
            .collect()
    }

    fn contains(&self, x: f32, y: f32) -> bool {
        let center = cell_for(x, y, self.cell_size_m);
        for dx in -self.tolerance_cells..=self.tolerance_cells {
            for dy in -self.tolerance_cells..=self.tolerance_cells {
                if self.cells.contains(&MaskCell {
                    ix: center.ix + dx,
                    iy: center.iy + dy,
                }) {
                    return true;
                }
            }
        }
        false
    }
}

fn cell_for(x: f32, y: f32, cell_size_m: f32) -> MaskCell {
    MaskCell {
        ix: (x / cell_size_m).floor() as i32,
        iy: (y / cell_size_m).floor() as i32,
    }
}
