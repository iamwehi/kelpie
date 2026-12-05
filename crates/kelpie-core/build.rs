//! With the `vt` feature: builds libghostty-vt (`docs/VERIFY.md` §3) with Zig from the release
//! unpacked by `scripts/fetch-libghostty-vt.sh`, and links it statically. Never touches the
//! network.
//!
//! The library is built once per target and kept in a cache directory, keyed by everything that
//! goes into it (libghostty-vt version, features, Zig version, target, and the NDK for Android). It
//! is always built `ReleaseFast`, so debug and release builds of kelpie-core share it, and a
//! `cargo clean` of the Rust side need not rebuild it.
//!
//! - `ZIG`: the Zig 0.17.x binary (default: `zig` on `PATH`).
//! - `KELPIE_LIBGHOSTTY_DIR`: where the release was unpacked (default:
//!   `third_party/libghostty-vt` in the workspace).
//! - `KELPIE_LIBGHOSTTY_CACHE`: where built libraries are kept (default: `libghostty-vt` in the
//!   Cargo target directory).
//! - Android targets need `ANDROID_NDK_HOME` (cargo-ndk and the Gradle build set it).

use std::{
    env,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const VERSION: &str = "1.0.2";
/// Only what the terminal uses (VERIFY §3), plus `grid-introspection` for `ghostty_cell_get`
/// (a cell's width).
const FEATURES: &str = "-all,+render-state,+input-encode,+selection,+formatter,+grid-introspection";
/// Zig build options; part of the cache key with `FEATURES`.
const OPTIONS: [&str; 2] = ["-Doptimize=ReleaseFast", "-Dcpu=baseline"];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=ZIG");
    println!("cargo:rerun-if-env-changed=KELPIE_LIBGHOSTTY_DIR");
    println!("cargo:rerun-if-env-changed=KELPIE_LIBGHOSTTY_CACHE");
    if env::var_os("CARGO_FEATURE_VT").is_none() {
        return;
    }

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let workspace = manifest.join("../..");
    let unpacked = env::var_os("KELPIE_LIBGHOSTTY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace.join("third_party/libghostty-vt"));
    let source = unpacked.join(format!("libghostty-vt-{VERSION}"));
    let deps = unpacked.join(format!("libghostty-vt-{VERSION}-deps"));

    let target = env::var("TARGET").unwrap();
    let zig_target =
        zig_target(&target).unwrap_or_else(|| panic!("no libghostty-vt build for target {target}"));
    let zig = env::var_os("ZIG").unwrap_or_else(|| "zig".into());
    let ndk = target.contains("android").then(|| {
        env::var_os("ANDROID_NDK_HOME")
            .or_else(|| env::var_os("ANDROID_NDK_ROOT"))
            .map(PathBuf::from)
            .expect("ANDROID_NDK_HOME must name the NDK for Android builds")
    });

    let cache_root = env::var_os("KELPIE_LIBGHOSTTY_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| workspace.join("target"))
                .join("libghostty-vt")
        });
    let key = cache_key(zig_target, &zig_version(&zig), ndk.as_deref());
    let cached = cache_root.join(&key);
    let lib = cached.join("lib");
    println!("cargo:rerun-if-changed={}", lib.display());
    println!(
        "cargo:rerun-if-changed={}",
        source.join("LIB_VERSION").display()
    );

    if !lib.join("libghostty-vt.a").is_file() {
        if !source.join("LIB_VERSION").is_file() || !deps.is_dir() {
            panic!(
                "libghostty-vt {VERSION} not found in {}; run scripts/fetch-libghostty-vt.sh",
                unpacked.display()
            );
        }
        fs::create_dir_all(&cache_root).unwrap_or_else(|e| {
            panic!("cannot create {}: {e}", cache_root.display());
        });
        let out = PathBuf::from(env::var("OUT_DIR").unwrap());
        let prefix = out.join("libghostty-vt");
        let _ = fs::remove_dir_all(&prefix);
        build(
            &zig,
            &source,
            &deps,
            zig_target,
            ndk.as_deref(),
            &prefix,
            &out,
        );

        // Keep only the static library: ld64 prefers a .dylib it finds in the same directory,
        // which would leave binaries needing libghostty-vt at run time.
        // Stage it next to the final directory and rename it into place, so a concurrent build
        // (Gradle runs the debug and release variants at once) never sees half a library.
        let staging = cache_root.join(format!("{key}.tmp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(staging.join("lib")).unwrap();
        fs::copy(
            prefix.join("lib/libghostty-vt.a"),
            staging.join("lib/libghostty-vt.a"),
        )
        .expect("the Zig build installs lib/libghostty-vt.a");
        if fs::rename(&staging, &cached).is_err() {
            // Another build got there first; theirs is the same library.
            let _ = fs::remove_dir_all(&staging);
            assert!(
                lib.join("libghostty-vt.a").is_file(),
                "cannot move libghostty-vt into {}",
                cached.display()
            );
        }
    }

    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");
}

fn build(
    zig: &OsString,
    source: &Path,
    deps: &Path,
    zig_target: &str,
    ndk: Option<&Path>,
    prefix: &Path,
    out: &Path,
) {
    // Zig 0.17 needs a fresh global cache next to `--system` (PACKAGING-LIBGHOSTTY.md).
    let cache = out.join("zig-cache");
    let _ = fs::remove_dir_all(&cache);

    let mut command = Command::new(zig);
    command
        .current_dir(source)
        .env("ZIG_GLOBAL_CACHE_DIR", &cache)
        // Ghostty's build reads versions from `git describe` when it finds a repository. Ours
        // (around third_party/) is not Ghostty's: a Kelpie tag such as v0.1.0 on HEAD makes it
        // panic ("tagged releases must be in vX.Y.Z format matching build.zig"). Stop git from
        // looking above the unpacked tarball, so it builds as the tarball outside any repository.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env(
            "GIT_CEILING_DIRECTORIES",
            source.parent().expect("the source directory has a parent"),
        )
        .arg("build")
        .arg("--prefix")
        .arg(prefix)
        .arg("--system")
        .arg(deps)
        .args(OPTIONS)
        .arg(format!("-Dtarget={zig_target}"))
        .arg(format!("-Dvt-features={FEATURES}"));
    if let Some(ndk) = ndk {
        command.env("ANDROID_NDK_HOME", ndk);
    }
    let status = command.status().unwrap_or_else(|e| {
        panic!(
            "cannot run Zig ({}): {e}; install Zig 0.17.x or set ZIG",
            Path::new(zig).display()
        )
    });
    assert!(status.success(), "building libghostty-vt failed ({status})");
}

fn zig_version(zig: &OsString) -> String {
    let output = Command::new(zig)
        .arg("version")
        .output()
        .unwrap_or_else(|e| {
            panic!(
                "cannot run Zig ({}): {e}; install Zig 0.17.x or set ZIG",
                Path::new(zig).display()
            )
        });
    assert!(output.status.success(), "`zig version` failed");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A directory name for one build: readable parts, plus a hash of the options and the NDK path.
fn cache_key(zig_target: &str, zig_version: &str, ndk: Option<&Path>) -> String {
    let mut hash = Fnv::default();
    for option in OPTIONS {
        hash.write(option.as_bytes());
    }
    hash.write(FEATURES.as_bytes());
    if let Some(ndk) = ndk {
        hash.write(ndk.as_os_str().as_encoded_bytes());
    }
    format!("{VERSION}-{zig_target}-zig{zig_version}-{:016x}", hash.0)
}

/// FNV-1a: stable across Rust versions, unlike `DefaultHasher`.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
        // Separate fields, so ("ab", "c") and ("a", "bc") differ.
        self.0 ^= 0xff;
        self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
    }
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
