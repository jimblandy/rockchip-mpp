//! List the codecs this build of MPP supports.

use rockchip_mpp::{CodingType, is_supported};

fn main() {
    println!("{:<10} {:<8} {:<8}", "codec", "decode", "encode");
    for &coding in CodingType::ALL {
        let yn = |b| if b { "yes" } else { "-" };
        println!(
            "{:<10} {:<8} {:<8}",
            format!("{coding:?}"),
            yn(is_supported(coding, false)),
            yn(is_supported(coding, true)),
        );
    }
}
