use crate::geometry::LidarPoint;

pub const POINT_PACKET_LEN: usize = 80;
pub const POINT_PREHEADER: [u8; 6] = [0xEE, 0xFF, 0x01, 0x08, 0x00, 0x00];

const CHANNELS: [(u8, f32, f32); 16] = [
    (1, 3.20, -0.15),
    (2, 3.20, 2.63),
    (3, 3.20, 5.35),
    (4, 3.22, 8.02),
    (5, 3.25, 10.64),
    (6, 3.30, 13.27),
    (7, 3.36, 15.91),
    (8, 3.43, 18.59),
    (9, -2.60, 21.32),
    (10, -2.63, 24.01),
    (11, -2.67, 26.67),
    (12, -2.70, 29.30),
    (13, -2.76, 31.92),
    (14, -2.82, 34.58),
    (15, -2.91, 37.30),
    (16, -3.03, 40.08),
];

pub fn parse_point_packet(packet: &[u8], min_distance_m: f32) -> Vec<LidarPoint> {
    if packet.len() != POINT_PACKET_LEN || packet[..6] != POINT_PREHEADER {
        return Vec::new();
    }

    let azimuth_raw = u16::from_le_bytes([packet[16], packet[17]]);
    let base_azimuth_deg = azimuth_raw as f32 * 0.01;
    let mut points = Vec::with_capacity(16);
    let mut offset = 18;

    for (channel, horiz_offset_deg, vertical_deg) in CHANNELS {
        let dist_raw = u16::from_le_bytes([packet[offset], packet[offset + 1]]);
        let reflectivity = packet[offset + 2];
        offset += 3;

        if dist_raw == 0 {
            continue;
        }

        let distance_m = dist_raw as f32 * 0.004;
        if distance_m < min_distance_m {
            continue;
        }

        let azimuth_deg = (base_azimuth_deg + horiz_offset_deg).rem_euclid(360.0);
        let (x, y, z) = spherical_to_xyz(distance_m, azimuth_deg, vertical_deg);

        points.push(LidarPoint {
            x,
            y,
            z,
            distance_m,
            reflectivity,
            channel,
        });
    }

    points
}

pub fn scan_raw_point_packets(buf: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    let mut cursor = 0;

    // Consume via a cursor and drain once at the end: draining per packet
    // memmoves the rest of the buffer thousands of times per second.
    loop {
        match find_preheader(&buf[cursor..]) {
            Some(rel_idx) => {
                let idx = cursor + rel_idx;
                if buf.len() - idx < POINT_PACKET_LEN {
                    // Partial packet: keep it for the next read.
                    cursor = idx;
                    break;
                }
                packets.push(buf[idx..idx + POINT_PACKET_LEN].to_vec());
                cursor = idx + POINT_PACKET_LEN;
            }
            None => {
                // Keep only a tail that could still hold a split preheader.
                cursor = cursor.max(buf.len().saturating_sub(POINT_PREHEADER.len() - 1));
                break;
            }
        }
    }

    if cursor > 0 {
        buf.drain(..cursor);
    }
    packets
}

fn find_preheader(buf: &[u8]) -> Option<usize> {
    buf.windows(POINT_PREHEADER.len())
        .position(|window| window == POINT_PREHEADER)
}

fn spherical_to_xyz(distance_m: f32, azimuth_deg: f32, vertical_deg: f32) -> (f32, f32, f32) {
    let az = azimuth_deg.to_radians();
    let el = vertical_deg.to_radians();
    let horizontal = distance_m * el.cos();
    let x = horizontal * az.sin();
    let y = horizontal * az.cos();
    let z = distance_m * el.sin();
    (x, y, z)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_packet() {
        assert!(parse_point_packet(&[0; POINT_PACKET_LEN], 0.2).is_empty());
    }

    fn raw_packet() -> Vec<u8> {
        let mut packet = vec![0_u8; POINT_PACKET_LEN];
        packet[..6].copy_from_slice(&POINT_PREHEADER);
        packet
    }

    #[test]
    fn scan_extracts_packets_and_discards_garbage() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        buf.extend_from_slice(&raw_packet());
        buf.extend_from_slice(&[0x11, 0x22]);
        buf.extend_from_slice(&raw_packet());

        let packets = scan_raw_point_packets(&mut buf);

        assert_eq!(packets.len(), 2);
        assert!(packets.iter().all(|packet| packet.len() == POINT_PACKET_LEN));
        assert!(buf.len() < POINT_PREHEADER.len());
    }

    #[test]
    fn scan_keeps_partial_packet_across_reads() {
        let full = raw_packet();
        let mut buf = full[..40].to_vec();

        assert!(scan_raw_point_packets(&mut buf).is_empty());
        assert_eq!(buf.len(), 40);

        buf.extend_from_slice(&full[40..]);
        let packets = scan_raw_point_packets(&mut buf);

        assert_eq!(packets.len(), 1);
        assert!(buf.is_empty());
    }

    #[test]
    fn scan_keeps_split_preheader_tail() {
        let mut buf = vec![0_u8; 100];
        buf.extend_from_slice(&POINT_PREHEADER[..4]);

        assert!(scan_raw_point_packets(&mut buf).is_empty());
        assert!(buf.len() < POINT_PREHEADER.len());
        assert!(buf.ends_with(&POINT_PREHEADER[..4]));

        buf.extend_from_slice(&raw_packet()[4..]);
        let packets = scan_raw_point_packets(&mut buf);

        assert_eq!(packets.len(), 1);
        assert!(buf.is_empty());
    }
}
