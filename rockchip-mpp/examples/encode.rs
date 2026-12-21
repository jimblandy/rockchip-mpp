//! Encode a synthetic test pattern.
//!
//! Usage: encode <h264|h265|vp8|jpeg> <output> [width height frames]
//!
//! For JPEG, writes one file per frame, named `<output>.<n>.jpg`. For VP8,
//! writes an IVF file.

use rockchip_mpp::{
    BufferGroup, CodingType, Encoder, EncoderConfig, HeaderMode, InputFrame, RateControl,
};
use std::io::Write;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!(
            "usage: {} <h264|h265|vp8|jpeg> <output> [width height frames]",
            args[0]
        );
        std::process::exit(2);
    }
    let coding = match args[1].as_str() {
        "h264" => CodingType::H264,
        "h265" => CodingType::H265,
        "vp8" => CodingType::Vp8,
        "jpeg" => CodingType::Mjpeg,
        other => return Err(format!("unknown codec {other}").into()),
    };
    let arg = |i: usize, default: u32| args.get(i).map_or(Ok(default), |s| s.parse());
    let (width, height, frames) = (arg(3, 1920)?, arg(4, 1080)?, arg(5, 120)?);

    let config = EncoderConfig::new(coding, width, height)
        .fps(30, 1)
        .rate_control(RateControl::Cbr { bps: 8_000_000 })
        .header_mode(HeaderMode::EachIdr)
        // For VP8, write a playable .ivf file.
        .ivf_framing(true);
    let mut encoder = Encoder::new(&config)?;
    let layout = encoder.input_layout();
    println!("input layout: {layout:?}");

    let group = BufferGroup::new_cached()?;
    let mut buffer = encoder.alloc_input(&group)?;
    let mut out = std::fs::File::create(&args[2])?;

    let start = Instant::now();
    let mut bytes = 0;
    for n in 0..frames {
        draw_pattern(
            &mut buffer.map_mut()?,
            layout.hor_stride,
            layout.ver_stride,
            width,
            height,
            n,
        );
        let packets = encoder.encode(InputFrame::new(&buffer).with_pts(n as i64))?;
        for packet in packets {
            bytes += packet.len();
            if coding == CodingType::Mjpeg {
                std::fs::write(format!("{}.{n}.jpg", args[2]), &*packet)?;
            } else {
                out.write_all(&packet)?;
            }
        }
    }
    let secs = start.elapsed().as_secs_f64();
    println!(
        "{frames} frames, {bytes} bytes, {:.1} fps, {:.2} Mb/s at 30 fps",
        frames as f64 / secs,
        bytes as f64 * 8.0 * 30.0 / frames as f64 / 1e6
    );
    Ok(())
}

/// Draw a moving gradient into an NV12 frame.
fn draw_pattern(buf: &mut [u8], stride: u32, rows: u32, width: u32, height: u32, n: u32) {
    let (stride, rows) = (stride as usize, rows as usize);
    for y in 0..height as usize {
        let row = &mut buf[y * stride..][..width as usize];
        for (x, px) in row.iter_mut().enumerate() {
            *px = ((x + y + n as usize * 4) & 0xff) as u8;
        }
    }
    let uv = &mut buf[stride * rows..];
    for y in 0..(height as usize).div_ceil(2) {
        let row = &mut uv[y * stride..][..width as usize];
        for (i, px) in row.iter_mut().enumerate() {
            *px = if i % 2 == 0 {
                (y + n as usize) as u8
            } else {
                (i / 2) as u8
            };
        }
    }
}
