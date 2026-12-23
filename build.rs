//! Build script: downloads and stages the bundled MediaInfo dynamic library
//! into `OUT_DIR` so the crate can locate it at runtime via the
//! `RS_MEDIAINFO_BUNDLED_DIR` rustc env var.

fn main() {
    println!("cargo:rerun-if-env-changed=DOCS_RS");
    // docs.rs builds all features without a runtime library or network access.
    #[cfg(feature = "bundled")]
    if std::env::var_os("DOCS_RS").is_none() {
        bundled::stage();
    }
}

#[cfg(feature = "bundled")]
mod bundled {
    use std::collections::HashMap;
    use std::env;
    use std::fs;
    use std::io::{self, Read, Write};
    use std::path::{Path, PathBuf};

    use blake2::{Blake2b512, Digest};
    use tempfile::TempDir;

    const BASE_URL: &str = "https://mediaarea.net/download/binary/libmediainfo0";
    const MEDIAINFO_VERSION: &str = "26.12";
    const LINUX_THIRD_PARTY_LICENSES: &[&str] =
        &["LICENSE.brotli", "LICENSE.curl", "LICENSE.openssl"];

    #[derive(Debug, Clone, Copy)]
    enum Platform {
        Linux,
        MacOs,
        Windows,
    }

    #[derive(Debug, Clone, Copy)]
    enum Arch {
        X86_64,
        Arm64,
        I386,
    }

    type DownloadResult<T> = Result<T, Box<dyn std::error::Error>>;

