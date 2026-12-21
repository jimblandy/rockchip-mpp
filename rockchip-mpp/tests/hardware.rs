//! Tests that need Rockchip hardware with MPP installed.
//!
//! These exercise real encoding and decoding, and compare decoded pictures
//! with what was encoded.

use rockchip_mpp::keys;
use rockchip_mpp::{
    Buffer, BufferGroup, CodingType, DecodedFrame, Decoder, DecoderEvent, Encoder, EncoderConfig,
    Error, HeaderMode, InputFrame, JpegDecoder, Packet, PixelFormat, RateControl, Timeout,
};
use std::os::fd::{AsFd, AsRawFd};
use std::time::Duration;

const W: u32 = 640;
const H: u32 = 360;

/// Fill an NV12 buffer laid out as `enc` expects with frame `n` of a test
/// pattern.
fn fill(enc: &Encoder, buf: &mut Buffer, n: u32) {
    let l = enc.input_layout();
    let (stride, rows) = (l.hor_stride as usize, l.ver_stride as usize);
    let mut map = buf.map_mut().unwrap();
    for y in 0..l.height as usize {
        for x in 0..l.width as usize {
            map[y * stride + x] = pattern_luma(x, y, n);
        }
    }
    for y in 0..(l.height as usize / 2) {
        for x in 0..l.width as usize {
            map[stride * rows + y * stride + x] = 128 + ((x / 2 + y) % 32) as u8;
        }
    }
}

fn pattern_luma(x: usize, y: usize, n: u32) -> u8 {
    // Smooth, so that a lossy codec at a good bit rate reproduces it well.
    (((x as f32 / 9.0 + n as f32 / 3.0).sin() * 50.0 + (y as f32 / 7.0).cos() * 50.0) + 128.0) as u8
}

/// Luma PSNR between a decoded frame and the pattern.
fn psnr(frame: &DecodedFrame, n: u32) -> f64 {
    let plane = frame.plane(0).unwrap().expect("linear format");
    let mut sse = 0.0;
    for y in 0..frame.height() as usize {
        let row = &plane.row(y)[..frame.width() as usize];
        for (x, &px) in row.iter().enumerate() {
            let d = px as f64 - pattern_luma(x, y, n) as f64;
            sse += d * d;
        }
    }
    let mse = sse / (frame.width() * frame.height()) as f64;
    10.0 * (255.0 * 255.0 / mse.max(1e-9)).log10()
}

/// Encode `frames` frames of the pattern, returning the stream.
fn encode(coding: CodingType, frames: u32) -> Vec<Vec<u8>> {
    let config = EncoderConfig::new(coding, W, H)
        .rate_control(RateControl::FixedQp { qp: 20 })
        .gop(10);
    let mut enc = Encoder::new(&config).unwrap();
    let group = BufferGroup::new_cached().unwrap();
    let mut buf = enc.alloc_input(&group).unwrap();
    let mut packets = Vec::new();
    for n in 0..frames {
        fill(&enc, &mut buf, n);
        let out = enc
            .encode(InputFrame::new(&buf).with_pts(1000 + n as i64))
            .unwrap();
        assert_eq!(out.len(), 1, "one packet per frame");
        assert_eq!(out[0].pts(), 1000 + n as i64);
        assert_eq!(out[0].is_intra(), n % 10 == 0, "frame {n} intra flag");
        // Metadata reads must be repeatable (MPP's getters consume values).
        let _ = format!("{:?}", out[0]);
        assert_eq!(
            out[0].is_intra(),
            n % 10 == 0,
            "frame {n} intra flag, again"
        );
        packets.push(out[0].to_vec());
    }
    packets
}

