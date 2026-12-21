# rockchip-mpp

Safe Rust bindings to Rockchip's [Media Process Platform][mpp] (MPP), the
userspace library for the hardware video decoders and encoders in Rockchip
SoCs such as the RK3588.

[mpp]: https://github.com/rockchip-linux/mpp

- **Decode** H.264, H.265, VP9, AV1, VP8, MPEG-2/4, H.263, AVS/AVS2, and JPEG.
- **Encode** H.264, H.265, VP8, and JPEG, with typed rate control and codec
  settings, plus typed access to every scalar setting MPP has.
- **Zero copy**: frames live in dmabufs. Decoded frames go straight into the
  encoder, including Rockchip's AFBC compressed format, and their file
  descriptors can be passed to DRM/KMS, EGL, Vulkan, V4L2, or RGA.

```rust
use rockchip_mpp::{CodingType, Decoder, DecoderEvent, Packet};

let stream = std::fs::read("video.h265")?;
let mut decoder = Decoder::new(CodingType::H265)?;
let mut on_event = |event| {
    if let DecoderEvent::Frame(frame) = event {
        let luma = frame.plane(0)?.expect("NV12");
        println!("{}x{}, stride {}", frame.width(), frame.height(), luma.stride);
    }
    Ok(())
};
for chunk in stream.chunks(64 * 1024) {
    decoder.decode(&Packet::new(chunk), &mut on_event)?;
}
decoder.flush(&mut on_event)?;
```

See the crate documentation for the encoder, JPEG decoding, buffers, which
parts of MPP are left out and why, and how the crate deals with MPP's
unchecked configuration setters.

## Building

The crate links against `librockchip_mpp`, version 1.3 or later. The build
script finds it with pkg-config (`rockchip_mpp.pc`), or in the directory
named by `ROCKCHIP_MPP_LIB_DIR`. To use a copy of MPP built from source and
installed under a prefix:

```sh
cmake -S mpp -B build -DCMAKE_INSTALL_PREFIX=$HOME/mpp-install
make -C build -j8 install
export PKG_CONFIG_PATH=$HOME/mpp-install/lib/pkgconfig
export LD_LIBRARY_PATH=$HOME/mpp-install/lib   # at run time
cargo build
```

At run time the process needs access to `/dev/mpp_service` and to
`/dev/dma_heap/*` or `/dev/dri/card*`, normally through the `video` group.

## Examples and tests

```sh
cargo run --release --example supported               # codecs MPP supports
cargo run --release --example encode h264 out.h264    # encode a test pattern
cargo run --release --example decode h264 out.h264 out.yuv
cargo run --release --example mp4 video.mp4 out.yuv    # H.264/H.265 in MP4
cargo run --release --example transcode h265 in.h265 out.h264
cargo run --release --example jpeg photo.jpg photo.ppm # or photo.yuv for NV12
cargo test --release                                  # needs the hardware
```

The tests encode test patterns, decode the results, and compare the
decoded pictures with the originals.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or
  <https://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or
  <https://opensource.org/licenses/MIT>)

at your option.
