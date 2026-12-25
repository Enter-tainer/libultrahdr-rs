use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let file_name = entry.file_name();
        if file_name.to_str() == Some(".git") {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(file_name);
        if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
        } else if file_type.is_symlink() {
            let target = fs::read_link(&src_path)?;
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&target, &dst_path)?;
            }
            #[cfg(windows)]
            {
                if target.is_dir() {
                    std::os::windows::fs::symlink_dir(&target, &dst_path)?;
                } else {
                    std::os::windows::fs::symlink_file(&target, &dst_path)?;
                }
            }
        }
    }
    Ok(())
}

fn wasi_toolchain() -> Option<(PathBuf, PathBuf)> {
    let target = env::var("TARGET").ok()?;
    if !target.contains("wasm32-wasi") {
        return None;
    }

    let prefix = env::var("WASI_SDK_PREFIX")
        .or_else(|_| env::var("WASI_SDK_PATH"))
        .unwrap_or_else(|_| "/opt/wasi-sdk".to_string());
    let env_toolchain = env::var_os("WASI_SDK_TOOLCHAIN_FILE").map(PathBuf::from);
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let toolchain = env_toolchain.unwrap_or_else(|| {
        let name = if target.contains("wasip1") || target_env == "p1" {
            "wasi-sdk-p1.cmake"
        } else {
            "wasi-sdk.cmake"
        };
        PathBuf::from(&prefix).join("share/cmake").join(name)
    });
    Some((toolchain, PathBuf::from(prefix)))
}

fn locate_src_dir(manifest_dir: &Path) -> PathBuf {
    if let Ok(env) = env::var("ULTRAHDR_SRC_DIR") {
        return PathBuf::from(env);
    }

    let submodule_path = manifest_dir.join("libultrahdr");
    if submodule_path.join("CMakeLists.txt").is_file() {
        return submodule_path;
    }

    let workspace_root = manifest_dir
        .parent()
        .expect("ultrahdr-sys has no parent dir");

    let submodule_path = workspace_root.join("libultrahdr");
    if submodule_path.join("CMakeLists.txt").is_file() {
        return submodule_path;
    }

    // Fallback: sibling checkout (old layout).
    workspace_root
        .parent()
        .expect("workspace has no parent dir")
        .join("libultrahdr")
}

fn apply_patch_once(src_dir: &Path, patch_path: &Path) {
    if !patch_path.is_file() {
        return;
    }

    let patch_str = patch_path
        .to_str()
        .expect("patch path contains non-UTF8 characters");

    // If patch applies in reverse, assume already applied.
    // NOTE: `git apply` doesn't work on crates.io source tarballs (no `.git`), so we use `patch`.
    // `patch -R` may auto-detect and ignore `-R`, so we add `--force` to make the exit status reliable.
    let reverse_ok = Command::new("patch")
        .current_dir(src_dir)
        .args(["-p1", "--dry-run", "--batch", "--silent", "--force", "-R"])
        .args(["-i", patch_str])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false);
    if reverse_ok {
        return;
    }

    let dry_run = Command::new("patch")
        .current_dir(src_dir)
        .args(["-p1", "--dry-run", "--batch", "--silent", "--forward"])
        .args(["-i", patch_str])
        .status()
        .expect("failed to execute patch (is `patch` installed?)");
    if !dry_run.success() {
        panic!(
            "failed to apply patch {} in {} (dry-run); set ULTRAHDR_SKIP_PATCHES=1 to bypass",
            patch_path.display(),
            src_dir.display()
        );
    }

    let status = Command::new("patch")
        .current_dir(src_dir)
        .args(["-p1", "--batch", "--silent", "--forward"])
        .args(["-i", patch_str])
        .status()
        .expect("failed to execute patch (is `patch` installed?)");
    if !status.success() {
        panic!(
            "failed to apply patch {} in {}",
            patch_path.display(),
            src_dir.display()
        );
    }
}

fn apply_local_patches(manifest_dir: &Path, src_dir: &Path) {
    if env::var("ULTRAHDR_SKIP_PATCHES").is_ok() {
        return;
    }
    apply_patch_once(
        src_dir,
        &manifest_dir.join("patches/libultrahdr-no-threads.patch"),
    );
}

