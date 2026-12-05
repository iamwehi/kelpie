//! With the `vt` feature: builds libghostty-vt (`docs/VERIFY.md` §3) with Zig from the release
//! unpacked by `scripts/fetch-libghostty-vt.sh`, and links it statically. Never touches the
//! network.
//!
//! - `ZIG`: the Zig 0.17.x binary (default: `zig` on `PATH`).
//! - `KELPIE_LIBGHOSTTY_DIR`: where the release was unpacked (default:
//!   `third_party/libghostty-vt` in the workspace).
//! - Android targets need `ANDROID_NDK_HOME` (cargo-ndk and the Gradle build set it).

use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

const VERSION: &str = "1.0.2";
/// Only what the terminal uses (VERIFY §3), plus `grid-introspection` for `ghostty_cell_get`
/// (a cell's width).
const FEATURES: &str = "-all,+render-state,+input-encode,+selection,+formatter,+grid-introspection";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=ZIG");
    println!("cargo:rerun-if-env-changed=KELPIE_LIBGHOSTTY_DIR");
    if env::var_os("CARGO_FEATURE_VT").is_none() {
        return;
    }

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let unpacked = env::var_os("KELPIE_LIBGHOSTTY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest.join("../../third_party/libghostty-vt"));
    let source = unpacked.join(format!("libghostty-vt-{VERSION}"));
    let deps = unpacked.join(format!("libghostty-vt-{VERSION}-deps"));
    if !source.join("LIB_VERSION").is_file() || !deps.is_dir() {
        panic!(
            "libghostty-vt {VERSION} not found in {}; run scripts/fetch-libghostty-vt.sh",
            unpacked.display()
        );
    }
    println!(
        "cargo:rerun-if-changed={}",
        source.join("LIB_VERSION").display()
    );

    let target = env::var("TARGET").unwrap();
    let zig_target =
        zig_target(&target).unwrap_or_else(|| panic!("no libghostty-vt build for target {target}"));
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let prefix = out.join("libghostty-vt");
    // Zig 0.17 needs a fresh global cache next to `--system` (PACKAGING-LIBGHOSTTY.md).
    let cache = out.join("zig-cache");
    let _ = std::fs::remove_dir_all(&cache);

    let zig = env::var_os("ZIG").unwrap_or_else(|| "zig".into());
    let mut command = Command::new(&zig);
    command
        .current_dir(&source)
        .env("ZIG_GLOBAL_CACHE_DIR", &cache)
        .arg("build")
        .arg("--prefix")
        .arg(&prefix)
        .arg("--system")
        .arg(&deps)
        .arg("-Doptimize=ReleaseFast")
        .arg("-Dcpu=baseline")
        .arg(format!("-Dtarget={zig_target}"))
        .arg(format!("-Dvt-features={FEATURES}"));
    if target.contains("android") {
        let ndk = env::var_os("ANDROID_NDK_HOME")
            .or_else(|| env::var_os("ANDROID_NDK_ROOT"))
            .expect("ANDROID_NDK_HOME must name the NDK for Android builds");
        command.env("ANDROID_NDK_HOME", ndk);
    }
    let status = command.status().unwrap_or_else(|e| {
        panic!(
            "cannot run Zig ({}): {e}; install Zig 0.17.x or set ZIG",
            Path::new(&zig).display()
        )
    });
    assert!(status.success(), "building libghostty-vt failed ({status})");

    println!(
        "cargo:rustc-link-search=native={}",
        prefix.join("lib").display()
    );
    println!("cargo:rustc-link-lib=static=ghostty-vt");
}

/// Zig's name for a Rust target.
fn zig_target(rust: &str) -> Option<&'static str> {
    Some(match rust {
        "aarch64-linux-android" => "aarch64-linux-android",
        "x86_64-linux-android" => "x86_64-linux-android",
        "armv7-linux-androideabi" => "arm-linux-androideabi",
        "aarch64-apple-darwin" => "aarch64-macos",
        "x86_64-apple-darwin" => "x86_64-macos",
        "aarch64-unknown-linux-gnu" => "aarch64-linux-gnu",
        "x86_64-unknown-linux-gnu" => "x86_64-linux-gnu",
        _ => return None,
    })
}
