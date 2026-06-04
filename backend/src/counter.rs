use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::config::{CounterConfig, ZoneConfig};
use crate::geometry::{point_in_polygon, Point2};
use crate::tracker::{Track, ZoneVisit};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CountEvent {
    pub track_id: u64,
    pub counter_id: String,
    pub delta: i32,
    pub count_after: i32,
    pub at_ms: u64,
    #[serde(default = "default_event_source")]
    pub source: String,
}

#[derive(Debug)]
pub struct CounterEngine {
    zones: Vec<ZoneConfig>,
    counters: Vec<CounterConfig>,
    count: i32,
    sequence_timeout_ms: u64,
    counter_debounce_ms: u64,
    last_events: Vec<(u64, String, u64)>,
    zone_histories: HashMap<u64, VecDeque<ZoneVisit>>,
}

impl CounterEngine {
    pub fn new(
        zones: Vec<ZoneConfig>,
        counters: Vec<CounterConfig>,
        initial_count: i32,
        sequence_timeout_ms: u64,
        counter_debounce_ms: u64,
    ) -> Self {
        Self {
            zones,
            counters,
            count: initial_count,
            sequence_timeout_ms,
            counter_debounce_ms,
            last_events: Vec::new(),
            zone_histories: HashMap::new(),
        }
    }

    pub fn count(&self) -> i32 {
        self.count
    }

    pub fn set_count(&mut self, count: i32) {
        self.count = count.max(0);
    }

    pub fn update_tracks(&mut self, tracks: &mut [Track], now_ms: u64) -> Vec<CountEvent> {
        let mut events = Vec::new();
        let mut active_track_ids = HashSet::new();

        for track in tracks {
            active_track_ids.insert(track.id);
            let zone_id = self.zone_for(track.centroid);

            let history_snapshot = {
                let history = self.zone_histories.entry(track.id).or_default();

                if let Some(zone_id) = zone_id {
                    let already_current = history.back().map(|visit| visit.zone_id == zone_id).unwrap_or(false);
                    if !already_current {
                        history.push_back(ZoneVisit { zone_id, at_ms: now_ms });
                    }
                }

                while history
                    .front()
                    .map(|visit| now_ms.saturating_sub(visit.at_ms) > self.sequence_timeout_ms)
                    .unwrap_or(false)
                {
                    history.pop_front();
                }

                history.clone()
            };

            for counter in self.counters.clone() {
                if Self::matches_sequence(&history_snapshot, &counter) && !self.debounced(track.id, &counter.id, now_ms) {
                    self.count = self.count.saturating_add(counter.delta).max(0);
                    self.last_events.push((track.id, counter.id.clone(), now_ms));
                    events.push(CountEvent {
                        track_id: track.id,
                        counter_id: counter.id.clone(),
                        delta: counter.delta,
                        count_after: self.count,
                        at_ms: now_ms,
                        source: default_event_source(),
                    });
                    if let Some(history) = self.zone_histories.get_mut(&track.id) {
                        history.clear();
                    }
                }
            }

            track.zone_history = self
                .zone_histories
                .get(&track.id)
                .cloned()
                .unwrap_or_default();
        }

        self.last_events
            .retain(|(_, _, at_ms)| now_ms.saturating_sub(*at_ms) <= self.counter_debounce_ms);
        self.zone_histories.retain(|track_id, _| active_track_ids.contains(track_id));

        events
    }

    fn zone_for(&self, point: Point2) -> Option<String> {
        self.zones
            .iter()
            .find(|zone| point_in_polygon(point, &zone.polygon))
            .map(|zone| zone.id.clone())
    }

    fn matches_sequence(history: &VecDeque<ZoneVisit>, counter: &CounterConfig) -> bool {
        if history.len() < counter.sequence.len() {
            return false;
        }

        let recent: Vec<&str> = history
            .iter()
            .rev()
            .take(counter.sequence.len())
            .map(|visit| visit.zone_id.as_str())
            .collect();

        counter
            .sequence
            .iter()
            .rev()
            .zip(recent)
            .all(|(expected, actual)| expected == actual)
    }

    fn debounced(&self, track_id: u64, counter_id: &str, now_ms: u64) -> bool {
        self.last_events.iter().any(|(last_track, last_counter, at_ms)| {
            *last_track == track_id
                && last_counter == counter_id
                && now_ms.saturating_sub(*at_ms) <= self.counter_debounce_ms
        })
    }
}

