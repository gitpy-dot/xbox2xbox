use x2x_title::{
    BuildError, KNOWN_BUILDS, KnownBuild, Patch, Signature, Site, SiteError, SiteKind, SiteLocator,
    SiteSet, StartupArchive, identify_in,
};

const SYNTHETIC_HASH: &str = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

fn synthetic_site(name: &'static str, kind: SiteKind, _rva: u32, locator: SiteLocator) -> Site {
    Site {
        name,
        kind,
        locator,
        expected: &[0x40, 0x8B, 0x05, 0x10, 0x20, 0x30, 0x40],
        patch: Patch { offset: 0, len: 5 },
    }
}

#[test]
fn empty_registry_identifies_nothing_without_a_title() {
    assert!(KNOWN_BUILDS.is_empty());
    let build = KnownBuild {
        label: "synthetic",
        blake3: SYNTHETIC_HASH,
        startup_archive: Some(StartupArchive::new("synthetic-startup.rpf")),
        sites: SiteSet::default(),
    };
    assert!(identify_in(&[build], &SYNTHETIC_HASH.to_ascii_uppercase()).is_some());
    assert!(identify_in(&[build], "invalid").is_none());
    assert_eq!(
        StartupArchive::new("../synthetic-startup.rpf").validate(),
        Err(BuildError::InvalidStartupArchive(
            "../synthetic-startup.rpf"
        ))
    );
}

#[test]
fn all_site_categories_resolve_against_a_synthetic_image() {
    let descriptors = [
        synthetic_site(
            "synthetic.descriptor.0",
            SiteKind::DescriptorStore,
            0x20,
            SiteLocator::Rva(0x20),
        ),
        synthetic_site(
            "synthetic.descriptor.1",
            SiteKind::DescriptorStore,
            0x30,
            SiteLocator::Rva(0x30),
        ),
        synthetic_site(
            "synthetic.descriptor.2",
            SiteKind::DescriptorStore,
            0x40,
            SiteLocator::Rva(0x40),
        ),
        synthetic_site(
            "synthetic.descriptor.3",
            SiteKind::DescriptorStore,
            0x50,
            SiteLocator::Rva(0x50),
        ),
        synthetic_site(
            "synthetic.descriptor.4",
            SiteKind::DescriptorStore,
            0x60,
            SiteLocator::Rva(0x60),
        ),
        synthetic_site(
            "synthetic.descriptor.5",
            SiteKind::DescriptorStore,
            0x70,
            SiteLocator::Rva(0x70),
        ),
    ];
    let read = synthetic_site(
        "synthetic.read",
        SiteKind::TitleMemoryRead,
        0x80,
        SiteLocator::Signature(Signature {
            pattern: &[0x48, 0x83, 0xEC],
            window_offset: 3,
        }),
    );
    let write = synthetic_site(
        "synthetic.write",
        SiteKind::TitleMemoryWrite,
        0x90,
        SiteLocator::Rva(0x90),
    );
    let guard = synthetic_site(
        "synthetic.guard",
        SiteKind::TitleMemoryGuard,
        0xA0,
        SiteLocator::Rva(0xA0),
    );
    let watchdog = synthetic_site(
        "synthetic.watchdog",
        SiteKind::Watchdog,
        0xB0,
        SiteLocator::Rva(0xB0),
    );
    let set = SiteSet {
        descriptor_stores: Box::leak(Box::new(descriptors)),
        title_memory_reads: Box::leak(Box::new([read])),
        title_memory_writes: Box::leak(Box::new([write])),
        title_memory_guards: Box::leak(Box::new([guard])),
        watchdog: Box::leak(Box::new([watchdog])),
    };
    assert_eq!(set.validate(), Ok(()));

    let mut image = vec![0x90; 0xC0];
    for at in [0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x83, 0x90, 0xA0, 0xB0] {
        image[at..at + 7].copy_from_slice(&[0x40, 0x8B, 0x05, 0x10, 0x20, 0x30, 0x40]);
    }
    image[0x80..0x83].copy_from_slice(&[0x48, 0x83, 0xEC]);
    let before = image.clone();
    let resolved = set.resolve(&image).expect("synthetic sites resolve");
    assert_eq!(resolved.len(), 10);
    assert_eq!(resolved[6].window_rva, 0x83);
    assert_eq!(resolved[9].patch_range(), 0xB0..0xB5);
    assert_eq!(image, before, "resolving metadata must not patch the image");
}

#[test]
fn site_resolution_checks_signature_uniqueness_and_expected_bytes() {
    let descriptors = [
        synthetic_site(
            "synthetic.descriptor.0",
            SiteKind::DescriptorStore,
            0,
            SiteLocator::Signature(Signature {
                pattern: &[0x12, 0x34],
                window_offset: 2,
            }),
        ),
        synthetic_site(
            "synthetic.descriptor.1",
            SiteKind::DescriptorStore,
            0x20,
            SiteLocator::Rva(0x20),
        ),
        synthetic_site(
            "synthetic.descriptor.2",
            SiteKind::DescriptorStore,
            0x30,
            SiteLocator::Rva(0x30),
        ),
        synthetic_site(
            "synthetic.descriptor.3",
            SiteKind::DescriptorStore,
            0x40,
            SiteLocator::Rva(0x40),
        ),
        synthetic_site(
            "synthetic.descriptor.4",
            SiteKind::DescriptorStore,
            0x50,
            SiteLocator::Rva(0x50),
        ),
        synthetic_site(
            "synthetic.descriptor.5",
            SiteKind::DescriptorStore,
            0x60,
            SiteLocator::Rva(0x60),
        ),
    ];
    let set = SiteSet {
        descriptor_stores: Box::leak(Box::new(descriptors)),
        ..SiteSet::default()
    };
    let mut image = vec![0x90; 0x70];
    image.splice(
        0x10..0x19,
        [0x12, 0x34, 0x40, 0x8B, 0x05, 0x10, 0x20, 0x30, 0x40],
    );
    for at in [0x20, 0x30, 0x40, 0x50, 0x60] {
        image[at..at + 7].copy_from_slice(&[0x40, 0x8B, 0x05, 0x10, 0x20, 0x30, 0x40]);
    }
    let resolved = set
        .resolve(&image)
        .expect("unique synthetic signature resolves");
    assert_eq!(resolved[0].window_rva, 0x12);

    image[0x14] ^= 1;
    assert!(matches!(
        set.resolve(&image),
        Err(SiteError::ExpectedBytesDiffer {
            name: "synthetic.descriptor.0",
            rva: 0x12,
            offset: 2,
        })
    ));

    image[0x14] ^= 1;
    image.splice(0x60..0x62, [0x12, 0x34]);
    assert_eq!(
        set.resolve(&image),
        Err(SiteError::AmbiguousSignature("synthetic.descriptor.0"))
    );
}