fn prepare_src_dir(manifest_dir: &Path, src_dir: &Path, out_dir: &Path) -> PathBuf {
    let work_src = out_dir.join("libultrahdr-src");
    let _ = fs::remove_dir_all(out_dir.join("build"));
    let _ = fs::remove_dir_all(&work_src);
    copy_dir_recursive(src_dir, &work_src).expect("failed to copy libultrahdr sources");
    // Normalize the line endings of the files `patches/` touches to LF. The
    // upstream v2.0+ tree carries a few CRLF lines; embed them byte-for-byte in
    // the patch and Strawberry's old `patch.exe` (used on Windows CI) chokes,
    // and `git apply` on any platform is line-ending strict. Normalizing keeps
    // the patch portable across git configs (core.autocrlf) and patch tools.
    for rel in ["CMakeLists.txt", "lib/src/jpegr.cpp"] {
        let p = work_src.join(rel);
        if let Ok(contents) = fs::read(&p) {
            let text = String::from_utf8_lossy(&contents);
            let normalized = text.replace("\r\n", "\n");
            if normalized.as_bytes() != contents.as_slice() {
                let _ = fs::write(&p, normalized.as_bytes());
            }
        }
    }
    apply_local_patches(manifest_dir, &work_src);
    work_src
}

fn is_wasm_target(target: &str) -> bool {
    target.starts_with("wasm32-")
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let source_dir = locate_src_dir(&manifest_dir);
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));

    // docs.rs builds in a sandboxed environment without network access.
    // Skip the full CMake build and only generate bindings for documentation.
    if env::var("DOCS_RS").is_ok() {
        println!("cargo:warning=Building for docs.rs: skipping CMake build");
        let bindings = bindgen::Builder::default()
            .header(source_dir.join("ultrahdr_api.h").to_string_lossy())
            .clang_arg(format!("-I{}", source_dir.display()))
            .rustified_enum("uhdr_.*")
            .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
            .layout_tests(false)
            .allowlist_function("uhdr_.*")
            // `is_uhdr_image` does not carry the `uhdr_` prefix, allowlist it explicitly.
            .allowlist_function("is_uhdr_image")
            .allowlist_type("uhdr_.*")
            .allowlist_var("UHDR_.*")
            .generate()
            .expect("bindgen failed");
        bindings
            .write_to_file(out_dir.join("bindings.rs"))
            .expect("failed to write bindings");
        return;
    }

    if !source_dir.join("CMakeLists.txt").is_file() {
        panic!(
            "Could not find libultrahdr sources; set ULTRAHDR_SRC_DIR (current: {})",
            source_dir.display()
        );
    }

    let patch_path = manifest_dir.join("patches/libultrahdr-no-threads.patch");
    println!("cargo:rerun-if-env-changed=ULTRAHDR_SRC_DIR");
    println!("cargo:rerun-if-env-changed=ULTRAHDR_SKIP_PATCHES");
    println!("cargo:rerun-if-env-changed=WASI_SDK_PREFIX");
    println!("cargo:rerun-if-env-changed=WASI_SDK_PATH");
    println!("cargo:rerun-if-env-changed=WASI_SDK_TOOLCHAIN_FILE");
    println!(
        "cargo:rerun-if-changed={}",
        source_dir.join("ultrahdr_api.h").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        source_dir.join("CMakeLists.txt").display()
    );
    println!("cargo:rerun-if-changed={}", patch_path.display());

    let src_dir = prepare_src_dir(&manifest_dir, &source_dir, &out_dir);

    // CMake's FetchContent (libheif, libsmpte2094-50) runs a *nested* `cargo
    // build` on upstream's bundled Rust crates. When the outer build is
    // `cargo clippy`, those nested builds inherit clippy's driver and fail on
    // upstream lints enabled by `-D warnings`. Rebuild them with plain rustc by
    // stripping clippy-only env vars for the C/CMake process.
    for var in [
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_ENCODED_RUSTFLAGS",
        "CLIPPY_ARGS",
    ] {
        // SAFETY: removing vars from the process env is safe here; a build
        // script does not spawn threads that would race on the env (and the
        // cmake crate already spawns the child process separately).
        unsafe { env::remove_var(var) };
    }

    let target = env::var("TARGET").expect("TARGET");
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let is_wasm = is_wasm_target(&target);
    let wasi = wasi_toolchain();

    let mut cfg = cmake::Config::new(&src_dir);
    cfg.profile("Release");

    // Optimize the wasm C/C++ side (libjpeg-turbo and libultrahdr) with -O3,
    // -msimd128 (supported by all modern browsers), and -flto so rust-lld can
    // run cross-function optimizations and GC unreachable code at link time.
    // Measured vs -Oz -flto: ~15% faster bake at ~+58 KB gzipped wasm size
    // (-O3 alone without -msimd128 was actually slightly slower than -Oz).
    // Override CMAKE_*_FLAGS_RELEASE so CMake's default Release flags do not
    // replace these settings.
    if is_wasm {
        cfg.cflag("-O3");
        cfg.cxxflag("-O3");
        cfg.cflag("-msimd128");
        cfg.cxxflag("-msimd128");
        cfg.cflag("-flto");
        cfg.cxxflag("-flto");
        // wasi-sdk >= 22 defaults C++ to wasm exception handling, which emits the `exnref` and
        // `try_table` instructions that browsers cannot run yet (and which the WASI shim used by
        // the web demo does not model). libultrahdr never throws, so build the C++ side without
        // exceptions and link the matching `noeh` libc++ instead; see the link section below.
        cfg.cxxflag("-fno-exceptions");
        cfg.define("CMAKE_C_FLAGS_RELEASE", "-O3 -msimd128 -flto -DNDEBUG");
        cfg.define(
            "CMAKE_CXX_FLAGS_RELEASE",
            "-O3 -msimd128 -flto -fno-exceptions -DNDEBUG",
        );
    }
    if let Some((toolchain, prefix)) = &wasi {
        if !toolchain.is_file() {
            panic!(
                "WASI CMake toolchain file not found: {}",
                toolchain.display()
            );
        }
        cfg.define(
            "CMAKE_TOOLCHAIN_FILE",
            toolchain
                .to_str()
                .expect("toolchain path contains non-UTF8 characters"),
        );
        cfg.define(
            "WASI_SDK_PREFIX",
            prefix
                .to_str()
                .expect("WASI_SDK_PREFIX contains non-UTF8 characters"),
        );
        cfg.define("CMAKE_TRY_COMPILE_TARGET_TYPE", "STATIC_LIBRARY");
        cfg.define("CMAKE_SYSTEM_NAME", "WASI");
        cfg.define("CMAKE_SYSTEM_PROCESSOR", "wasm32");
    }
    if is_wasm && cfg!(feature = "shared") {
        panic!("shared linking is not supported for wasm32 targets");
    }
    if is_wasm && cfg!(feature = "gles") {
        panic!("gles feature is not supported for wasm32 targets");
    }

    let build_shared = cfg!(feature = "shared") && !is_wasm;
    let disable_threads = cfg!(feature = "no-threads") || is_wasm;

    cfg.define("UHDR_BUILD_EXAMPLES", "OFF");
    cfg.define("UHDR_BUILD_TESTS", "OFF");
    cfg.define("UHDR_BUILD_BENCHMARK", "OFF");
    cfg.define("UHDR_BUILD_FUZZERS", "OFF");
    cfg.define("UHDR_BUILD_JAVA", "OFF");
    cfg.define("UHDR_ENABLE_INSTALL", "OFF");
    cfg.define(
        "UHDR_BUILD_DEPS",
        if cfg!(feature = "vendored") {
            "ON"
        } else {
            "OFF"
        },
    );
    cfg.define("BUILD_SHARED_LIBS", if build_shared { "ON" } else { "OFF" });

    if cfg!(feature = "gles") {
        cfg.define("UHDR_ENABLE_GLES", "ON");
    }
    // HEIF/HEIC and AVIF are deliberately unsupported: upstream's `UHDR_ENABLE_HEIF` pulls in
    // libheif (LGPL-3.0), which cannot be statically linked into this crate's Apache-2.0 artifacts
    // in a redistributable way. Upstream defaults the switch to ON, so it has to be turned off
    // explicitly - leaving it alone would fetch and build libheif for every vendored build.
    cfg.define("UHDR_ENABLE_HEIF", "OFF");
    // Control SMPTE ST 2094-50 (AGTM) dynamic metadata support. This is only
    // built when `vendored` is enabled upstream (FetchContent clones
    // webmproject/libsmpte2094-50 v0.1.4); with UHDR_BUILD_DEPS=OFF it is
    // skipped with a warning and disabled.
    cfg.define(
        "UHDR_ENABLE_SMPTE2094_50",
        if cfg!(feature = "smpte2094-50") {
            "ON"
        } else {
            "OFF"
        },
    );
    // Control ISO 21496-1 metadata emission via feature flag (default ON).
    cfg.define(
        "UHDR_WRITE_ISO",
        if cfg!(feature = "iso21496") {
            "ON"
        } else {
            "OFF"
        },
    );
    // Control XMP gain map metadata emission via feature flag (default ON).
    cfg.define(
        "UHDR_WRITE_XMP",
        if cfg!(feature = "xmp") { "ON" } else { "OFF" },
    );
    if disable_threads {
        cfg.define("UHDR_DISABLE_THREADS", "ON");
    }
    if cfg!(feature = "jpeg-max-dimension") {
        // Use libjpeg-turbo's hardcoded JPEG_MAX_DIMENSION (65500).
        cfg.define("UHDR_MAX_DIMENSION", "65500");
    }

    // Build only the main library target; install target is disabled upstream.
    let cmake_target = if target_env == "msvc" && !build_shared {
        "uhdr-static"
    } else {
        "uhdr"
    };
    cfg.build_target(cmake_target);

    let dst = cfg.build();
    // Link search paths (CMake binary dir holds libs when install is disabled).
    println!("cargo:rustc-link-search=native={}/lib", dst.display());
    println!("cargo:rustc-link-search=native={}/lib64", dst.display());
    println!("cargo:rustc-link-search=native={}/build", dst.display());
    if target_env == "msvc" {
        println!(
            "cargo:rustc-link-search=native={}/build/Release",
            dst.display()
        );
        println!(
            "cargo:rustc-link-search=native={}/build/Debug",
            dst.display()
        );
    }

    if cfg!(feature = "vendored") {
        println!(
            "cargo:rustc-link-search=native={}/build/turbojpeg/src/turbojpeg-build",
            dst.display()
        );
        if target_env == "msvc" {
            println!(
                "cargo:rustc-link-search=native={}/build/turbojpeg/src/turbojpeg-build/Release",
                dst.display()
            );
            println!(
                "cargo:rustc-link-search=native={}/build/turbojpeg/src/turbojpeg-build/Debug",
                dst.display()
            );
        }
        let jpeg_name = if target_env == "msvc" {
            "jpeg-static"
        } else {
            "jpeg"
        };
        println!("cargo:rustc-link-lib=static={}", jpeg_name);
    } else {
        println!("cargo:rustc-link-lib=jpeg");
    }

    // FetchContent build only runs when `vendored` (UHDR_BUILD_DEPS=ON) is set;
    // without it upstream warns and disables SMPTE, so don't emit a bogus -l.
    if cfg!(feature = "smpte2094-50") && cfg!(feature = "vendored") {
        // FetchContent defaults to <dst>/build/_deps/libsmpte2094_50-build.
        println!(
            "cargo:rustc-link-search=native={}/build/_deps/libsmpte2094_50-build",
            dst.display()
        );
        println!("cargo:rustc-link-lib=static=smpte2094_50_utils");
    }

    let link_name = if target_env == "msvc" && !build_shared {
        "uhdr-static"
    } else {
        "uhdr"
    };
    let link_kind = if build_shared { "dylib" } else { "static" };
    println!("cargo:rustc-link-lib={}={}", link_kind, link_name);
    if target_env != "msvc" {
        if is_wasm {
            if let Some((_, prefix)) = &wasi {
                let sysroot_lib = prefix.join("share/wasi-sysroot/lib/wasm32-wasip1");
                println!("cargo:rustc-link-search=native={}", sysroot_lib.display());
                // wasi-sdk >= 22 ships libc++ in `eh` (wasm exception handling) and `noeh`
                // (exceptions disabled) variants instead of directly in the sysroot library
                // directory. The C++ driver would pick one automatically, but the Rust link
                // invokes wasm-ld itself, so add it explicitly. `noeh` matches the
                // `-fno-exceptions` build above; older sysroots keep libc++ in the base directory,
                // which is already on the search path.
                for variant in ["noeh", "eh"] {
                    let candidate = sysroot_lib.join(variant);
                    if candidate.join("libc++.a").is_file() {
                        println!("cargo:rustc-link-search=native={}", candidate.display());
                        break;
                    }
                }
                println!("cargo:rustc-link-lib=static=c++");
                println!("cargo:rustc-link-lib=static=c++abi");
                println!("cargo:rustc-link-lib=static=setjmp");
            }
        } else {
            let cxx_stdlib = if target_os == "macos" {
                "c++"
            } else {
                "stdc++"
            };
            println!("cargo:rustc-link-lib={}", cxx_stdlib);
        }
    }

    let bindgen_target = if is_wasm {
        "i686-unknown-linux-gnu"
    } else {
        target.as_str()
    };

    let mut bindings = bindgen::Builder::default()
        .header(source_dir.join("ultrahdr_api.h").to_string_lossy())
        .clang_arg(format!("-I{}", source_dir.display()))
        .rustified_enum("uhdr_.*")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .layout_tests(false)
        .clang_arg(format!("--target={}", bindgen_target));
    if !is_wasm {
        bindings = bindings
            .allowlist_function("uhdr_.*")
            // `is_uhdr_image` does not carry the `uhdr_` prefix, allowlist it explicitly.
            .allowlist_function("is_uhdr_image")
            .allowlist_type("uhdr_.*")
            .allowlist_var("UHDR_.*");
    }
    if !is_wasm && let Some((_, prefix)) = &wasi {
        bindings = bindings.clang_arg(format!("--sysroot={}/share/wasi-sysroot", prefix.display()));
    }
    let bindings = bindings.generate().expect("bindgen failed");

    let bindings_path = out_dir.join("bindings.rs");
    bindings
        .write_to_file(&bindings_path)
        .expect("failed to write bindings");
    if is_wasm && let Ok(content) = fs::read_to_string(&bindings_path) {
        let fn_count = content.matches("pub fn ").count();
        if fn_count == 0 {
            println!("cargo:warning=bindgen generated 0 functions for wasm target");
        }
    }
}
