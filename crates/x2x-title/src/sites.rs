//! Per-build descriptions of the places our loader and renderer ports use.
//!
//! This module only locates and validates sites. It never modifies title code,
//! changes page protection, or writes a descriptor. Real per-build offsets and
//! byte signatures are added only after an executable is supplied.

use std::fmt;
use std::ops::Range;

use x2x_pe::ImageInfo;

const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;

/// The role of a site. Platform code receives these descriptions instead of
/// branching on a title name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteKind {
    DescriptorStore,
    TitleMemoryRead,
    TitleMemoryWrite,
    TitleMemoryGuard,
    Watchdog,
}

impl SiteKind {
    /// Stable diagnostic name for this category.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DescriptorStore => "descriptor store",
            Self::TitleMemoryRead => "title memory read",
            Self::TitleMemoryWrite => "title memory write",
            Self::TitleMemoryGuard => "title memory guard",
            Self::Watchdog => "watchdog",
        }
    }
}

impl fmt::Display for SiteKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How to find the beginning of a site's expected-byte window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SiteLocator {
    /// The window begins directly at this image-relative virtual address.
    Rva(u32),
    /// The window begins at `signature_match + window_offset`.
    Signature(Signature),
}

/// An exact byte pattern used to locate a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signature {
    /// Project-owned bytes that identify a site uniquely in the image.
    pub pattern: &'static [u8],
    /// Distance from the start of the match to the expected-byte window.
    pub window_offset: u32,
}

/// Bytes inside the expected window that a future installed hook may replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Patch {
    /// Offset from the beginning of the expected window.
    pub offset: usize,
    /// Number of bytes in the hook span.
    pub len: usize,
}

/// A named, typed hook or renderer-port site for one exact build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Site {
    /// Our own stable name for logs, tests, and per-build configuration.
    pub name: &'static str,
    /// The consumer that receives this site.
    pub kind: SiteKind,
    /// Where the expected-byte window starts.
    pub locator: SiteLocator,
    /// Bytes that must be present before a hook can be considered applicable.
    pub expected: &'static [u8],
    /// The part of the window reserved for the installed hook.
    pub patch: Patch,
}

/// All hook and renderer-port sites for one build.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SiteSet {
    /// The six descriptor-record stores used by renderer port number two.
    pub descriptor_stores: &'static [Site],
    /// Sites that guard or redirect reads of title memory.
    pub title_memory_reads: &'static [Site],
    /// Sites that capture or redirect writes of title memory.
    pub title_memory_writes: &'static [Site],
    /// Read-only views used to catch title writes.
    pub title_memory_guards: &'static [Site],
    /// Sites used to observe or unblock the title watchdog.
    pub watchdog: &'static [Site],
}

/// Number of descriptor stores required by renderer port number two.
pub const DESCRIPTOR_STORE_COUNT: usize = 6;

/// A site resolved against one concrete PE image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedSite<'a> {
    /// Metadata that produced this location.
    pub site: &'a Site,
    /// RVA of the expected-byte window.
    pub window_rva: u32,
    /// RVA at which a future hook would begin.
    pub patch_rva: u32,
}

impl ResolvedSite<'_> {
    /// The reserved hook span, relative to the image mapping.
    pub fn patch_range(&self) -> Range<u32> {
        self.patch_rva..self.patch_rva + self.site.patch.len as u32
    }
}

