//! Known title builds and the per-build hook sites they carry.
//!
//! A build is identified by the BLAKE3 digest of the user's original
//! executable. The registry is deliberately empty until an executable is
//! supplied for inspection. No executable bytes, disassembly, or derived game
//! data belong in this crate.

use crate::sites::{SiteError, SiteSet};
use std::fmt;
use std::io::{self, Read};

/// Metadata for a startup archive that must be readable before execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartupArchive {
    /// A file name next to the executable, never a path.
    pub file_name: &'static str,
}

impl StartupArchive {
    /// Header magic required by the startup archive format.
    pub const MAGIC: [u8; 4] = *b"RPF9";

    /// Constructs metadata for an archive that sits next to the executable.
    pub const fn new(file_name: &'static str) -> Self {
        Self { file_name }
    }

    /// Whether a supplied prefix has the startup archive's required magic.
    /// This is only a header check, not an archive parser or readability check.
    pub fn has_rpf9_header(prefix: &[u8]) -> bool {
        prefix.starts_with(&Self::MAGIC)
    }

    /// Validates that the metadata is a single safe file name.
    pub fn validate(&self) -> Result<(), BuildError> {
        let invalid = self.file_name.is_empty()
            || matches!(self.file_name, "." | "..")
            || self.file_name.bytes().any(|byte| {
                matches!(
                    byte,
                    b'\0' | b'/' | b'\\' | b':' | b'<' | b'>' | b'"' | b'|' | b'?' | b'*'
                ) || byte.is_ascii_control()
            });
        if invalid {
            return Err(BuildError::InvalidStartupArchive(self.file_name));
        }
        Ok(())
    }
}

/// A specific build of the title executable we know how to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownBuild {
    /// Our own label, for example `Series 1.0.2.1`.
    pub label: &'static str,
    /// BLAKE3 of the original executable, as 64 hexadecimal characters.
    pub blake3: &'static str,
    /// Required startup archive, if this build has one.
    pub startup_archive: Option<StartupArchive>,
    /// Named hook and renderer-port sites for this exact build.
    pub sites: SiteSet,
}

impl KnownBuild {
    /// Validates metadata without reading a title or modifying an image.
    pub fn validate(&self) -> Result<(), BuildError> {
        if self.label.trim().is_empty() {
            return Err(BuildError::EmptyLabel);
        }
        if !is_blake3_hex(self.blake3) {
            return Err(BuildError::InvalidBlake3);
        }
        if let Some(archive) = self.startup_archive {
            archive.validate()?;
        }
        self.sites.validate().map_err(BuildError::Sites)
    }
}

/// Builds we support. Empty until the executable is available.
pub const KNOWN_BUILDS: &[KnownBuild] = &[];

/// Looks up a build by the BLAKE3 hex digest of its executable.
///
/// Digests are matched case-insensitively. Malformed digests never match.
pub fn identify(blake3_hex: &str) -> Option<&'static KnownBuild> {
    identify_in(KNOWN_BUILDS, blake3_hex)
}

/// Hashes an executable incrementally without retaining its bytes in memory.
pub fn hash_image(mut image: impl Read) -> io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0u8; 64 << 10];
    loop {
        match image.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                hasher.update(&buffer[..count]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Looks up a build in a supplied registry.
///
/// This is also the testable foundation for [`identify`]; it does not read or
/// hash an executable.
pub fn identify_in<'a>(builds: &'a [KnownBuild], blake3_hex: &str) -> Option<&'a KnownBuild> {
    if !is_blake3_hex(blake3_hex) {
        return None;
    }
    builds
        .iter()
        .find(|build| build.blake3.eq_ignore_ascii_case(blake3_hex))
}

/// Validates a registry and rejects duplicate executable identities.
pub fn validate_known_builds(builds: &[KnownBuild]) -> Result<(), BuildError> {
    for (index, build) in builds.iter().enumerate() {
        build.validate()?;
        if builds[..index]
            .iter()
            .any(|earlier| earlier.blake3.eq_ignore_ascii_case(build.blake3))
        {
            return Err(BuildError::DuplicateBlake3);
        }
    }
    Ok(())
}