    pub(super) fn stage() {
        println!("cargo:rerun-if-env-changed=RS_MEDIAINFO_SKIP_DOWNLOAD");
        println!("cargo:rerun-if-env-changed=RS_MEDIAINFO_DOWNLOAD_TIMEOUT");
        println!("cargo:rerun-if-env-changed=RS_MEDIAINFO_CACHE_DIR");

        let target_os =
            env::var("CARGO_CFG_TARGET_OS").unwrap_or_else(|_| env::consts::OS.to_string());
        let target_arch =
            env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_else(|_| env::consts::ARCH.to_string());

        let platform = match parse_platform(&target_os) {
            Ok(platform) => platform,
            Err(err) => {
                println!("cargo:warning=Bundled library disabled: {err}");
                return;
            }
        };

        let arch = match parse_arch(&target_arch) {
            Ok(arch) => arch,
            Err(err) => {
                println!("cargo:warning=Bundled library disabled: {err}");
                return;
            }
        };

        let skip_download = env::var("RS_MEDIAINFO_SKIP_DOWNLOAD")
            .map(|value| is_truthy(&value))
            .unwrap_or(false);

        let out_dir = PathBuf::from(env::var("OUT_DIR").expect("missing OUT_DIR"));
        let cache_dir = env::var("RS_MEDIAINFO_CACHE_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| out_dir.join("mediainfo-cache").join(MEDIAINFO_VERSION));
        let bundled_dir = out_dir.join("mediainfo");

        if !has_cached_bundle(&cache_dir, platform) {
            if skip_download {
                println!(
                    "cargo:warning=Bundled library or license missing; skipping download and falling back to system search"
                );
                return;
            }

            let timeout = env::var("RS_MEDIAINFO_DOWNLOAD_TIMEOUT")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(20);

            if let Err(err) = download_files(platform, arch, &cache_dir, timeout, true) {
                panic!("Failed to download bundled library: {err}");
            }
        }

        fs::create_dir_all(&bundled_dir).expect("failed to create bundled output directory");

        let mut copied_any = false;
        for name in expected_library_names(platform) {
            let source = cache_dir.join(name);
            if source.is_file() {
                let dest = bundled_dir.join(name);
                fs::copy(&source, &dest).expect("failed to copy bundled library");
                copied_any = true;
            }
        }

        if !copied_any {
            panic!(
                "No MediaInfo library files found in {}",
                cache_dir.display()
            );
        }

        // BSD-2-Clause attribution: redistributions in binary form must reproduce
        // MediaInfo's license file alongside the library.
        let mut license_copied = false;
        for name in expected_license_names(platform) {
            let source = cache_dir.join(name);
            if source.is_file() {
                let dest = bundled_dir.join(name);
                fs::copy(&source, &dest).expect("failed to copy bundled license");
                license_copied = true;
            }
        }

        if !license_copied {
            panic!("No MediaInfo license file found in {}", cache_dir.display());
        }

        // Keep the notices bundled with the Linux binary. Manually populated
        // caches for older releases may have only the main license.
        if matches!(platform, Platform::Linux) {
            for name in LINUX_THIRD_PARTY_LICENSES {
                let source = cache_dir.join(name);
                if source.is_file() {
                    fs::copy(source, bundled_dir.join(name))
                        .expect("failed to copy third-party license");
                }
            }
        }

        println!(
            "cargo:rustc-env=RS_MEDIAINFO_BUNDLED_DIR={}",
            bundled_dir.display()
        );
    }

    fn has_cached_bundle(dir: &Path, platform: Platform) -> bool {
        expected_library_names(platform)
            .iter()
            .any(|name| dir.join(name).is_file())
            && expected_license_names(platform)
                .iter()
                .any(|name| dir.join(name).is_file())
    }

    fn is_truthy(value: &str) -> bool {
        matches!(value.trim().to_lowercase().as_str(), "1" | "true" | "yes")
    }

    fn parse_platform(value: &str) -> DownloadResult<Platform> {
        let value = value.to_lowercase();
        match value.as_str() {
            "linux" => Ok(Platform::Linux),
            "macos" | "darwin" => Ok(Platform::MacOs),
            "windows" | "win32" => Ok(Platform::Windows),
            other => Err(format!("unsupported platform: {other}").into()),
        }
    }

    fn parse_arch(value: &str) -> DownloadResult<Arch> {
        let value = value.to_lowercase();
        match value.as_str() {
            "x86_64" => Ok(Arch::X86_64),
            "arm64" | "aarch64" => Ok(Arch::Arm64),
            "i386" | "i686" | "x86" => Ok(Arch::I386),
            other => Err(format!("unsupported arch: {other}").into()),
        }
    }

    fn download_files(
        platform: Platform,
        arch: Arch,
        target_dir: &Path,
        timeout: u64,
        verbose: bool,
    ) -> DownloadResult<HashMap<String, String>> {
        validate_combination(platform, arch)?;
        fs::create_dir_all(target_dir)?;

        let file_name = compressed_file_name(platform, arch)?;
        let url = format!("{}/{}/{}", BASE_URL, MEDIAINFO_VERSION, file_name);
        let expected = expected_hash(platform, arch).ok_or("missing hash for target")?;

        if verbose {
            println!("Downloading MediaInfo library from {url}");
        }

        let temp_dir = TempDir::new()?;
        let archive_path = temp_dir.path().join(&file_name);
        download_to_file(&url, &archive_path, timeout)?;

        let digest = blake2b_hash(&archive_path)?;
        if digest != expected {
            return Err(format!("hash mismatch: expected {expected}, got {digest}").into());
        }

        if verbose {
            println!("Extracting {file_name}");
        }

        let files = unpack_archive(platform, &archive_path, target_dir)?;

        if verbose {
            println!("Extracted files: {files:?}");
        }

        Ok(files)
    }

    fn validate_combination(platform: Platform, arch: Arch) -> DownloadResult<()> {
        match platform {
            Platform::Linux => match arch {
                Arch::X86_64 | Arch::Arm64 => Ok(()),
                Arch::I386 => Err("i386 is not supported for Linux downloads".into()),
            },
            Platform::MacOs => match arch {
                Arch::X86_64 | Arch::Arm64 => Ok(()),
                Arch::I386 => Err("i386 is not supported for macOS downloads".into()),
            },
            Platform::Windows => Ok(()),
        }
    }

    fn compressed_file_name(platform: Platform, arch: Arch) -> DownloadResult<String> {
        let name = match platform {
            Platform::Linux => format!(
                "MediaInfo_DLL_{MEDIAINFO_VERSION}_Lambda_{}.zip",
                arch.archive_suffix()
            ),
            Platform::MacOs => {
                format!("MediaInfo_DLL_{MEDIAINFO_VERSION}_Mac_x86_64+arm64.tar.bz2")
            }
            Platform::Windows => {
                let win_arch = match arch {
                    Arch::X86_64 => "x64",
                    Arch::I386 => "i386",
                    Arch::Arm64 => "ARM64",
                };
                format!("MediaInfo_DLL_{MEDIAINFO_VERSION}_Windows_{win_arch}_WithoutInstaller.zip")
            }
        };

        Ok(name)
    }

    fn expected_hash(platform: Platform, arch: Arch) -> Option<&'static str> {
        match (platform, arch) {
            (Platform::Linux, Arch::X86_64) => Some(
                "39b821176b331f7a724aa99d2b7c7c76644b44305fad5bbd1d26b59975c795dd84da3584bcbc0cda9fd8b116a05e0af8a7c7a44ed2ef60e355df99cca929fce7",
            ),
            (Platform::Linux, Arch::Arm64) => Some(
                "3d5fb504590864ace2d3b87973a8ff4743ec651a58ecb14e7b07a5d0261b5864d0758cbbbb249230d6d7a2cd66208f24f9f5f9bcc672ecb79329c83b5fee5f15",
            ),
            (Platform::MacOs, Arch::X86_64 | Arch::Arm64) => Some(
                "35ece7a000ab1279dfe193ee4303ae4fbd2d619f03325caf6eaff3c48784eeb2da5bd1b0c5f86b8382879b9bc9b58ab9ff229ea43dbdc93181127d2e2d9a49c1",
            ),
            (Platform::Windows, Arch::X86_64) => Some(
                "d8e99923563d516b6d803935adc5286878d736a1d3a223b66c3e149ba5106a21326217d800b20717688582c2ed5f8d35d7d507a2d8c62dec8c81d49dd0f6ed19",
            ),
            (Platform::Windows, Arch::I386) => Some(
                "f18beb7c380fa5a92dc24762bbc305d1539b830eac517d10d4f89695c5febb686879fd692fcde516ff35c486d3c5e928c4b026772e2a333a70a6278122b3f043",
            ),
            (Platform::Windows, Arch::Arm64) => Some(
                "2ea6b3a3f0908101e82995962f87916f3dab41bcb72f3ff65ca330560741a344a1c590c6d9ea05f1f056ae7e363bc989be0ab8f6ad8e694c39d6a696ec40bde9",
            ),
            _ => None,
        }
    }