impl SiteSet {
    /// Iterates over every category in a stable order.
    pub fn sites(&self) -> impl Iterator<Item = &'static Site> {
        self.descriptor_stores
            .iter()
            .chain(self.title_memory_reads.iter())
            .chain(self.title_memory_writes.iter())
            .chain(self.title_memory_guards.iter())
            .chain(self.watchdog.iter())
    }

    fn entries(&self) -> impl Iterator<Item = (SiteKind, &'static Site)> {
        self.descriptor_stores
            .iter()
            .map(|site| (SiteKind::DescriptorStore, site))
            .chain(
                self.title_memory_reads
                    .iter()
                    .map(|site| (SiteKind::TitleMemoryRead, site)),
            )
            .chain(
                self.title_memory_writes
                    .iter()
                    .map(|site| (SiteKind::TitleMemoryWrite, site)),
            )
            .chain(
                self.title_memory_guards
                    .iter()
                    .map(|site| (SiteKind::TitleMemoryGuard, site)),
            )
            .chain(self.watchdog.iter().map(|site| (SiteKind::Watchdog, site)))
    }

    /// Validates the set without an image.
    ///
    /// The descriptor port requires exactly six named stores. Every site's
    /// category, expected bytes, signature, and patch span are checked. Patch
    /// overlap between signature-located sites can only be checked by
    /// [`resolve`](Self::resolve).
    pub fn validate(&self) -> Result<(), SiteError> {
        if self.descriptor_stores.len() != DESCRIPTOR_STORE_COUNT {
            return Err(SiteError::DescriptorStoreCount {
                expected: DESCRIPTOR_STORE_COUNT,
                actual: self.descriptor_stores.len(),
            });
        }

        for (index, (category, site)) in self.entries().enumerate() {
            site.validate_for(category)?;
            if self
                .entries()
                .take(index)
                .any(|(_, earlier)| earlier.name == site.name)
            {
                return Err(SiteError::DuplicateName(site.name));
            }
        }
        Ok(())
    }

    /// Locates every site in a mapped image and verifies its expected bytes.
    ///
    /// `image` is the loaded image at RVA zero, not the PE file layout. The
    /// returned addresses are metadata only. No code is changed. Exact
    /// signature patterns must match once, and reserved hook spans may not
    /// overlap.
    pub fn resolve(&self, image: &[u8]) -> Result<Vec<ResolvedSite<'static>>, SiteError> {
        self.resolve_view(SiteView::Mapped(image))
    }

    /// Parses a PE file and resolves sites through its section RVA/file mapping.
    ///
    /// Signatures are searched only in file-backed executable sections, so a
    /// matching byte sequence in headers or data is not a code-site match.
    pub fn resolve_pe(&self, image: &[u8]) -> Result<Vec<ResolvedSite<'static>>, SiteError> {
        let info =
            ImageInfo::parse(image).map_err(|error| SiteError::InvalidPe(error.to_string()))?;
        self.resolve_view(SiteView::Pe(&info, image))
    }

    fn resolve_view(&self, view: SiteView<'_>) -> Result<Vec<ResolvedSite<'static>>, SiteError> {
        self.validate()?;
        let mut resolved = Vec::with_capacity(self.sites().count());
        for site in self.sites() {
            resolved.push(site.resolve(view)?);
        }
        ensure_no_patch_overlap(resolved.iter().map(|site| {
            let start = u64::from(site.patch_rva);
            (
                start,
                start + u64::from(site.site.patch.len as u32),
                site.site.name,
            )
        }))?;
        Ok(resolved)
    }
}

impl Site {
    fn validate_for(&self, category: SiteKind) -> Result<(), SiteError> {
        if self.name.is_empty() {
            return Err(SiteError::EmptyName);
        }
        if self.kind != category {
            return Err(SiteError::WrongKind {
                name: self.name,
                expected: category,
                actual: self.kind,
            });
        }
        if self.expected.is_empty() {
            return Err(SiteError::EmptyExpected(self.name));
        }
        if self.patch.len == 0 {
            return Err(SiteError::EmptyPatch(self.name));
        }
        let patch_end = self.patch.offset.checked_add(self.patch.len);
        if patch_end.is_none_or(|end| end > self.expected.len()) {
            return Err(SiteError::PatchOutsideWindow {
                name: self.name,
                offset: self.patch.offset,
                len: self.patch.len,
                window_len: self.expected.len(),
            });
        }
        if u32::try_from(self.patch.offset).is_err() || u32::try_from(self.patch.len).is_err() {
            return Err(SiteError::PatchOutsideWindow {
                name: self.name,
                offset: self.patch.offset,
                len: self.patch.len,
                window_len: self.expected.len(),
            });
        }

        let window_len = self.expected.len() as u64;
        match self.locator {
            SiteLocator::Rva(rva) => {
                if u64::from(rva) + window_len > u64::from(u32::MAX) {
                    return Err(SiteError::AddressOverflow(self.name));
                }
            }
            SiteLocator::Signature(signature) => {
                if signature.pattern.is_empty() {
                    return Err(SiteError::EmptySignature(self.name));
                }
                if u64::from(signature.window_offset) + window_len > u64::from(u32::MAX) {
                    return Err(SiteError::AddressOverflow(self.name));
                }
            }
        }
        Ok(())
    }