/// Whether `value` is a canonical-length BLAKE3 hexadecimal digest.
pub fn is_blake3_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Checks a known build's required startup archive before title execution.
///
/// The archive is read-only input supplied by the user. This verifies only the
/// documented header gate, not archive contents or full readability.
pub fn check_startup_archive(
    executable: &std::path::Path,
    build: Option<&KnownBuild>,
) -> io::Result<()> {
    let Some(archive) = build.and_then(|build| build.startup_archive) else {
        return Ok(());
    };
    archive
        .validate()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let path = executable
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "executable has no parent"))?
        .join(archive.file_name);
    let mut file = std::fs::File::open(&path)?;
    let mut prefix = [0u8; StartupArchive::MAGIC.len()];
    file.read_exact(&mut prefix)?;
    if !StartupArchive::has_rpf9_header(&prefix) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} does not have an RPF9 header", path.display()),
        ));
    }
    Ok(())
}

/// Invalid build metadata or an invalid per-build site set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    EmptyLabel,
    InvalidBlake3,
    InvalidStartupArchive(&'static str),
    DuplicateBlake3,
    Sites(SiteError),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyLabel => write!(f, "build label is empty"),
            Self::InvalidBlake3 => write!(f, "build BLAKE3 must be 64 hexadecimal characters"),
            Self::InvalidStartupArchive(name) => {
                write!(f, "startup archive name is not a safe file name: {name:?}")
            }
            Self::DuplicateBlake3 => write!(f, "duplicate build BLAKE3 identity"),
            Self::Sites(error) => write!(f, "invalid build sites: {error}"),
        }
    }
}

