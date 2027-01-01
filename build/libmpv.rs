//! Gets libmpv for the build. mpv is a C library: the `libmpv2` crate only
//! declares its functions, so a compiled libmpv has to be there to link to
//! and to ship. A pinned build is downloaded into `third_party/mpv` the first
//! time, checked against its SHA-256, and reused after that.
//!
//! `MPV_LIB_DIR` points at a libmpv of your own instead (nothing is
//! downloaded): `libmpv-2.dll` and `mpv.lib` on Windows, `libmpv.dylib` and
//! the dylibs it needs on macOS. A Windows download also leaves
//! `LICENSE.LGPL` in the folder, to ship next to the DLL.

use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

/// A libmpv build: where to get it, and what it must hash to.
pub struct Pinned {
    pub url: &'static str,
    pub sha256: &'static str,
    unpack: fn(&[u8], &Path) -> Result<(), String>,
}

/// libmpv for Windows x86_64, built by the VladyslavSan/mpv fork (mpv 0.42,
/// LGPL-2.1).
pub const WINDOWS: Pinned = Pinned {
    url: "https://github.com/VladyslavSan/mpv/releases/download/vp-v0.42.0-3/libmpv-vp-v0.42.0-3-windows-x86_64.zip",
    sha256: "7a3878f37284f8887bc00e8238a97dfbdde6f49566f423b4150d628e89a5215c",
    unpack: unpack_windows,
};

/// libmpv for macOS, built by the VladyslavSan/mpv fork (mpv 0.42, LGPL):
/// arm64 (Apple Silicon) dylibs with OpenGL rendering and
/// VideoToolbox decoding, all using @rpath, plus the licenses.
pub const MACOS: Pinned = Pinned {
    url: "https://github.com/VladyslavSan/mpv/releases/download/vp-v0.42.0-3/libmpv-vp-v0.42.0-3-macos-arm64.tar.gz",
    sha256: "1658a9ebfa8d534f470ae692796b2ad4c3ea303c4e1246026534511b0f6fe3ec",
    unpack: unpack_macos,
};

/// Written last, so a folder without it (or with an older pin) is fetched
/// again.
const STAMP: &str = ".pinned";

/// The folder holding libmpv: `MPV_LIB_DIR`, or `dir` with `pinned` in it.
pub fn find_or_fetch(pinned: &Pinned, dir: &Path) -> Result<PathBuf, String> {
    println!("cargo:rerun-if-env-changed=MPV_LIB_DIR");
    if let Some(own) = std::env::var_os("MPV_LIB_DIR") {
        return Ok(PathBuf::from(own));
    }
    let stamp = dir.join(STAMP);
    println!("cargo:rerun-if-changed={}", stamp.display());
    if fs::read_to_string(&stamp).is_ok_and(|s| s.trim() == pinned.sha256) {
        return Ok(dir.to_path_buf());
    }
    fetch(pinned, dir)?;
    Ok(dir.to_path_buf())
}

/// Downloads and unpacks `pinned` into `dir`, replacing what was there.
pub fn fetch(pinned: &Pinned, dir: &Path) -> Result<(), String> {
    println!(
        "cargo:warning=Downloading libmpv (first build only): {}",
        pinned.url
    );
    let archive = download(pinned)?;
    // Unpacked beside it and swapped in, so an interrupted build never
    // leaves half a library behind.
    let partial = dir.with_extension(format!("partial-{}", std::process::id()));
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir_all(&partial).map_err(|e| format!("creating {}: {e}", partial.display()))?;
    let unpacked = (pinned.unpack)(&archive, &partial)
        .and_then(|()| {
            fs::write(partial.join(STAMP), pinned.sha256).map_err(|e| format!("stamp: {e}"))
        })
        .and_then(|()| {
            let _ = fs::remove_dir_all(dir);
            fs::rename(&partial, dir).map_err(|e| format!("moving into {}: {e}", dir.display()))
        });
    if unpacked.is_err() {
        let _ = fs::remove_dir_all(&partial);
    }
    unpacked
}

fn download(pinned: &Pinned) -> Result<Vec<u8>, String> {
    let failed = |e: &dyn std::fmt::Display| {
        format!(
            "downloading libmpv from {} failed: {e}\n\
             Without internet, set MPV_LIB_DIR to a folder with libmpv in it.",
            pinned.url
        )
    };
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(600)))
        .build()
        .into();
    let mut response = agent.get(pinned.url).call().map_err(|e| failed(&e))?;
    let bytes = response
        .body_mut()
        .with_config()
        .limit(1 << 30)
        .read_to_vec()
        .map_err(|e| failed(&e))?;
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    if sha256 != pinned.sha256 {
        return Err(format!(
            "libmpv from {} isn't the pinned build (SHA-256 {sha256}, expected {})",
            pinned.url, pinned.sha256
        ));
    }
    Ok(bytes)
}

