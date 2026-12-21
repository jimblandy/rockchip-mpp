//! Decode an elementary stream and report what comes out.
//!
//! Usage: decode <h264|h265|vp8|vp9|av1|mpeg2|mpeg4> <input> [output.yuv]
//!
//! For JPEG images, see the `jpeg` example.
//!
//! With an output file, writes the visible picture of each frame with the
//! row padding removed (raw NV12 for 8-bit streams).

use rockchip_mpp::{CodingType, Decoder, DecoderEvent, Packet};
use std::io::Write;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: {} <codec> <input> [output.yuv]", args[0]);
        std::process::exit(2);
    }
    let coding = match args[1].as_str() {
        "h264" => CodingType::H264,
        "h265" => CodingType::H265,
        "vp8" => CodingType::Vp8,
        "vp9" => CodingType::Vp9,
        "av1" => CodingType::Av1,
        "mpeg2" => CodingType::Mpeg2,
        "mpeg4" => CodingType::Mpeg4,
        other => return Err(format!("unknown codec {other}").into()),
    };
    let input = std::fs::read(&args[2])?;
    let mut output = args.get(3).map(std::fs::File::create).transpose()?;

    let mut decoder = Decoder::new(coding)?;
    let mut frames = 0;
    let mut corrupt = 0;
    let mut scratch = Vec::new();
    let start = Instant::now();
    let mut on_event = |event| -> rockchip_mpp::Result<()> {
        match event {
            DecoderEvent::FormatChanged(info) => println!("format: {info:?}"),
            DecoderEvent::Frame(frame) => {
                frames += 1;
                corrupt += frame.is_corrupt() as u32;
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
    for chunk in input.chunks(64 * 1024) {
        decoder.decode(&Packet::new(chunk), &mut on_event)?;
    }
    decoder.flush(&mut on_event)?;
    let secs = start.elapsed().as_secs_f64();
    println!(
        "{frames} frames ({corrupt} corrupt) in {secs:.2} s: {:.1} fps",
        frames as f64 / secs
    );
    Ok(())
}