/// Decode `stream` in arbitrary chunks, checking every frame against the
/// pattern.
fn decode_and_check(coding: CodingType, stream: &[u8], frames: u32) {
    let mut dec = Decoder::new(coding).unwrap();
    let mut got = 0;
    let mut formats = 0;
    let mut eos = false;
    let mut on_event = |event| {
        match event {
            DecoderEvent::FormatChanged(info) => {
                assert_eq!((info.width, info.height), (W, H));
                assert_eq!(info.format, PixelFormat::NV12);
                formats += 1;
            }
            DecoderEvent::Frame(frame) => {
                assert!(!eos);
                assert!(!frame.is_corrupt());
                let p = psnr(&frame, got);
                assert!(p > 35.0, "frame {got}: PSNR {p:.1} dB");
                got += 1;
            }
            DecoderEvent::Eos => eos = true,
            _ => {}
        }
        Ok(())
    };
    // Odd-sized chunks, so packets straddle frame boundaries.
    for chunk in stream.chunks(7777) {
        dec.decode(&Packet::new(chunk), &mut on_event).unwrap();
    }
    dec.flush(&mut on_event).unwrap();
    assert_eq!(formats, 1);
    assert_eq!(got, frames);
    assert!(eos);
}

#[test]
fn h264_roundtrip() {
    let stream = encode(CodingType::H264, 30).concat();
    decode_and_check(CodingType::H264, &stream, 30);
}

#[test]
fn h265_roundtrip() {
    let stream = encode(CodingType::H265, 30).concat();
    decode_and_check(CodingType::H265, &stream, 30);
}

#[test]
fn vp8_roundtrip() {
    // VP8 has no start codes, so feed the decoder one frame per packet.
    let packets = encode(CodingType::Vp8, 20);
    let mut dec = Decoder::builder(CodingType::Vp8)
        .split_frames(false)
        .build()
        .unwrap();
    let mut got = 0;
    let mut on_event = |event| {
        if let DecoderEvent::Frame(frame) = event {
            // VP8's quantizer scale runs to 127, so QP 20 is coarser than
            // it is for H.264.
            let p = psnr(&frame, got);
            assert!(p > 30.0, "frame {got}: PSNR {p:.1} dB");
            got += 1;
        }
        Ok(())
    };
    for (n, pkt) in packets.iter().enumerate() {
        dec.decode(&Packet::new(pkt).with_pts(n as i64), &mut on_event)
            .unwrap();
    }
    dec.flush(&mut on_event).unwrap();
    assert_eq!(got, 20);
}

#[test]
fn jpeg_roundtrip() {
    let config = EncoderConfig::new(CodingType::Mjpeg, W, H).quality(95);
    let mut enc = Encoder::new(&config).unwrap();
    let group = BufferGroup::new_cached().unwrap();
    let mut buf = enc.alloc_input(&group).unwrap();
    let mut dec = JpegDecoder::new().unwrap();
    for n in 0..5 {
        fill(&enc, &mut buf, n);
        let jpeg = enc.encode(&buf).unwrap().remove(0);
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
        let frame = dec.decode(&jpeg).unwrap();
        assert_eq!((frame.width(), frame.height()), (W, H));
        let p = psnr(&frame, n);
        assert!(p > 35.0, "frame {n}: PSNR {p:.1} dB");
    }
    assert!(dec.decode(b"definitely not a jpeg").is_err());
}

/// With the default rate control, `quality` controls the output.
#[test]
fn jpeg_quality() {
    let size = |quality| {
        let config = EncoderConfig::new(CodingType::Mjpeg, W, H).quality(quality);
        let mut enc = Encoder::new(&config).unwrap();
        let group = BufferGroup::new_cached().unwrap();
        let mut buf = enc.alloc_input(&group).unwrap();
        fill(&enc, &mut buf, 0);
        let packets = enc.encode(&buf).unwrap();
        packets.iter().map(|p| p.len()).sum::<usize>()
    };
    let (low, high) = (size(20), size(95));
    assert!(
        high > 2 * low,
        "quality 20: {low} bytes, quality 95: {high} bytes"
    );
}

