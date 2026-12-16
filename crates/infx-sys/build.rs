use std::{env, path::PathBuf, process::Command};
#[cfg(feature = "build-from-source")]
#[path = "build/toolchain.rs"]
mod toolchain;

fn zig_compiler() -> std::ffi::OsString {
    #[cfg(feature = "build-from-source")]
    {
        toolchain::resolve().into_os_string()
    }
    #[cfg(not(feature = "build-from-source"))]
    {
        unreachable!("source compiler requested without build-from-source")
    }
}

fn main() {
    for name in ["ZIG", "INFX_FX_SOURCE", "INFX_FX_LIB_DIR", "INFX_OFFLINE"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let target = env::var("TARGET").expect("Cargo target");
    let zig_target = match target.as_str() {
        "x86_64-unknown-linux-gnu" => "x86_64-linux-gnu",
        "aarch64-unknown-linux-gnu" => "aarch64-linux-gnu",
        "x86_64-apple-darwin" => "x86_64-macos",
        "aarch64-apple-darwin" => "aarch64-macos",
        "x86_64-pc-windows-msvc" => "x86_64-windows-msvc",
        _ => {
            panic!(
                "INFX supports Linux GNU/macOS on x86_64/aarch64 and Windows MSVC on x86_64; got {target}"
            )
        }
    };
    let library = if let Some(path) = env::var_os("INFX_FX_LIB_DIR") {
        PathBuf::from(path)
    } else if cfg!(feature = "build-from-source") {
        let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
        let custom_source = env::var_os("INFX_FX_SOURCE");
        let source = custom_source
            .clone()
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let bundled = manifest.join("native");
                let checkout = manifest.join("../../vendor/fx");
                if checkout.join("src/c_api_main.zig").is_file() {
                    checkout
                } else {
                    bundled
                }
            })
            .canonicalize()
            .expect("fx sources missing: run git submodule update --init --recursive");
        for entry in [
            "src",
            "build.zig",
            "build.zig.zon",
            "build_test_env.zig",
            "build_cold_blobs.zig",
        ] {
            println!("cargo:rerun-if-changed={}", source.join(entry).display());
        }
        let revision_file = source.join("REVISION");
        let revision = if revision_file.is_file() {
            println!("cargo:rerun-if-changed={}", revision_file.display());
            std::fs::read_to_string(revision_file)
                .expect("read native source revision")
                .trim()
                .to_owned()
        } else {
            let metadata = Command::new("git")
                .current_dir(&source)
                .args(["rev-parse", "HEAD", "--absolute-git-dir"])
                .output()
                .expect("read fx Git metadata");
            assert!(
                metadata.status.success(),
                "fx archive needs a REVISION file"
            );
            let metadata = String::from_utf8(metadata.stdout).expect("UTF-8 Git metadata");
            let mut lines = metadata.lines();
            let revision = lines.next().expect("fx revision").to_owned();
            let git_dir = PathBuf::from(lines.next().expect("fx Git directory"));
            for entry in ["HEAD", "refs", "packed-refs"] {
                println!("cargo:rerun-if-changed={}", git_dir.join(entry).display());
            }
            revision
        };
        assert!(
            revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid fx source revision"
        );
        // The bundled source and the vendor checkout are the fx release the
        // prebuilt libraries come from, by commit (uncommitted edits in the
        // checkout are not seen); INFX_FX_SOURCE may be any fx.
        if custom_source.is_none() {
            let expected: serde_json::Value =
                serde_json::from_str(include_str!("native-release.json"))
                    .expect("pinned native release manifest");
            assert_eq!(
                expected["revision"].as_str(),
                Some(revision.as_str()),
                "fx source revision differs from native-release.json: run `git submodule update` \
                 for the pinned fx, or set INFX_FX_SOURCE to an absolute fx path to build another"
            );
        }
        let zig = zig_compiler();
        let version = Command::new(&zig)
            .arg("version")
            .output()
            .expect("Zig 0.17.1 is required; set ZIG to its executable");
        assert!(
            version.status.success() && String::from_utf8_lossy(&version.stdout).trim() == "0.17.1",
            "INFX requires Zig 0.17.1"
        );
        let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
        let prefix = out.join("native");
        let status = Command::new(zig)
            .current_dir(&source)
            .args([
                "build",
                "libfx",
                "-j1",
                &format!("-Dtarget={zig_target}"),
                &format!("-Dgit-revision={revision}"),
                "--prefix",
            ])
            .arg(&prefix)
            .arg("--cache-dir")
            .arg(out.join("zig-cache"))
            .status()
            .expect("start Zig build");
        assert!(status.success(), "Native fx build failed");
        prefix.join("lib")
    } else if cfg!(feature = "prebuilt") {
        let metadata = format!(
            "DEP_INFX_NATIVE_{}",
            target.replace('-', "_").to_uppercase()
        );
        let expected: serde_json::Value = serde_json::from_str(include_str!("native-release.json"))
            .expect("pinned native release manifest");
        let revision = env::var(format!("{metadata}_REVISION"))
            .expect("native package did not provide its revision");
        assert_eq!(
            expected["revision"].as_str(),
            Some(revision.as_str()),
            "native release revision mismatch"
        );
        let digest = env::var(format!("{metadata}_LIBRARY_SHA256"))
            .expect("native package did not provide its library checksum");
        assert_eq!(
            expected["targets"][&target]["library_sha256"].as_str(),
            Some(digest.as_str()),
            "native library checksum differs from native-release.json"
        );
        PathBuf::from(
            env::var_os(format!("{metadata}_LIB_DIR"))
                .expect("native package did not provide its library directory"),
        )
    } else {
        panic!("Enable prebuilt (the default) or build-from-source");
    };
    let archive = if target.ends_with("windows-msvc") {
        "fx_core.lib"
    } else {
        "libfx_core.a"
    };
    assert!(
        library.join(archive).is_file(),
        "{archive} missing from {}",
        library.display()
    );
    println!("cargo:rerun-if-changed={}", library.join(archive).display());
    println!("cargo:rustc-link-search=native={}", library.display());
    println!("cargo:rustc-link-lib=static=fx_core");
    if target.contains("linux") {
        for lib in ["pthread", "dl", "m"] {
            println!("cargo:rustc-link-lib={lib}");
        }
    } else if target.ends_with("windows-msvc") {
        // A static archive does not propagate Zig's Windows import libraries.
        for lib in ["kernel32", "ntdll", "ws2_32", "crypt32"] {
            println!("cargo:rustc-link-lib={lib}");
        }
    }
}
