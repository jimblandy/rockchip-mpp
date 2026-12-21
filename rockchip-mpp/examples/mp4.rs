//! Decode the video track of an MP4 (or QuickTime `.mov`) file.
//!
//! Usage: mp4 <input.mp4> [output.yuv]
//!
//! Handles H.264 (`avc1`/`avc3`) and H.265 (`hvc1`/`hev1`) tracks. With an
//! output file, writes each frame's visible picture in display order with
//! the row padding removed (raw NV12 for 8-bit streams).
//!
//! MP4 stores each picture as one sample of length-prefixed NAL units, with
//! the parameter sets in an `avcC` or `hvcC` record. MPP accepts that form
//! directly: pass the record in a packet marked with
//! [`Packet::with_extra_data`], then each sample as its own packet. There is
//! no need to rewrite the stream with Annex B start codes.
//!
//! The demuxer here is deliberately minimal: it reads the whole file into
//! memory and understands only the boxes needed to find the samples of the
//! first video track. It doesn't handle fragmented MP4, edit lists, or
//! multiple sample descriptions.

use rockchip_mpp::{CodingType, Decoder, DecoderEvent, Packet};
use std::io::Write;
use std::time::Instant;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: {} <input.mp4> [output.yuv]", args[0]);
        std::process::exit(2);
    }
    let file = std::fs::read(&args[1])?;
    let track = VideoTrack::find(&file)?;
    println!(
        "{:?} track: {} samples, timescale {}",
        track.coding,
        track.samples.len(),
        track.timescale
    );
    let mut output = args.get(2).map(std::fs::File::create).transpose()?;

    let mut decoder = Decoder::new(track.coding)?;
    let mut frames = 0u32;
    let mut corrupt = 0u32;
    let mut out_of_order = 0u32;
    let mut last_pts = None;
    let mut scratch = Vec::new();
    let mut on_event = |event| -> rockchip_mpp::Result<()> {
        match event {
            DecoderEvent::FormatChanged(info) => println!("format: {info:?}"),
            DecoderEvent::Frame(frame) => {
                frames += 1;
                corrupt += frame.is_corrupt() as u32;
                // Frames should come out in presentation order.
                let pts = frame.pts();
                if last_pts.is_some_and(|last| pts <= last) {
                    out_of_order += 1;
                }
                last_pts = Some(pts);
                if let Some(out) = &mut output {
                    scratch.clear();
                    frame.copy_to_packed(&mut scratch)?;
                    out.write_all(&scratch).expect("write failed");
                }
            }
            DecoderEvent::Eos => println!("end of stream"),
            _ => {}
        }
        Ok(())
    };

    let start = Instant::now();
    decoder.decode(
        &Packet::new(track.config).with_extra_data(true),
        &mut on_event,
    )?;
    for sample in &track.samples {
        let data = file
            .get(sample.offset..sample.offset + sample.size)
            .ok_or("sample extends past end of file")?;
        let packet = Packet::new(data).with_pts(sample.pts).with_dts(sample.dts);
        decoder.decode(&packet, &mut on_event)?;
    }
    decoder.flush(&mut on_event)?;
    let secs = start.elapsed().as_secs_f64();

    println!(
        "{frames} frames ({corrupt} corrupt, {out_of_order} out of order) in {secs:.2} s: {:.1} fps",
        frames as f64 / secs
    );
    if frames as usize != track.samples.len() {
        println!("warning: track has {} samples", track.samples.len());
    }
    Ok(())
}

/// The samples of an MP4 video track, in decoding order.
struct VideoTrack<'a> {
    coding: CodingType,
    /// The `avcC` or `hvcC` record.
    config: &'a [u8],
    timescale: u32,
    samples: Vec<Sample>,
}

struct Sample {
    offset: usize,
    size: usize,
    /// Decoding and presentation times, in `timescale` units.
    dts: i64,
    pts: i64,
}

impl<'a> VideoTrack<'a> {
    /// Find the first H.264 or H.265 track in `file`.
    fn find(file: &'a [u8]) -> Result<Self> {
        let moov = child(file, b"moov")?;
        for (kind, trak) in boxes(moov) {
            if &kind != b"trak" {
                continue;
            }
            let mdia = child(trak, b"mdia")?;
            // hdlr: version/flags (4), pre_defined (4), handler_type (4).
            let hdlr = child(mdia, b"hdlr")?;
            if hdlr.get(8..12) != Some(b"vide") {
                continue;
            }
            return Self::parse(mdia);
        }
        Err("no video track".into())
    }