    fn resolve(&'static self, view: SiteView<'_>) -> Result<ResolvedSite<'static>, SiteError> {
        let window_rva = match self.locator {
            SiteLocator::Rva(rva) => rva,
            SiteLocator::Signature(signature) => {
                let anchor = view.unique_signature_match(signature.pattern, self.name)?;
                let offset = usize::try_from(signature.window_offset)
                    .map_err(|_| SiteError::AddressOverflow(self.name))?;
                let window = anchor
                    .checked_add(offset)
                    .ok_or(SiteError::AddressOverflow(self.name))?;
                u32::try_from(window).map_err(|_| SiteError::AddressOverflow(self.name))?
            }
        };

        let actual =
            view.bytes_at_rva(window_rva, self.expected.len())
                .ok_or(SiteError::OutsideImage {
                    name: self.name,
                    rva: window_rva,
                    len: self.expected.len(),
                    image_len: view.len(),
                })?;
        if actual != self.expected {
            let offset = actual
                .iter()
                .zip(self.expected)
                .position(|(actual, expected)| actual != expected)
                .unwrap_or_else(|| actual.len().min(self.expected.len()));
            return Err(SiteError::ExpectedBytesDiffer {
                name: self.name,
                rva: window_rva,
                offset,
            });
        }

        let patch_rva = window_rva
            .checked_add(u32::try_from(self.patch.offset).map_err(|_| {
                SiteError::PatchOutsideWindow {
                    name: self.name,
                    offset: self.patch.offset,
                    len: self.patch.len,
                    window_len: self.expected.len(),
                }
            })?)
            .ok_or(SiteError::AddressOverflow(self.name))?;
        Ok(ResolvedSite {
            site: self,
            window_rva,
            patch_rva,
        })
    }
}

#[derive(Clone, Copy)]
enum SiteView<'a> {
    Mapped(&'a [u8]),
    Pe(&'a ImageInfo, &'a [u8]),
}

impl<'a> SiteView<'a> {
    fn len(self) -> usize {
        match self {
            Self::Mapped(image) => image.len(),
            Self::Pe(_, image) => image.len(),
        }
    }

    fn bytes_at_rva(self, rva: u32, len: usize) -> Option<&'a [u8]> {
        match self {
            Self::Mapped(image) => {
                let start = usize::try_from(rva).ok()?;
                let end = start.checked_add(len)?;
                image.get(start..end)
            }
            Self::Pe(info, image) => {
                let len = u32::try_from(len).ok()?;
                for section in &info.sections {
                    if rva < section.rva {
                        continue;
                    }
                    let relative = rva - section.rva;
                    if relative >= section.file_size {
                        continue;
                    }
                    let backed = if section.virtual_size == 0 {
                        section.file_size
                    } else {
                        section.virtual_size.min(section.file_size)
                    };
                    if relative >= backed {
                        continue;
                    }
                    if relative.checked_add(len)? > backed {
                        continue;
                    }
                    let start = section.file_offset.checked_add(relative)?;
                    let start = usize::try_from(start).ok()?;
                    let end = start.checked_add(len as usize)?;
                    return image.get(start..end);
                }
                None
            }
        }
    }

    fn unique_signature_match(
        self,
        pattern: &[u8],
        name: &'static str,
    ) -> Result<usize, SiteError> {
        debug_assert!(!pattern.is_empty());
        let mut first = None;
        match self {
            Self::Mapped(image) => {
                for (offset, window) in image.windows(pattern.len()).enumerate() {
                    if window == pattern {
                        if first.is_some() {
                            return Err(SiteError::AmbiguousSignature(name));
                        }
                        first = Some(offset);
                    }
                }
            }
            Self::Pe(info, image) => {
                for section in &info.sections {
                    if section.characteristics & IMAGE_SCN_MEM_EXECUTE == 0 {
                        continue;
                    }
                    let start = usize::try_from(section.file_offset).ok();
                    let size = usize::try_from(section.file_size).ok();
                    let Some(data) = start
                        .zip(size)
                        .and_then(|(start, size)| image.get(start..start.checked_add(size)?))
                    else {
                        continue;
                    };
                    for (offset, window) in data.windows(pattern.len()).enumerate() {
                        if window == pattern {
                            if first.is_some() {
                                return Err(SiteError::AmbiguousSignature(name));
                            }
                            let offset = u32::try_from(offset)
                                .map_err(|_| SiteError::AddressOverflow(name))?;
                            first = Some(
                                usize::try_from(
                                    section
                                        .rva
                                        .checked_add(offset)
                                        .ok_or(SiteError::AddressOverflow(name))?,
                                )
                                .map_err(|_| SiteError::AddressOverflow(name))?,
                            );
                        }
                    }
                }
            }
        }
        first.ok_or(SiteError::SignatureNotFound(name))
    }
}