fn default_event_source() -> String {
    "counter".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(id: &str, x_min: f32, x_max: f32) -> ZoneConfig {
        ZoneConfig {
            id: id.to_string(),
            name: id.to_string(),
            polygon: vec![
                Point2 { x: x_min, y: -1.0 },
                Point2 { x: x_max, y: -1.0 },
                Point2 { x: x_max, y: 1.0 },
                Point2 { x: x_min, y: 1.0 },
            ],
        }
    }

    fn track_at(id: u64, x: f32) -> Track {
        Track {
            id,
            centroid: Point2 { x, y: 0.0 },
            point_count: 10,
            last_seen_ms: 100,
            zone_history: VecDeque::new(),
        }
    }

    fn counter(id: &str, sequence: &[&str], delta: i32) -> CounterConfig {
        CounterConfig {
            id: id.to_string(),
            name: id.to_string(),
            sequence: sequence.iter().map(|zone_id| zone_id.to_string()).collect(),
            delta,
        }
    }

    #[test]
    fn ordered_sequence_changes_count_once() {
        let mut engine = CounterEngine::new(
            vec![zone("B", -3.0, -2.0), zone("C", -1.0, 1.0), zone("D", 2.0, 3.0)],
            vec![counter("in", &["B", "C", "D"], 1)],
            0,
            3000,
            1000,
        );

        let mut tracks = vec![track_at(1, -2.5)];
        assert!(engine.update_tracks(&mut tracks, 100).is_empty());
        assert_eq!(tracks[0].zone_history.len(), 1);

        let mut tracks = vec![track_at(1, 0.0)];
        assert!(engine.update_tracks(&mut tracks, 200).is_empty());
        assert_eq!(tracks[0].zone_history.len(), 2);

        let mut tracks = vec![track_at(1, 2.5)];
        let events = engine.update_tracks(&mut tracks, 300);
        assert_eq!(events.len(), 1);
        assert_eq!(engine.count(), 1);

        let events = engine.update_tracks(&mut tracks, 400);
        assert!(events.is_empty());
        assert_eq!(engine.count(), 1);
    }

    #[test]
    fn reverse_sequence_decrements_count() {
        let mut engine = CounterEngine::new(
            vec![zone("A", -4.0, -3.0), zone("B", -2.0, -1.0), zone("C", 0.0, 1.0)],
            vec![counter("out", &["C", "B", "A"], -1)],
            5,
            3000,
            1000,
        );

        assert!(engine.update_tracks(&mut [track_at(7, 0.5)], 100).is_empty());
        assert!(engine.update_tracks(&mut [track_at(7, -1.5)], 200).is_empty());
        let events = engine.update_tracks(&mut [track_at(7, -3.5)], 300);

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].delta, -1);
        assert_eq!(engine.count(), 4);
    }

    #[test]
    fn exit_sequence_does_not_make_count_negative() {
        let mut engine = CounterEngine::new(
            vec![zone("A", -4.0, -3.0), zone("B", -2.0, -1.0), zone("C", 0.0, 1.0)],
            vec![counter("out", &["C", "B", "A"], -1)],
            0,
            3000,
            1000,
        );

        assert!(engine.update_tracks(&mut [track_at(7, 0.5)], 100).is_empty());
        assert!(engine.update_tracks(&mut [track_at(7, -1.5)], 200).is_empty());
        let events = engine.update_tracks(&mut [track_at(7, -3.5)], 300);

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].delta, -1);
        assert_eq!(events[0].count_after, 0);
        assert_eq!(engine.count(), 0);
    }

    #[test]
    fn manual_count_cannot_be_negative() {
        let mut engine = CounterEngine::new(Vec::new(), Vec::new(), 3, 3000, 1000);

        engine.set_count(-9);

        assert_eq!(engine.count(), 0);
    }

    #[test]
    fn partial_sequence_does_not_count() {
        let mut engine = CounterEngine::new(
            vec![zone("B", -3.0, -2.0), zone("C", -1.0, 1.0), zone("D", 2.0, 3.0)],
            vec![counter("in", &["B", "C", "D"], 1)],
            0,
            3000,
            1000,
        );

        assert!(engine.update_tracks(&mut [track_at(1, -2.5)], 100).is_empty());
        assert!(engine.update_tracks(&mut [track_at(1, 0.0)], 200).is_empty());

        assert_eq!(engine.count(), 0);
    }

    #[test]
    fn stale_sequence_expires_before_counting() {
        let mut engine = CounterEngine::new(
            vec![zone("B", -3.0, -2.0), zone("C", -1.0, 1.0), zone("D", 2.0, 3.0)],
            vec![counter("in", &["B", "C", "D"], 1)],
            0,
            150,
            1000,
        );

        assert!(engine.update_tracks(&mut [track_at(1, -2.5)], 100).is_empty());
        assert!(engine.update_tracks(&mut [track_at(1, 0.0)], 200).is_empty());
        assert!(engine.update_tracks(&mut [track_at(1, 2.5)], 500).is_empty());

        assert_eq!(engine.count(), 0);
    }

    #[test]
    fn lingering_in_same_zone_does_not_duplicate_history() {
        let mut engine = CounterEngine::new(
            vec![zone("B", -3.0, -2.0), zone("C", -1.0, 1.0), zone("D", 2.0, 3.0)],
            vec![counter("in", &["B", "C", "D"], 1)],
            0,
            3000,
            1000,
        );

        let mut tracks = vec![track_at(1, -2.5)];
        assert!(engine.update_tracks(&mut tracks, 100).is_empty());
        let mut tracks = vec![track_at(1, -2.4)];
        assert!(engine.update_tracks(&mut tracks, 200).is_empty());

        assert_eq!(tracks[0].zone_history.len(), 1);
        assert_eq!(tracks[0].zone_history[0].zone_id, "B");
    }
}
