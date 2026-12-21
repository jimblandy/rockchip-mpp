//! Decode JPEG images, optionally converting to RGB.
//!
//! Usage: jpeg <input.jpg> [output.ppm | output.yuv]
//!
//! With a `.ppm` output file, decodes to RGB888 and writes a binary PPM
//! image. With any other output file, writes the decoder's native YUV
//! output (NV12 for 4:2:0 images) with the row padding removed.

use rockchip_mpp::{JpegDecoder, PixelFormat};
use std::io::Write;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: {} <input.jpg> [output.ppm | output.yuv]", args[0]);
        std::process::exit(2);
    }
    let jpeg = std::fs::read(&args[1])?;

    let output = args.get(2);
    let rgb = output.is_some_and(|path| path.ends_with(".ppm"));
    let mut decoder = if rgb {
        JpegDecoder::with_output_format(PixelFormat::RGB888)?
    } else {
        JpegDecoder::new()?
    };

    let start = Instant::now();
    const N: u32 = 100;
    let mut frame = decoder.decode(&jpeg)?;
    for _ in 1..N {
        frame = decoder.decode(&jpeg)?;
    }
    let per = start.elapsed() / N;
    println!("{frame:?}");
    println!("{per:?} per decode");

    if let Some(path) = output.filter(|_| !rgb) {
        let mut packed = Vec::new();
        frame.copy_to_packed(&mut packed)?;
        std::fs::write(path, packed)?;
    } else if let Some(path) = output {
        let (w, h) = (frame.width() as usize, frame.height() as usize);
        let plane = frame.plane(0)?.ok_or("unexpected output format")?;
        let mut out = std::fs::File::create(path)?;
        write!(out, "P6\n{w} {h}\n255\n")?;
        for y in 0..h {
            out.write_all(&plane.row(y)[..w * 3])?;
        }
    }
    Ok(())
}
