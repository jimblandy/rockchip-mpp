//! Transcode an elementary stream to H.264 without copying frames: decoded
//! frame buffers go straight to the encoder.
//!
//! Usage: transcode <h264|h265|vp9|av1> <input> <output.h264> [bitrate]

use rockchip_mpp::{
    CodingType, Decoder, DecoderEvent, Encoder, EncoderConfig, Packet, RateControl,
};
use std::io::Write;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: {} <codec> <input> <output.h264> [bitrate]", args[0]);
        std::process::exit(2);
    }
    let coding = match args[1].as_str() {
        "h264" => CodingType::H264,
        "h265" => CodingType::H265,
        "vp9" => CodingType::Vp9,
        "av1" => CodingType::Av1,
        other => return Err(format!("unknown codec {other}").into()),
    };
    let bps = args.get(4).map_or(Ok(4_000_000), |s| s.parse())?;
    let input = std::fs::read(&args[2])?;
    let mut output = std::fs::File::create(&args[3])?;

    let mut decoder = Decoder::new(coding)?;
    let mut encoder: Option<Encoder> = None;
    let mut frames = 0;
    let start = Instant::now();
    let mut on_event = |event| -> rockchip_mpp::Result<()> {
        match event {
            DecoderEvent::FormatChanged(info) => {
                println!("decoder format: {info:?}");
                let config = EncoderConfig::from_frame_info(CodingType::H264, &info)
                    .rate_control(RateControl::Cbr { bps });
                encoder = Some(Encoder::new(&config)?);
            }
            DecoderEvent::Frame(frame) => {
                let enc = encoder.as_mut().expect("format change precedes frames");
                for packet in enc.encode(&frame)? {
                    output.write_all(&packet).expect("write failed");
                }
                frames += 1;
            }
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
        "{frames} frames in {secs:.2} s: {:.1} fps",
        frames as f64 / secs
    );
    Ok(())
}