fn ensure_no_patch_overlap(
    patches: impl Iterator<Item = (u64, u64, &'static str)>,
) -> Result<(), SiteError> {
    let mut patches: Vec<_> = patches.collect();
    patches.sort_unstable_by_key(|(start, _, _)| *start);
    let mut furthest: Option<(u64, &'static str)> = None;
    for (start, end, name) in patches {
        if let Some((previous_end, previous_name)) = furthest
            && start < previous_end
        {
            return Err(SiteError::OverlappingPatches {
                first: previous_name,
                second: name,
            });
        }
        if furthest.is_none_or(|(previous_end, _)| end > previous_end) {
            furthest = Some((end, name));
        }
    }
    Ok(())
}

/// Invalid, missing, ambiguous, or unsafe site metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteError {
    InvalidPe(String),
    DescriptorStoreCount {
        expected: usize,
        actual: usize,
    },
    EmptyName,
    DuplicateName(&'static str),
    WrongKind {
        name: &'static str,
        expected: SiteKind,
        actual: SiteKind,
    },
    EmptyExpected(&'static str),
    EmptySignature(&'static str),
    EmptyPatch(&'static str),
    PatchOutsideWindow {
        name: &'static str,
        offset: usize,
        len: usize,
        window_len: usize,
    },
    AddressOverflow(&'static str),
    SignatureNotFound(&'static str),
    AmbiguousSignature(&'static str),
    OutsideImage {
        name: &'static str,
        rva: u32,
        len: usize,
        image_len: usize,
    },
    ExpectedBytesDiffer {
        name: &'static str,
        rva: u32,
        offset: usize,
    },
    OverlappingPatches {
        first: &'static str,
        second: &'static str,
    },
}

impl fmt::Display for SiteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPe(error) => write!(f, "invalid PE image: {error}"),
            Self::DescriptorStoreCount { expected, actual } => write!(
                f,
                "descriptor port requires {expected} stores, found {actual}"
            ),
            Self::EmptyName => write!(f, "site name is empty"),
            Self::DuplicateName(name) => write!(f, "duplicate site name: {name}"),
            Self::WrongKind {
                name,
                expected,
                actual,
            } => write!(
                f,
                "site {name} is in the {expected} category but declares {actual}"
            ),
            Self::EmptyExpected(name) => write!(f, "site {name} has an empty expected window"),
            Self::EmptySignature(name) => write!(f, "site {name} has an empty signature"),
            Self::EmptyPatch(name) => write!(f, "site {name} has an empty patch span"),
            Self::PatchOutsideWindow {
                name,
                offset,
                len,
                window_len,
            } => write!(
                f,
                "site {name} patch {offset}+{len} is outside its {window_len}-byte window"
            ),
            Self::AddressOverflow(name) => write!(f, "site {name} address range overflows"),
            Self::SignatureNotFound(name) => write!(f, "site {name} signature was not found"),
            Self::AmbiguousSignature(name) => write!(f, "site {name} signature is ambiguous"),
            Self::OutsideImage {
                name,
                rva,
                len,
                image_len,
            } => write!(
                f,
                "site {name} {len}-byte window at RVA {rva:#x} exceeds the {image_len}-byte image"
            ),
            Self::ExpectedBytesDiffer { name, rva, offset } => write!(
                f,
                "site {name} expected bytes differ at RVA {:#x}",
                u64::from(*rva) + *offset as u64
            ),
            Self::OverlappingPatches { first, second } => {
                write!(f, "patch spans for sites {first} and {second} overlap")
            }
        }
    }
}

impl std::error::Error for SiteError {}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: &[u8] = &[0x40, 0x8B, 0x05, 0x10, 0x20, 0x30, 0x40];
    const SIGNATURE: &[u8] = &[0x48, 0x83, 0xEC, 0x28, 0x40, 0x8B];

    fn site(name: &'static str, kind: SiteKind, locator: SiteLocator) -> Site {
        Site {
            name,
            kind,
            locator,
            expected: WINDOW,
            patch: Patch { offset: 0, len: 5 },
        }
    }

    fn descriptor_sites() -> [Site; DESCRIPTOR_STORE_COUNT] {
        [
            site(
                "synthetic.descriptor.0",
                SiteKind::DescriptorStore,
                SiteLocator::Rva(0x20),
            ),
            site(
                "synthetic.descriptor.1",
                SiteKind::DescriptorStore,
                SiteLocator::Rva(0x30),
            ),
            site(
                "synthetic.descriptor.2",
                SiteKind::DescriptorStore,
                SiteLocator::Rva(0x40),
            ),
            site(
                "synthetic.descriptor.3",
                SiteKind::DescriptorStore,
                SiteLocator::Rva(0x50),
            ),
            site(
                "synthetic.descriptor.4",
                SiteKind::DescriptorStore,
                SiteLocator::Rva(0x60),
            ),
            site(
                "synthetic.descriptor.5",
                SiteKind::DescriptorStore,
                SiteLocator::Rva(0x70),
            ),
        ]
    }

    fn valid_set() -> SiteSet {
        SiteSet {
            descriptor_stores: Box::leak(Box::new(descriptor_sites())),
            ..SiteSet::default()
        }
    }

    fn image_with_windows() -> Vec<u8> {
        let mut image = vec![0x90; 0x90];
        for at in [0x20, 0x30, 0x40, 0x50, 0x60, 0x70] {
            image[at..at + WINDOW.len()].copy_from_slice(WINDOW);
        }
        image
    }

    fn synthetic_pe(body: &[u8]) -> Vec<u8> {
        let mut image = vec![0u8; 0x200];
        image[..2].copy_from_slice(b"MZ");
        image[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        image[0x40..0x44].copy_from_slice(b"PE\0\0");
        image[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
        image[0x46..0x48].copy_from_slice(&1u16.to_le_bytes());
        image[0x54..0x56].copy_from_slice(&240u16.to_le_bytes());
        image[0x56..0x58].copy_from_slice(&0x2022u16.to_le_bytes());
        let optional = 0x58;
        image[optional..optional + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        image[optional + 24..optional + 32].copy_from_slice(&0x1_8000_0000u64.to_le_bytes());
        image[optional + 32..optional + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        image[optional + 36..optional + 40].copy_from_slice(&0x200u32.to_le_bytes());
        image[optional + 56..optional + 60].copy_from_slice(&0x2000u32.to_le_bytes());
        image[optional + 60..optional + 64].copy_from_slice(&0x200u32.to_le_bytes());
        let section = optional + 240;
        image[section..section + 8].copy_from_slice(b".text\0\0\0");
        image[section + 8..section + 12].copy_from_slice(&0x200u32.to_le_bytes());
        image[section + 12..section + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        image[section + 16..section + 20].copy_from_slice(&0x200u32.to_le_bytes());
        image[section + 20..section + 24].copy_from_slice(&0x200u32.to_le_bytes());
        image[section + 36..section + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        image.extend_from_slice(body);
        image.resize(0x400, 0);
        image
    }

    #[test]
    fn validates_all_five_typed_categories() {
        let descriptors = descriptor_sites();
        let read = site(
            "synthetic.title-read",
            SiteKind::TitleMemoryRead,
            SiteLocator::Rva(0x80),
        );
        let write = site(
            "synthetic.title-write",
            SiteKind::TitleMemoryWrite,
            SiteLocator::Rva(0x90),
        );
        let guard = site(
            "synthetic.title-guard",
            SiteKind::TitleMemoryGuard,
            SiteLocator::Rva(0xA0),
        );
        let watchdog = site(
            "synthetic.watchdog",
            SiteKind::Watchdog,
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
        assert_eq!(set.sites().count(), 10);
    }

    #[test]
    fn descriptor_port_requires_six_stores() {
        assert_eq!(
            SiteSet::default().validate(),
            Err(SiteError::DescriptorStoreCount {
                expected: 6,
                actual: 0
            })
        );
    }

    #[test]
    fn rejects_wrong_categories_duplicate_names_and_bad_patch_spans() {
        let mut descriptors = descriptor_sites();
        descriptors[0].kind = SiteKind::Watchdog;
        let mut wrong_category = valid_set();
        wrong_category.descriptor_stores = Box::leak(Box::new(descriptors));
        assert!(matches!(
            wrong_category.validate(),
            Err(SiteError::WrongKind { .. })
        ));

        let mut duplicates = descriptor_sites();
        duplicates[1].name = duplicates[0].name;
        let mut duplicate_set = valid_set();
        duplicate_set.descriptor_stores = Box::leak(Box::new(duplicates));
        assert_eq!(
            duplicate_set.validate(),
            Err(SiteError::DuplicateName("synthetic.descriptor.0"))
        );

        let mut bad_patch = descriptor_sites();
        bad_patch[0].patch = Patch { offset: 6, len: 2 };
        let mut bad_patch_set = valid_set();
        bad_patch_set.descriptor_stores = Box::leak(Box::new(bad_patch));
        assert!(matches!(
            bad_patch_set.validate(),
            Err(SiteError::PatchOutsideWindow { .. })
        ));
    }

    #[test]
    fn resolves_rva_sites_without_changing_the_image() {
        let image = image_with_windows();
        let before = image.clone();
        let resolved = valid_set()
            .resolve(&image)
            .expect("synthetic sites resolve");
        assert_eq!(resolved.len(), 6);
        assert_eq!(resolved[0].window_rva, 0x20);
        assert_eq!(resolved[0].patch_rva, 0x20);
        assert_eq!(resolved[0].patch_range(), 0x20..0x25);
        assert_eq!(image, before);
    }

    #[test]
    fn resolves_pe_sites_through_rva_to_file_mapping() {
        let mut descriptors = descriptor_sites();
        for (index, site) in descriptors.iter_mut().enumerate() {
            site.locator = SiteLocator::Rva(0x1020 + index as u32 * 0x10);
        }
        let set = SiteSet {
            descriptor_stores: Box::leak(Box::new(descriptors)),
            ..SiteSet::default()
        };
        let mut body = vec![0x90; 0x200];
        for at in [0x20, 0x30, 0x40, 0x50, 0x60, 0x70] {
            body[at..at + WINDOW.len()].copy_from_slice(WINDOW);
        }
        let image = synthetic_pe(&body);
        let resolved = set.resolve_pe(&image).expect("PE sites resolve");
        assert_eq!(resolved[0].window_rva, 0x1020);
        assert_eq!(resolved[0].patch_range(), 0x1020..0x1025);
        assert!(set.resolve(&image).is_err());
        assert!(matches!(
            set.resolve_pe(b"not a PE"),
            Err(SiteError::InvalidPe(_))
        ));
    }

    #[test]
    fn pe_signature_search_uses_executable_section_rvas() {
        let mut descriptors = descriptor_sites();
        descriptors[0] = site(
            "synthetic.pe-signature",
            SiteKind::DescriptorStore,
            SiteLocator::Signature(Signature {
                pattern: SIGNATURE,
                window_offset: 4,
            }),
        );
        for (index, site) in descriptors.iter_mut().enumerate().skip(1) {
            site.locator = SiteLocator::Rva(0x1020 + index as u32 * 0x10);
        }
        let set = SiteSet {
            descriptor_stores: Box::leak(Box::new(descriptors)),
            ..SiteSet::default()
        };
        let mut body = vec![0x90; 0x200];
        for at in [0x20, 0x30, 0x40, 0x50, 0x60, 0x70] {
            body[at..at + WINDOW.len()].copy_from_slice(WINDOW);
        }
        body[0x10..0x10 + SIGNATURE.len()].copy_from_slice(SIGNATURE);
        body[0x14..0x14 + WINDOW.len()].copy_from_slice(WINDOW);
        let resolved = set
            .resolve_pe(&synthetic_pe(&body))
            .expect("PE signature resolves");
        assert_eq!(resolved[0].window_rva, 0x1014);
    }

    #[test]
    fn resolves_signature_sites_and_rejects_missing_or_ambiguous_matches() {
        let mut descriptors = descriptor_sites();
        descriptors[0] = site(
            "synthetic.signature",
            SiteKind::DescriptorStore,
            SiteLocator::Signature(Signature {
                pattern: SIGNATURE,
                window_offset: 4,
            }),
        );
        let set = SiteSet {
            descriptor_stores: Box::leak(Box::new(descriptors)),
            ..SiteSet::default()
        };
        let mut image = image_with_windows();
        image[0x10..0x10 + SIGNATURE.len()].copy_from_slice(SIGNATURE);
        image[0x14..0x14 + WINDOW.len()].copy_from_slice(WINDOW);
        let resolved = set.resolve(&image).expect("signature resolves");
        assert_eq!(resolved[0].window_rva, 0x14);
        assert_eq!(resolved[0].patch_rva, 0x14);

        let missing = valid_set();
        let empty = vec![0x90; 0x20];
        assert_eq!(
            missing.resolve(&empty),
            Err(SiteError::OutsideImage {
                name: "synthetic.descriptor.0",
                rva: 0x20,
                len: WINDOW.len(),
                image_len: 0x20,
            })
        );

        let mut duplicate_image = image.clone();
        duplicate_image.splice(0x18..0x18 + SIGNATURE.len(), SIGNATURE.iter().copied());
        assert_eq!(
            set.resolve(&duplicate_image),
            Err(SiteError::AmbiguousSignature("synthetic.signature"))
        );
    }

    #[test]
    fn verifies_expected_bytes_before_resolving_a_site() {
        let mut image = image_with_windows();
        image[0x23] ^= 1;
        assert_eq!(
            valid_set().resolve(&image),
            Err(SiteError::ExpectedBytesDiffer {
                name: "synthetic.descriptor.0",
                rva: 0x20,
                offset: 3,
            })
        );
    }

    #[test]
    fn rejects_overlapping_signature_patch_spans() {
        const FIRST_WINDOW: &[u8] = &[0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99];
        const SECOND_WINDOW: &[u8] = &[0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA];
        let mut descriptors = descriptor_sites();
        descriptors[0] = Site {
            name: "synthetic.first",
            kind: SiteKind::DescriptorStore,
            locator: SiteLocator::Signature(Signature {
                pattern: &[0x11, 0x22],
                window_offset: 2,
            }),
            expected: FIRST_WINDOW,
            patch: Patch { offset: 0, len: 5 },
        };
        descriptors[1] = Site {
            name: "synthetic.second",
            kind: SiteKind::DescriptorStore,
            locator: SiteLocator::Signature(Signature {
                pattern: &[0x33, 0x44],
                window_offset: 1,
            }),
            expected: SECOND_WINDOW,
            patch: Patch { offset: 0, len: 5 },
        };
        let set = SiteSet {
            descriptor_stores: Box::leak(Box::new(descriptors)),
            ..SiteSet::default()
        };
        let mut image = image_with_windows();
        image.splice(
            0x10..0x1A,
            [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA],
        );
        assert_eq!(
            set.resolve(&image),
            Err(SiteError::OverlappingPatches {
                first: "synthetic.first",
                second: "synthetic.second",
            })
        );
    }
}