    fn download_to_file(url: &str, output: &Path, timeout: u64) -> DownloadResult<()> {
        const MAX_ATTEMPTS: u32 = 3;
        let mut last_err: Option<Box<dyn std::error::Error>> = None;

        for attempt in 1..=MAX_ATTEMPTS {
            match try_download(url, output, timeout) {
                Ok(()) => return Ok(()),
                Err(err) => {
                    if attempt < MAX_ATTEMPTS {
                        let delay = 1u64 << attempt;
                        println!(
                            "cargo:warning=Download attempt {attempt}/{MAX_ATTEMPTS} failed: {err}; retrying in {delay}s"
                        );
                        std::thread::sleep(std::time::Duration::from_secs(delay));
                    }
                    last_err = Some(err);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| "unknown download error".into()))
    }

    fn try_download(url: &str, output: &Path, timeout: u64) -> DownloadResult<()> {
        let client = reqwest::blocking::Client::builder()
            .tls_backend_rustls()
            .timeout(std::time::Duration::from_secs(timeout))
            .build()?;
        let mut response = client.get(url).send()?.error_for_status()?;
        let mut file = fs::File::create(output)?;
        let mut buffer = [0u8; 8192];

        loop {
            let read = response.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read])?;
        }

        Ok(())
    }

    fn blake2b_hash(path: &Path) -> io::Result<String> {
        let mut file = fs::File::open(path)?;
        let mut hasher = Blake2b512::new();
        let mut buffer = [0u8; 8192];

        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }

        let digest = hasher.finalize();
        Ok(hex_string(&digest))
    }

    fn unpack_archive(
        platform: Platform,
        archive_path: &Path,
        target_dir: &Path,
    ) -> DownloadResult<HashMap<String, String>> {
        match platform {
            Platform::Linux => unpack_linux_zip(archive_path, target_dir),
            Platform::Windows => unpack_windows_zip(archive_path, target_dir),
            Platform::MacOs => unpack_macos_tar(archive_path, target_dir),
        }
    }

    fn unpack_linux_zip(
        archive_path: &Path,
        target_dir: &Path,
    ) -> DownloadResult<HashMap<String, String>> {
        let file = fs::File::open(archive_path)?;
        let mut archive = zip::ZipArchive::new(file)?;

        let mut files = HashMap::new();
        let license = extract_zip_entry(&mut archive, "LICENSE", target_dir, "LICENSE")?;
        for name in LINUX_THIRD_PARTY_LICENSES {
            extract_zip_entry(&mut archive, name, target_dir, name)?;
        }

        // The 26.12 Lambda ZIP stores the binary at its root. The shorter
        // libmediainfo.so.0 entry is a symlink, so copy the actual ELF file.
        let lib = extract_zip_entry(
            &mut archive,
            "libmediainfo.so.0.0.0",
            target_dir,
            "libmediainfo.so.0",
        )?;

        files.insert("license".to_string(), license);
        files.insert("lib".to_string(), lib);
        Ok(files)
    }

    fn unpack_windows_zip(
        archive_path: &Path,
        target_dir: &Path,
    ) -> DownloadResult<HashMap<String, String>> {
        let file = fs::File::open(archive_path)?;
        let mut archive = zip::ZipArchive::new(file)?;

        let mut files = HashMap::new();
        let license = extract_zip_entry(
            &mut archive,
            "Developers/License.html",
            target_dir,
            "License.html",
        )?;
        let lib = extract_zip_entry(&mut archive, "MediaInfo.dll", target_dir, "MediaInfo.dll")?;

        files.insert("license".to_string(), license);
        files.insert("lib".to_string(), lib);
        Ok(files)
    }

    fn unpack_macos_tar(
        archive_path: &Path,
        target_dir: &Path,
    ) -> DownloadResult<HashMap<String, String>> {
        let file = fs::File::open(archive_path)?;
        let decoder = bzip2::read::BzDecoder::new(file);
        let mut archive = tar::Archive::new(decoder);

        let mut license_path = None;
        let mut lib_path = None;

        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            if path.as_path() == Path::new("MediaInfoLib/License.html") {
                let output_path = target_dir.join("License.html");
                let mut output = fs::File::create(&output_path)?;
                io::copy(&mut entry, &mut output)?;
                license_path = Some(output_path);
            }

            if path.as_path() == Path::new("MediaInfoLib/libmediainfo.0.dylib") {
                let output_path = target_dir.join("libmediainfo.0.dylib");
                let mut output = fs::File::create(&output_path)?;
                io::copy(&mut entry, &mut output)?;
                lib_path = Some(output_path);
            }

            if license_path.is_some() && lib_path.is_some() {
                break;
            }
        }

        let license = license_path.ok_or("license not found in archive")?;
        let lib = lib_path.ok_or("library not found in archive")?;

        let mut files = HashMap::new();
        files.insert(
            "license".to_string(),
            license
                .strip_prefix(target_dir)
                .unwrap_or(&license)
                .display()
                .to_string(),
        );
        files.insert(
            "lib".to_string(),
            lib.strip_prefix(target_dir)
                .unwrap_or(&lib)
                .display()
                .to_string(),
        );

        Ok(files)
    }

    fn extract_zip_entry(
        archive: &mut zip::ZipArchive<fs::File>,
        name: &str,
        target_dir: &Path,
        output_name: &str,
    ) -> DownloadResult<String> {
        let mut entry = archive.by_name(name)?;
        let output_path = target_dir.join(output_name);
        let mut output = fs::File::create(&output_path)?;
        io::copy(&mut entry, &mut output)?;
        Ok(output_path
            .strip_prefix(target_dir)
            .unwrap_or(&output_path)
            .display()
            .to_string())
    }

    fn hex_string(bytes: &[u8]) -> String {
        let mut output = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            output.push_str(&format!("{:02x}", byte));
        }
        output
    }

    fn expected_library_names(platform: Platform) -> &'static [&'static str] {
        match platform {
            Platform::Windows => &["MediaInfo.dll"],
            Platform::MacOs => &["libmediainfo.0.dylib", "libmediainfo.dylib"],
            Platform::Linux => &["libmediainfo.so.0"],
        }
    }

    fn expected_license_names(platform: Platform) -> &'static [&'static str] {
        match platform {
            Platform::Windows | Platform::MacOs => &["License.html"],
            Platform::Linux => &["LICENSE"],
        }
    }

    impl Arch {
        fn archive_suffix(&self) -> &'static str {
            match self {
                Arch::X86_64 => "x86_64",
                Arch::Arm64 => "arm64",
                Arch::I386 => "i386",
            }
        }
    }
}
