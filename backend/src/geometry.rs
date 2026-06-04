use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Point2 {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct LidarPoint {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub distance_m: f32,
    pub reflectivity: u8,
    pub channel: u8,
}

impl Point2 {
    pub fn distance2(self, other: Point2) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        dx * dx + dy * dy
    }
}

impl From<LidarPoint> for Point2 {
    fn from(value: LidarPoint) -> Self {
        Self { x: value.x, y: value.y }
    }
}

pub fn point_in_polygon(point: Point2, polygon: &[Point2]) -> bool {
    if polygon.len() < 3 {
        return false;
    }

    let mut inside = false;
    let mut j = polygon.len() - 1;

    for i in 0..polygon.len() {
        let pi = polygon[i];
        let pj = polygon[j];

        let dy = pj.y - pi.y;
        if dy.abs() < f32::EPSILON {
            j = i;
            continue;
        }

        let intersects = ((pi.y > point.y) != (pj.y > point.y))
            && (point.x < (pj.x - pi.x) * (point.y - pi.y) / dy + pi.x);

        if intersects {
            inside = !inside;
        }
        j = i;
    }

    inside
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_point_inside_polygon() {
        let square = vec![
            Point2 { x: -1.0, y: -1.0 },
            Point2 { x: 1.0, y: -1.0 },
            Point2 { x: 1.0, y: 1.0 },
            Point2 { x: -1.0, y: 1.0 },
        ];

        assert!(point_in_polygon(Point2 { x: 0.0, y: 0.0 }, &square));
        assert!(!point_in_polygon(Point2 { x: 2.0, y: 0.0 }, &square));
    }
}
