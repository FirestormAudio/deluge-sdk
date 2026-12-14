use std::{env, fs, path::PathBuf};

use deluge_image::app::{APP_HEADER_LEN, APP_MAGIC, AppKind, Encoding, validate_app_header};
use deluge_image::app_build::{Packing, Planned, build_app_image};

/// Where the images' segments run: clear of this test's own SRAM image and of SDRAM it uses.
const SRAM_RUN: u32 = 0x2028_0000;
const SDRAM_RUN: u32 = 0x0D00_0000;

fn noise(len: usize, mut x: u32) -> Vec<u8> {
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

fn text_like(len: usize) -> Vec<u8> {
    (0..len as u32)
        .map(|i| (i % 251) as u8 ^ ((i / 4096) as u8))
        .collect()
}

fn main() {
    // rza1-rt puts `link.x` on the linker search path and deluge-bsp puts the Deluge's
    // `memory.x` next to it; this selects the script.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("none") {
        println!("cargo:rustc-link-arg-bins=-Tlink.x");
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let good = [
        Planned {
            run_addr: SRAM_RUN,
            bytes: noise(8192, 1),
            exec: true,
        },
        Planned {
            run_addr: SRAM_RUN + 0x1_0000,
            bytes: text_like(40_000),
            exec: false,
        },
        Planned {
            run_addr: SDRAM_RUN,
            bytes: noise(16_384, 2),
            exec: false,
        },
        Planned {
            run_addr: SDRAM_RUN + 0x10_0000,
            bytes: text_like(200_000),
            exec: false,
        },
    ];
    let img = build_app_image(0, AppKind::Native, SRAM_RUN, &good, Packing::Smallest).unwrap();
    fs::write(out.join("good.dapp"), &img).unwrap();
    // The same image with one stored byte of its Raw SDRAM segment flipped: a StoredCrc refusal (16).
    let h = validate_app_header(&img, &[0], u32::MAX).unwrap();
    let raw_sdram = h
        .segments()
        .iter()
        .find(|s| s.run_addr == SDRAM_RUN)
        .unwrap();
    assert_eq!(
        raw_sdram.encoding,
        Encoding::Raw,
        "the noise segment must be stored Raw"
    );
    for run in [SRAM_RUN + 0x1_0000, SDRAM_RUN + 0x10_0000] {
        let text = h.segments().iter().find(|s| s.run_addr == run).unwrap();
        assert_eq!(text.encoding, Encoding::Deflate, "{run:#x} must deflate");
    }
    let mut bad = img.clone();
    bad[raw_sdram.stored_off as usize + 10] ^= 1;
    fs::write(out.join("corrupt.dapp"), &bad).unwrap();
    // A v1 header's identity: the magic then version 1.
    let mut v1 = vec![0xFFu8; APP_HEADER_LEN];
    v1[0..4].copy_from_slice(&APP_MAGIC.to_le_bytes());
    v1[4..6].copy_from_slice(&1u16.to_le_bytes());
    fs::write(out.join("v1.dapp"), &v1).unwrap();
    // 1 MiB of code-like SDRAM content, deflated: the inflate's speed on the device.
    let big = [
        Planned {
            run_addr: SRAM_RUN,
            bytes: noise(64, 3),
            exec: true,
        },
        Planned {
            run_addr: SDRAM_RUN,
            bytes: text_like(1 << 20),
            exec: false,
        },
    ];
    let img = build_app_image(0, AppKind::Native, SRAM_RUN, &big, Packing::Smallest).unwrap();
    let h = validate_app_header(&img, &[0], u32::MAX).unwrap();
    assert!(
        h.segments()
            .iter()
            .any(|s| s.run_addr == SDRAM_RUN && s.encoding == Encoding::Deflate),
        "the 1 MiB segment must deflate"
    );
    fs::write(out.join("big.dapp"), &img).unwrap();
    println!("cargo:rerun-if-changed=build.rs");
}