#[test]
fn jpeg_to_rgb() {
    let config = EncoderConfig::new(CodingType::Mjpeg, W, H).quality(95);
    let mut enc = Encoder::new(&config).unwrap();
    let group = BufferGroup::new_cached().unwrap();
    let mut buf = enc.alloc_input(&group).unwrap();
    // Mid-gray: Y = U = V = 128.
    buf.map_mut().unwrap().fill(128);
    let jpeg = enc.encode(&buf).unwrap().remove(0);

    let mut dec = JpegDecoder::with_output_format(PixelFormat::RGB888).unwrap();
    let frame = dec.decode(&jpeg).unwrap();
    assert_eq!(frame.format().base(), PixelFormat::RGB888);
    let plane = frame.plane(0).unwrap().unwrap();
    let px = &plane.row(H as usize / 2)[W as usize / 2 * 3..][..3];
    for &c in px {
        assert!((120..=136).contains(&c), "gray pixel came out {px:?}");
    }
}

#[test]
fn headers() {
    for coding in [CodingType::H264, CodingType::H265] {
        let mut enc = Encoder::new(&EncoderConfig::new(coding, W, H)).unwrap();
        let hdr = enc.headers().unwrap();
        assert!(hdr.starts_with(&[0, 0, 0, 1]), "{coding:?}: {hdr:02x?}");
        assert!(hdr.len() > 10 && hdr.len() < 4096);
    }
    let mut enc = Encoder::new(&EncoderConfig::new(CodingType::Mjpeg, W, H)).unwrap();
    assert!(enc.headers().unwrap().is_empty());
}

#[test]
fn header_mode_each_idr() {
    let config = EncoderConfig::new(CodingType::H264, W, H)
        .gop(5)
        .header_mode(HeaderMode::EachIdr);
    let mut enc = Encoder::new(&config).unwrap();
    let group = BufferGroup::new_cached().unwrap();
    let mut buf = enc.alloc_input(&group).unwrap();
    for n in 0..11 {
        fill(&enc, &mut buf, n);
        let pkt = enc.encode(&buf).unwrap().remove(0);
        // An SPS NAL (type 7) begins every IDR packet.
        let starts_with_sps = pkt.starts_with(&[0, 0, 0, 1]) && pkt[4] & 0x1f == 7;
        assert_eq!(starts_with_sps, n % 5 == 0, "frame {n}");
    }
}

#[test]
fn input_buffer_too_small() {
    let mut enc = Encoder::new(&EncoderConfig::new(CodingType::H264, W, H)).unwrap();
    let group = BufferGroup::new_cached().unwrap();
    let small = group.alloc(1000).unwrap();
    match enc.encode(&small) {
        Err(Error::BufferTooSmall { required, actual }) => {
            assert!(required >= (W * H * 3 / 2) as usize);
            assert!(actual >= 1000);
        }
        other => panic!("expected BufferTooSmall, got {other:?}"),
    }
}

#[test]
fn keyframe_request_and_reconfigure() {
    let config = EncoderConfig::new(CodingType::H264, W, H)
        .gop(0)
        .rate_control(RateControl::Cbr { bps: 500_000 });
    let mut enc = Encoder::new(&config).unwrap();
    let group = BufferGroup::new_cached().unwrap();
    let mut buf = enc.alloc_input(&group).unwrap();
    let mut intra = Vec::new();
    for n in 0..12 {
        if n == 6 {
            enc.request_keyframe().unwrap();
        }
        if n == 8 {
            enc.reconfigure(
                &config
                    .clone()
                    .rate_control(RateControl::Cbr { bps: 4_000_000 }),
            )
            .unwrap();
        }
        fill(&enc, &mut buf, n);
        intra.push(enc.encode(&buf).unwrap()[0].is_intra());
    }
    assert!(intra[0] && intra[6]);
    assert_eq!(intra.iter().filter(|&&i| i).count(), 2, "{intra:?}");

    // Typed keys reach the encoder.
    enc.set(keys::enc::RC_GOP, 3).unwrap();
}

