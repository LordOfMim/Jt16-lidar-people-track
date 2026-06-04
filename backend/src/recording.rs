use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Context;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct PacketRecord {
    pub t: f64,
    pub packet: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordingStatus {
    pub path: String,
    pub packets: u64,
}

#[derive(Debug, Deserialize)]
struct JsonlRow {
    #[serde(rename = "type")]
    row_type: String,
    t: Option<f64>,
    packet_hex: Option<String>,
}

pub struct PacketRecorder {
    path: PathBuf,
    started: Instant,
    packets: u64,
    writer: BufWriter<Box<dyn Write + Send>>,
}

impl PacketRecorder {
    pub fn create(path: PathBuf) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
        }

        let file = File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        let writer: Box<dyn Write + Send> = if path.extension().and_then(|ext| ext.to_str()) == Some("gz") {
            Box::new(GzEncoder::new(file, Compression::default()))
        } else {
            Box::new(file)
        };
        let mut recorder = Self {
            path,
            started: Instant::now(),
            packets: 0,
            writer: BufWriter::new(writer),
        };
        recorder.write_metadata()?;
        Ok(recorder)
    }

    pub fn write_packet(&mut self, packet: &[u8]) -> anyhow::Result<()> {
        let row = serde_json::json!({
            "type": "packet",
            "t": round6(self.started.elapsed().as_secs_f64()),
            "packet_hex": encode_hex(packet),
        });
        serde_json::to_writer(&mut self.writer, &row)?;
        self.writer.write_all(b"\n")?;
        self.packets += 1;
        Ok(())
    }

    pub fn status(&self) -> RecordingStatus {
        RecordingStatus {
            path: self.path.display().to_string(),
            packets: self.packets,
        }
    }

    pub fn finish(mut self) -> anyhow::Result<RecordingStatus> {
        self.writer.flush()?;
        Ok(self.status())
    }

    fn write_metadata(&mut self) -> anyhow::Result<()> {
        let metadata = serde_json::json!({
            "type": "metadata",
            "format": "jt16-jsonl-raw-packets-v1",
            "created_unix": unix_now_seconds(),
            "packet_len": crate::jt16::POINT_PACKET_LEN,
            "preheader_hex": encode_hex(&crate::jt16::POINT_PREHEADER),
        });
        serde_json::to_writer(&mut self.writer, &metadata)?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn from_writer_for_test(path: PathBuf, writer: Box<dyn Write + Send>) -> Self {
        Self {
            path,
            started: Instant::now(),
            packets: 0,
            writer: BufWriter::new(writer),
        }
    }
}

pub fn load_recording(path: &Path) -> anyhow::Result<Vec<PacketRecord>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let reader: Box<dyn BufRead> = if path.extension().and_then(|ext| ext.to_str()) == Some("gz") {
        Box::new(BufReader::new(GzDecoder::new(file)))
    } else {
        Box::new(BufReader::new(file))
    };

    let mut packets = Vec::new();
    for (line_no, line) in reader.lines().enumerate() {
        let line = line.with_context(|| format!("reading line {}", line_no + 1))?;
        if line.trim().is_empty() {
            continue;
        }
        let row: JsonlRow = serde_json::from_str(&line)
            .with_context(|| format!("parsing JSONL line {}", line_no + 1))?;
        if row.row_type != "packet" {
            continue;
        }
        let t = row.t.context("packet row missing t")?;
        let packet_hex = row.packet_hex.context("packet row missing packet_hex")?;
        let packet = decode_hex(&packet_hex)
            .with_context(|| format!("decoding packet hex line {}", line_no + 1))?;
        packets.push(PacketRecord { t, packet });
    }
    Ok(packets)
}

fn decode_hex(raw: &str) -> anyhow::Result<Vec<u8>> {
    if raw.len() % 2 != 0 {
        anyhow::bail!("hex length must be even");
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    for idx in (0..raw.len()).step_by(2) {
        out.push(u8::from_str_radix(&raw[idx..idx + 2], 16)?);
    }
    Ok(out)
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

fn unix_now_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before unix epoch")
        .as_secs_f64()
}