impl std::error::Error for BuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sites(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sites::{Patch, Site, SiteKind, SiteLocator};

    const SYNTHETIC_HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const SYNTHETIC_HASH_UPPER: &str =
        "0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF";
    const DESCRIPTOR_NAMES: [&str; 6] = [
        "synthetic.build.descriptor.0",
        "synthetic.build.descriptor.1",
        "synthetic.build.descriptor.2",
        "synthetic.build.descriptor.3",
        "synthetic.build.descriptor.4",
        "synthetic.build.descriptor.5",
    ];

    fn valid_sites() -> SiteSet {
        let descriptors: [Site; 6] = std::array::from_fn(|index| Site {
            name: DESCRIPTOR_NAMES[index],
            kind: SiteKind::DescriptorStore,
            locator: SiteLocator::Rva(0x1000 + index as u32 * 0x10),
            expected: &[0x90],
            patch: Patch { offset: 0, len: 1 },
        });
        SiteSet {
            descriptor_stores: Box::leak(Box::new(descriptors)),
            ..SiteSet::default()
        }
    }

    #[test]
    fn registry_stays_empty_without_an_executable() {
        assert!(KNOWN_BUILDS.is_empty());
        assert!(identify(SYNTHETIC_HASH).is_none());
        assert!(identify("not a digest").is_none());
    }

    #[test]
    fn image_hashing_is_streaming_and_matches_the_one_shot_digest() {
        let bytes = vec![0xA5; (64 << 10) * 3 + 17];
        let streamed = hash_image(std::io::Cursor::new(&bytes)).expect("hash synthetic image");
        assert_eq!(streamed, blake3::hash(&bytes).to_hex().to_string());
        assert!(is_blake3_hex(&streamed));
        assert_eq!(
            hash_image(std::io::empty()).expect("hash empty image"),
            blake3::hash(b"").to_hex().to_string()
        );
    }

    #[test]
    fn identify_matches_a_supplied_registry_case_insensitively() {
        let build = KnownBuild {
            label: "synthetic build",
            blake3: SYNTHETIC_HASH,
            startup_archive: None,
            sites: SiteSet::default(),
        };
        let builds = [build];
        let upper = SYNTHETIC_HASH.to_ascii_uppercase();
        let found = identify_in(&builds, &upper).expect("synthetic build matches");
        assert!(std::ptr::eq(found, &builds[0]));
        assert!(identify_in(&builds, &SYNTHETIC_HASH[..63]).is_none());
        assert!(identify_in(&builds, &"g".repeat(64)).is_none());
    }

    #[test]
    fn blake3_hex_validation_is_exact() {
        assert!(is_blake3_hex(SYNTHETIC_HASH));
        assert!(is_blake3_hex(&SYNTHETIC_HASH.to_ascii_uppercase()));
        assert!(!is_blake3_hex(""));
        assert!(!is_blake3_hex(&SYNTHETIC_HASH[..63]));
        assert!(!is_blake3_hex(&format!("{SYNTHETIC_HASH}0")));
        assert!(!is_blake3_hex(&"z".repeat(64)));
    }

    #[test]
    fn startup_archive_metadata_rejects_paths_and_checks_only_the_header() {
        for valid in ["startup.rpf", "appdata0.rpf", "archive-name.bin"] {
            assert_eq!(StartupArchive::new(valid).validate(), Ok(()));
        }
        for invalid in [
            "",
            ".",
            "..",
            "../startup.rpf",
            "dir/startup.rpf",
            "C:\\x.rpf",
        ] {
            assert_eq!(
                StartupArchive::new(invalid).validate(),
                Err(BuildError::InvalidStartupArchive(invalid))
            );
        }
        assert!(StartupArchive::has_rpf9_header(b"RPF9 synthetic header"));
        assert!(!StartupArchive::has_rpf9_header(b"RPF8"));
        assert!(!StartupArchive::has_rpf9_header(b"RPF"));
    }

    #[test]
    fn known_build_validation_checks_every_field() {
        let base = KnownBuild {
            label: "synthetic build",
            blake3: SYNTHETIC_HASH,
            startup_archive: Some(StartupArchive::new("startup.rpf")),
            sites: valid_sites(),
        };
        assert_eq!(base.validate(), Ok(()));
        assert_eq!(
            KnownBuild { label: " ", ..base }.validate(),
            Err(BuildError::EmptyLabel)
        );
        assert_eq!(
            KnownBuild {
                blake3: "bad",
                ..base
            }
            .validate(),
            Err(BuildError::InvalidBlake3)
        );
        assert_eq!(
            KnownBuild {
                startup_archive: Some(StartupArchive::new("../startup.rpf")),
                ..base
            }
            .validate(),
            Err(BuildError::InvalidStartupArchive("../startup.rpf"))
        );
        assert!(matches!(
            KnownBuild {
                sites: SiteSet::default(),
                ..base
            }
            .validate(),
            Err(BuildError::Sites(_))
        ));
    }

    #[test]
    fn startup_archive_gate_reads_only_the_required_sibling_file() {
        let temp = tempfile::tempdir().expect("synthetic archive directory");
        let executable = temp.path().join("synthetic.exe");
        std::fs::write(&executable, b"synthetic executable").expect("write executable");
        let build = KnownBuild {
            label: "synthetic archive build",
            blake3: SYNTHETIC_HASH,
            startup_archive: Some(StartupArchive::new("startup.rpf")),
            sites: SiteSet::default(),
        };
        assert_eq!(
            check_startup_archive(&executable, None).expect("unknown build skips gate"),
            ()
        );
        assert_eq!(
            check_startup_archive(&executable, Some(&build))
                .expect_err("missing archive")
                .kind(),
            io::ErrorKind::NotFound
        );

        let archive = temp.path().join("startup.rpf");
        std::fs::write(&archive, b"RPF8 synthetic").expect("write wrong header");
        assert_eq!(
            check_startup_archive(&executable, Some(&build))
                .expect_err("wrong header")
                .kind(),
            io::ErrorKind::InvalidData
        );
        std::fs::write(&archive, b"RPF9 synthetic").expect("write required header");
        assert_eq!(
            check_startup_archive(&executable, Some(&build)).expect("valid header"),
            ()
        );
    }

    #[test]
    fn registry_validation_rejects_duplicate_identities() {
        let build = KnownBuild {
            label: "synthetic build",
            blake3: SYNTHETIC_HASH,
            startup_archive: None,
            sites: valid_sites(),
        };
        let duplicate = KnownBuild {
            label: "synthetic duplicate",
            blake3: SYNTHETIC_HASH_UPPER,
            ..build
        };
        assert_eq!(
            validate_known_builds(&[build, duplicate]),
            Err(BuildError::DuplicateBlake3)
        );
    }
}
