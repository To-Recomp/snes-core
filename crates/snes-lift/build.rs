//! Lifts the synthetic test program (`tests/synth`) so the integration tests can run generated code. The
//! generator modules are compiled into the build script by path (a crate cannot build-depend on itself).
#![allow(dead_code, unused_imports)]

#[path = "src/codegen.rs"]
mod codegen;
#[path = "src/decode.rs"]
mod decode;
#[path = "src/discover.rs"]
mod discover;
#[path = "src/gen.rs"]
mod gen;
#[path = "src/seeds.rs"]
mod seeds;
#[path = "tests/synth/mod.rs"]
mod synth;

fn main() {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=tests/synth/mod.rs");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("synth");
    let (rom, seeds) = synth::program();
    let seeds: Vec<discover::Seed> = seeds
        .into_iter()
        .map(|(addr, e, m, x)| discover::Seed {
            addr,
            ctx: if e {
                decode::CTX_E
            } else {
                ((m as u8) * decode::CTX_M) | ((x as u8) * decode::CTX_X)
            },
        })
        .collect();
    let r =
        gen::generate(&rom, &seeds, &out, &gen::Options::default()).expect("lift synthetic ROM");
    assert!(r.blocks > 5);
}