    fn parse(mdia: &'a [u8]) -> Result<Self> {
        let mdhd = child(mdia, b"mdhd")?;
        let timescale = match mdhd.first() {
            Some(1) => be32(mdhd, 20)?,
            _ => be32(mdhd, 12)?,
        };
        let stbl = child(child(mdia, b"minf")?, b"stbl")?;

        // stsd: version/flags (4), entry count (4), then sample entries.
        // A visual sample entry has 78 bytes of fixed fields before its
        // child boxes.
        let stsd = child(stbl, b"stsd")?;
        let (kind, entry) = boxes(stsd.get(8..).ok_or("short stsd")?)
            .next()
            .ok_or("empty stsd")?;
        let entry_boxes = entry.get(78..).ok_or("short sample entry")?;
        let (coding, config) = match &kind {
            b"avc1" | b"avc3" => (CodingType::H264, child(entry_boxes, b"avcC")?),
            b"hvc1" | b"hev1" => (CodingType::H265, child(entry_boxes, b"hvcC")?),
            other => {
                return Err(format!("unsupported codec {}", String::from_utf8_lossy(other)).into());
            }
        };

        // Sample sizes.
        let stsz = child(stbl, b"stsz")?;
        let fixed = be32(stsz, 4)? as usize;
        let count = be32(stsz, 8)? as usize;
        let sizes = (0..count)
            .map(|i| match fixed {
                0 => be32(stsz, 12 + 4 * i).map(|s| s as usize),
                n => Ok(n),
            })
            .collect::<Result<Vec<_>>>()?;

        // Chunk offsets, 32- or 64-bit.
        let chunks: Vec<u64> = if let Ok(stco) = child(stbl, b"stco") {
            (0..be32(stco, 4)? as usize)
                .map(|i| be32(stco, 8 + 4 * i).map(u64::from))
                .collect::<Result<_>>()?
        } else {
            let co64 = child(stbl, b"co64")?;
            (0..be32(co64, 4)? as usize)
                .map(|i| be64(co64, 8 + 8 * i))
                .collect::<Result<_>>()?
        };

        // Sample-to-chunk runs: (first chunk, samples per chunk), 1-based.
        let stsc = child(stbl, b"stsc")?;
        let runs = (0..be32(stsc, 4)? as usize)
            .map(|i| Ok((be32(stsc, 8 + 12 * i)?, be32(stsc, 12 + 12 * i)?)))
            .collect::<Result<Vec<(u32, u32)>>>()?;

        // Lay the samples out in their chunks.
        let mut offsets = Vec::with_capacity(count);
        for (r, &(first, per_chunk)) in runs.iter().enumerate() {
            let end = runs
                .get(r + 1)
                .map_or(chunks.len() as u32 + 1, |next| next.0);
            for chunk in first..end {
                let mut offset = *chunks
                    .get(chunk as usize - 1)
                    .ok_or("stsc refers to a missing chunk")?;
                for _ in 0..per_chunk {
                    let Some(&size) = sizes.get(offsets.len()) else {
                        break;
                    };
                    offsets.push(offset);
                    offset += size as u64;
                }
            }
        }
        if offsets.len() != count {
            return Err("sample tables disagree".into());
        }

        // Decoding times from stts runs of (count, delta), and presentation
        // offsets from optional ctts runs of (count, offset).
        let runs_of = |b: &[u8]| -> Result<Vec<(u32, u32)>> {
            (0..be32(b, 4)? as usize)
                .map(|i| Ok((be32(b, 8 + 8 * i)?, be32(b, 12 + 8 * i)?)))
                .collect()
        };
        let expand = |runs: Vec<(u32, u32)>| {
            runs.into_iter()
                .flat_map(|(n, v)| std::iter::repeat_n(v, n as usize))
        };
        let mut dts = 0i64;
        let dts: Vec<i64> = expand(runs_of(child(stbl, b"stts")?)?)
            .map(|delta| {
                let t = dts;
                dts += i64::from(delta);
                t
            })
            .collect();
        let ctts: Vec<i64> = match child(stbl, b"ctts") {
            // Version 1 offsets are signed; version 0 ones are nominally
            // unsigned, but some muxers write negative values anyway.
            Ok(ctts) => expand(runs_of(ctts)?)
                .map(|v| i64::from(v as i32))
                .collect(),
            Err(_) => Vec::new(),
        };

        let samples = (0..count)
            .map(|i| {
                let dts = dts.get(i).copied().unwrap_or(0);
                Sample {
                    offset: offsets[i] as usize,
                    size: sizes[i],
                    dts,
                    pts: dts + ctts.get(i).copied().unwrap_or(0),
                }
            })
            .collect();

        Ok(VideoTrack {
            coding,
            config,
            timescale,
            samples,
        })
    }
}

/// Iterate over the boxes in `data`, yielding each one's type and contents.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let size = be32(data, 0).ok()? as usize;
        let kind: [u8; 4] = data.get(4..8)?.try_into().ok()?;
        let (header, size) = match size {
            0 => (8, data.len()),
            1 => (16, usize::try_from(be64(data, 8).ok()?).ok()?),
            n => (8, n),
        };
        let body = data.get(header..size)?;
        data = &data[size..];
        Some((kind, body))
    })
}

/// Return the contents of the first child box of type `kind`.
fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Result<&'a [u8]> {
    boxes(data)
        .find(|(k, _)| k == kind)
        .map(|(_, body)| body)
        .ok_or_else(|| format!("missing {} box", String::from_utf8_lossy(kind)).into())
}

fn be32(data: &[u8], at: usize) -> Result<u32> {
    let bytes = data.get(at..at + 4).ok_or("truncated box")?;
    Ok(u32::from_be_bytes(bytes.try_into().unwrap()))
}

fn be64(data: &[u8], at: usize) -> Result<u64> {
    let bytes = data.get(at..at + 8).ok_or("truncated box")?;
    Ok(u64::from_be_bytes(bytes.try_into().unwrap()))
}