/// The .zip has libmpv-2.dll and the license at its top level, but no
/// import library the MSVC linker can use (libmpv.dll.a is for MinGW):
/// that's made from the DLL's exports with Visual Studio's lib.exe.
fn unpack_windows(archive: &[u8], dir: &Path) -> Result<(), String> {
    extract_zip(archive, dir, &["libmpv-2.dll", "LICENSE.LGPL"])?;
    import_library(&dir.join("libmpv-2.dll"), &dir.join("mpv.lib"))
}

/// Writes the top-level entries `names` of the .zip into `dir`. A missing
/// entry, or one that doesn't unpack (its checksum is verified), is an error.
pub fn extract_zip(archive: &[u8], dir: &Path, names: &[&str]) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive))
        .map_err(|e| format!("libmpv's .zip can't be read: {e}"))?;
    for name in names {
        let mut entry = zip
            .by_name(name)
            .map_err(|e| format!("{name} isn't in libmpv's .zip: {e}"))?;
        let path = dir.join(name);
        let mut file =
            fs::File::create(&path).map_err(|e| format!("creating {}: {e}", path.display()))?;
        io::copy(&mut entry, &mut file).map_err(|e| format!("unpacking {name}: {e}"))?;
    }
    Ok(())
}

/// Writes `lib`, the import library for `dll`'s `mpv_*` functions.
fn import_library(dll: &Path, lib: &Path) -> Result<(), String> {
    use object::Object;
    let data = fs::read(dll).map_err(|e| format!("reading {}: {e}", dll.display()))?;
    let file = object::File::parse(&*data).map_err(|e| format!("reading libmpv-2.dll: {e}"))?;
    let exports = file
        .exports()
        .map_err(|e| format!("reading libmpv-2.dll's exports: {e}"))?;
    let mut def = String::from("LIBRARY libmpv-2.dll\nEXPORTS\n");
    for export in exports {
        if let Ok(name) = std::str::from_utf8(export.name())
            && name.starts_with("mpv_")
        {
            def.push_str(name);
            def.push('\n');
        }
    }
    let def_path = lib.with_extension("def");
    fs::write(&def_path, def).map_err(|e| format!("writing {}: {e}", def_path.display()))?;
    let target = std::env::var("TARGET").unwrap_or_else(|_| "x86_64-pc-windows-msvc".into());
    let tool = cc::windows_registry::find_tool(&target, "lib.exe")
        .ok_or("Visual Studio's lib.exe wasn't found (install the C++ build tools)")?;
    let status = tool
        .to_command()
        .arg("/nologo")
        .arg("/machine:x64")
        .arg(format!("/def:{}", def_path.display()))
        .arg(format!("/out:{}", lib.display()))
        .status()
        .map_err(|e| format!("running lib.exe: {e}"))?;
    let _ = fs::remove_file(&def_path);
    let _ = fs::remove_file(lib.with_extension("exp"));
    if !status.success() {
        return Err(format!("lib.exe failed ({status})"));
    }
    Ok(())
}

/// The .tar.gz has one folder with the dylibs (real files, no symlinks) and
/// `licenses/<component>/...`; the dylibs go into `dir`, the licenses into
/// `dir/licenses`.
fn unpack_macos(archive: &[u8], dir: &Path) -> Result<(), String> {
    use std::path::Component;
    let failed = |e: io::Error| format!("unpacking libmpv: {e}");
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in tar.entries().map_err(failed)? {
        let mut entry = entry.map_err(failed)?;
        let path = entry.path().map_err(failed)?.into_owned();
        let kind = entry.header().entry_type();
        if matches!(kind, tar::EntryType::Symlink | tar::EntryType::Link) {
            return Err(format!(
                "libmpv's archive has a link ({}); it should hold only real files",
                path.display()
            ));
        }
        // macOS's tar stores extended attributes as `._name` files beside
        // the real ones; they aren't libraries.
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("._"))
        {
            continue;
        }
        // Without the top folder.
        let parts: Vec<_> = path.components().skip(1).collect();
        let Some(Component::Normal(first)) = parts.first() else {
            continue;
        };
        let target = if parts.len() == 1 && first.to_string_lossy().ends_with(".dylib") {
            dir.join(first)
        } else if *first == "licenses" {
            if parts.iter().any(|c| !matches!(c, Component::Normal(_))) {
                return Err(format!(
                    "unexpected path in libmpv's archive: {}",
                    path.display()
                ));
            }
            dir.join(parts.iter().collect::<PathBuf>())
        } else {
            continue;
        };
        match kind {
            tar::EntryType::Directory => fs::create_dir_all(&target).map_err(failed)?,
            tar::EntryType::Regular => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(failed)?;
                }
                let mut file = fs::File::create(&target).map_err(failed)?;
                io::copy(&mut entry, &mut file).map_err(failed)?;
            }
            _ => {}
        }
    }
    if !dir.join("libmpv.dylib").exists() {
        return Err("libmpv.dylib isn't in the archive".into());
    }
    Ok(())
}