#[test]
fn frames_outlive_decoder() {
    let stream = encode(CodingType::H264, 10).concat();
    let mut frames = Vec::new();
    {
        let mut dec = Decoder::new(CodingType::H264).unwrap();
        let mut on_event = |e| {
            if let DecoderEvent::Frame(f) = e {
                frames.push(f);
            }
            Ok(())
        };
        dec.decode(&Packet::new(&stream), &mut on_event).unwrap();
        dec.flush(&mut on_event).unwrap();
    }
    assert_eq!(frames.len(), 10);
    for (n, f) in frames.iter().enumerate() {
        assert!(psnr(f, n as u32) > 35.0);
        let shared = f.buffer();
        assert_eq!(f.buffer_fd().as_raw_fd(), shared.as_fd().as_raw_fd());
        assert!(shared.size() >= (W * H * 3 / 2) as usize);
        assert_eq!(&shared.map().unwrap()[..16], &f.data().unwrap()[..16]);
    }
}

#[test]
fn limited_frame_buffers() {
    let stream = encode(CodingType::H265, 30).concat();
    let mut dec = Decoder::builder(CodingType::H265)
        .frame_buffer_limit(8)
        .build()
        .unwrap();
    let mut got = 0;
    let mut on_event = |e| {
        if let DecoderEvent::Frame(f) = e {
            assert!(psnr(&f, got) > 35.0);
            got += 1;
        }
        Ok(())
    };
    for chunk in stream.chunks(4096) {
        dec.decode(&Packet::new(chunk), &mut on_event).unwrap();
    }
    dec.flush(&mut on_event).unwrap();
    assert_eq!(got, 30);
}

#[test]
fn split_decoder_threads() {
    let stream = encode(CodingType::H264, 60).concat();
    let dec = Decoder::builder(CodingType::H264)
        .output_timeout(Timeout::Millis(100))
        .build()
        .unwrap();
    let (mut input, mut output) = dec.split();
    let feeder = std::thread::spawn(move || {
        for chunk in stream.chunks(10_000) {
            input.send_packet(&Packet::new(chunk)).unwrap();
        }
        input.send_packet(&Packet::eos()).unwrap();
    });
    let mut got = 0;
    loop {
        match output.wait_event().unwrap() {
            DecoderEvent::Frame(f) => {
                assert!(psnr(&f, got) > 35.0);
                got += 1;
            }
            DecoderEvent::Eos => break,
            _ => {}
        }
    }
    feeder.join().unwrap();
    assert_eq!(got, 60);
}

#[test]
fn reset_and_reuse_decoder() {
    let stream = encode(CodingType::H264, 10).concat();
    let mut dec = Decoder::new(CodingType::H264).unwrap();
    for _ in 0..2 {
        let mut got = 0;
        let mut on_event = |e| {
            if let DecoderEvent::Frame(f) = e {
                assert!(psnr(&f, got) > 35.0);
                got += 1;
            }
            Ok(())
        };
        dec.decode(&Packet::new(&stream), &mut on_event).unwrap();
        dec.flush(&mut on_event).unwrap();
        assert_eq!(got, 10);
        dec.reset().unwrap();
    }
}

#[test]
fn transcode_afbc() {
    // Decode to compressed AFBC frames and hand them straight to an encoder.
    let stream = encode(CodingType::H265, 10).concat();
    let mut dec = Decoder::builder(CodingType::H265)
        .output_format(PixelFormat::NV12 | PixelFormat::FBC_AFBC_V2)
        .build()
        .unwrap();
    let mut enc: Option<Encoder> = None;
    let mut out = Vec::new();
    let mut on_event = |e| {
        match e {
            DecoderEvent::FormatChanged(info) => {
                assert!(info.format.is_fbc(), "{info:?}");
            }
            DecoderEvent::Frame(f) => {
                assert!(f.format().is_fbc());
                assert!(f.plane(0).unwrap().is_none());
                let enc = enc.get_or_insert_with(|| {
                    let cfg = EncoderConfig::from_frame_info(CodingType::H264, &f.info())
                        .rate_control(RateControl::FixedQp { qp: 20 });
                    Encoder::new(&cfg).unwrap()
                });
                for p in enc.encode(&f)? {
                    out.extend_from_slice(&p);
                }
            }
            _ => {}
        }
        Ok(())
    };
    dec.decode(&Packet::new(&stream), &mut on_event).unwrap();
    dec.flush(&mut on_event).unwrap();
    decode_and_check(CodingType::H264, &out, 10);
}

