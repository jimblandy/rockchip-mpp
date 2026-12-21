//! Locate `librockchip_mpp`.
//!
//! Search order:
//!
//! 1. If `ROCKCHIP_MPP_LIB_DIR` is set, link against `librockchip_mpp` in that
//!    directory, without consulting pkg-config.
//! 2. Otherwise, ask pkg-config for `rockchip_mpp`. Set `PKG_CONFIG_PATH` to
//!    find an installation outside the default search path.
//!
//! Set `ROCKCHIP_MPP_STATIC=1` to link statically (`librockchip_mpp.a`).

fn main() {
    println!("cargo:rerun-if-env-changed=ROCKCHIP_MPP_LIB_DIR");
    println!("cargo:rerun-if-env-changed=ROCKCHIP_MPP_STATIC");

    // Docs and `cargo check` on other hosts shouldn't need the library.
    if std::env::var_os("DOCS_RS").is_some() {
        return;
    }

    let statik = std::env::var_os("ROCKCHIP_MPP_STATIC").is_some_and(|v| v != "0");

    if let Some(dir) = std::env::var_os("ROCKCHIP_MPP_LIB_DIR") {
        println!("cargo:rustc-link-search=native={}", dir.to_string_lossy());
        if statik {
            println!("cargo:rustc-link-lib=static=rockchip_mpp");
            println!("cargo:rustc-link-lib=stdc++");
        } else {
            println!("cargo:rustc-link-lib=dylib=rockchip_mpp");
        }
        return;
    }

    if let Err(err) = pkg_config::Config::new()
        .atleast_version("1.3")
        .statik(statik)
        .probe("rockchip_mpp")
    {
        panic!(
            "could not find librockchip_mpp: {err}\n\
             Install Rockchip MPP, point PKG_CONFIG_PATH at its rockchip_mpp.pc, \
             or set ROCKCHIP_MPP_LIB_DIR to the directory containing librockchip_mpp.so."
        );
    }
}