#[test]
fn transcode_linear() {
    let stream = encode(CodingType::H265, 10).concat();
    let mut dec = Decoder::new(CodingType::H265).unwrap();
    let mut enc: Option<Encoder> = None;
    let mut out = Vec::new();
    let mut on_event = |e| {
        match e {
            DecoderEvent::FormatChanged(info) => {
                let cfg = EncoderConfig::from_frame_info(CodingType::H264, &info)
                    .rate_control(RateControl::FixedQp { qp: 20 });
                enc = Some(Encoder::new(&cfg)?);
            }
            DecoderEvent::Frame(f) => {
                for p in enc.as_mut().unwrap().encode(&f)? {
                    out.extend_from_slice(&p);
                }
            }
            _ => {}
        }
        Ok(())
    };
    dec.decode(&Packet::new(&stream), &mut on_event).unwrap();
    dec.flush(&mut on_event).unwrap();
    decode_and_check(CodingType::H264, &out, 10);
}

#[test]
fn mjpeg_needs_jpeg_decoder() {
    assert!(matches!(
        Decoder::new(CodingType::Mjpeg),
        Err(Error::InvalidArgument(_))
    ));
}

#[test]
fn buffer_group_limit_and_sharing() {
    let group = BufferGroup::new_cached().unwrap();
    let mut a = group.alloc(4096).unwrap();
    a.write(0, b"hello").unwrap();
    assert!(a.write(4095, b"xy").is_err());

    // The descriptor is a dmabuf, and sharing the buffer keeps it.
    let fd = a.as_fd().as_raw_fd();
    let target = std::fs::read_link(format!("/proc/self/fd/{fd}")).unwrap();
    assert!(target.to_string_lossy().contains("dmabuf"), "{target:?}");
    let shared = a.into_shared();
    assert_eq!(shared.as_fd().as_raw_fd(), fd);
    let clone = shared.clone();
    assert_eq!(&clone.map().unwrap()[..5], b"hello");
    drop(shared);
    drop(group); // buffers outlive their group
    assert_eq!(&clone.map().unwrap()[..5], b"hello");

    // A limited group refuses to allocate when full.
    let mut group = BufferGroup::new_cached().unwrap();
    group.set_limit(4096, 2).unwrap();
    let b1 = group.alloc(4096).unwrap();
    let b2 = group.alloc(4096).unwrap();
    assert!(group.alloc(4096).is_err());
    drop(b1);
    let b3 = group.alloc(4096).unwrap();
    assert!(group.usage() <= 2 * 4096 + 8192, "usage {}", group.usage());
    drop((b2, b3));
}

#[test]
fn timeout_out_of_range() {
    let r = Decoder::builder(CodingType::H264)
        .output_timeout(Timeout::Millis(9000))
        .build();
    assert!(matches!(r, Err(Error::InvalidArgument(_))));
    assert!(Timeout::from_duration(Duration::from_secs(9)).is_err());
}

#[test]
fn garbage_input_does_not_hang() {
    // A simple deterministic generator, standing in for corrupt data.
    let mut x: u32 = 12345;
    let junk: Vec<u8> = (0..200_000)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
    for coding in [CodingType::H264, CodingType::H265, CodingType::Vp9] {
        let mut dec = Decoder::new(coding).unwrap();
        let mut on_event = |_| Ok(());
        // Either outcome is fine, as long as it returns.
        let _ = dec
            .decode(&Packet::new(&junk), &mut on_event)
            .and_then(|_| dec.flush(&mut on_event));
    }
}
