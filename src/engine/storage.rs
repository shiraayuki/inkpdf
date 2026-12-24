use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

use crate::engine::document::{Document, blobs};

/// The start of a `.inkpdf` file in the current format. Files from before
/// are plain gzipped JSON (starting 1f 8b) and still load.
const MAGIC: &[u8; 8] = b"INKPDF\x00\x02";

/// Writes a document to `path` (`.inkpdf`): see `to_bytes`. Written to a
/// temporary file beside it first and then renamed over it, so a crash
/// or a full disk mid-save never leaves a broken file behind. A link is
/// followed to the file it leads to, and that keeps who may read it.
pub fn save(doc: &Document, path: &Path) -> Result<()> {
    let path = &link_target(path);
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".{name}.{}-{n}.tmp", std::process::id()));
    let written = (|| -> Result<()> {
        let kept = std::fs::metadata(path).ok().map(|m| m.permissions());
        let mut file = create_temp(&temp, kept.is_some()).with_context(|| format!("creating {}", temp.display()))?;
        write_to(doc, &mut file)?;
        if let Some(kept) = kept {
            // Some file systems (FAT) have none to set.
            file.set_permissions(kept).ok();
        }
        file.sync_all().context("writing document")?;
        std::fs::rename(&temp, path).with_context(|| format!("replacing {}", path.display()))
    })();
    if written.is_err() {
        std::fs::remove_file(&temp).ok();
    }
    written
}

/// Where `path` leads if it is a link, also to a file that isn't there
/// (yet); else `path` itself.
fn link_target(path: &Path) -> PathBuf {
    let mut target = path.to_path_buf();
    // As many links in a row as Linux follows.
    for _ in 0..40 {
        match std::fs::read_link(&target) {
            Ok(next) => target = target.parent().unwrap_or(Path::new("")).join(next),
            Err(_) => return target,
        }
    }
    path.to_path_buf()
}

/// A new file to write to; `private` if only its owner may read it until
/// it gets the permissions of the one it replaces.
fn create_temp(path: &Path, private: bool) -> std::io::Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    options.open(path)
}

/// A document as `.inkpdf` bytes: see `write_to`.
pub fn to_bytes(doc: &Document) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    write_to(doc, &mut out)?;
    Ok(out)
}

/// Writes a document in the `.inkpdf` format: the magic, then the document
/// as gzipped JSON in which embedded PDFs and pictures are only blob
/// numbers, then those blobs as they are (they are compressed formats
/// already) - each straight from the document, so that saving one with a
/// big PDF doesn't take its size in memory again.
fn write_to(doc: &Document, out: &mut impl Write) -> Result<()> {
    let (json, blobs) = blobs::collect(|| serde_json::to_vec(doc));
    let json = json.context("serializing document")?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&json).context("compressing document")?;
    let packed = encoder.finish().context("compressing document")?;

    let mut write = |bytes: &[u8]| out.write_all(bytes).context("writing document");
    write(MAGIC)?;
    write(&(packed.len() as u64).to_le_bytes())?;
    write(&packed)?;
    write(&(blobs.len() as u32).to_le_bytes())?;
    for blob in &blobs {
        write(&(blob.len() as u64).to_le_bytes())?;
        write(blob)?;
    }
    Ok(())
}

/// Refuses to decompress more than this many bytes, so a small malicious
/// `.inkpdf` (a "gzip bomb") can't exhaust memory before we even get to
/// parsing it.
const MAX_DECOMPRESSED_BYTES: u64 = 1024 * 1024 * 1024;

pub fn load(path: &Path) -> Result<Document> {
    let bytes = std::fs::read(path).with_context(|| format!("opening {}", path.display()))?;
    from_bytes_capped(&bytes, MAX_DECOMPRESSED_BYTES)
}

/// Reads a document from `.inkpdf` bytes, in the current format or the
/// one before (plain gzipped JSON).
pub fn from_bytes(bytes: &[u8]) -> Result<Document> {
    from_bytes_capped(bytes, MAX_DECOMPRESSED_BYTES)
}

fn from_bytes_capped(bytes: &[u8], max_bytes: u64) -> Result<Document> {
    let mut doc = parse(bytes, max_bytes)?;
    for page in &mut doc.pages {
        page.repair();
    }
    Ok(doc)
}

fn parse(bytes: &[u8], max_bytes: u64) -> Result<Document> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let json = gunzip_capped(bytes, max_bytes)?;
        return serde_json::from_slice(&json).context("parsing document");
    }
    let mut rest = bytes.strip_prefix(MAGIC).context("not an inkpdf document")?;
    let mut take = |n: usize| -> Result<&[u8]> {
        anyhow::ensure!(rest.len() >= n, "the document is cut short");
        let (head, tail) = rest.split_at(n);
        rest = tail;
        Ok(head)
    };
    let json_len = u64::from_le_bytes(take(8)?.try_into()?) as usize;
    let packed = take(json_len)?;
    let count = u32::from_le_bytes(take(4)?.try_into()?) as usize;
    let mut blobs: Vec<Arc<[u8]>> = Vec::with_capacity(count.min(1 << 16));
    for _ in 0..count {
        let len = u64::from_le_bytes(take(8)?.try_into()?) as usize;
        blobs.push(take(len)?.into());
    }
    let json = gunzip_capped(packed, max_bytes)?;
    blobs::provide(blobs, || serde_json::from_slice(&json)).context("parsing document")
}

fn gunzip_capped(packed: &[u8], max_bytes: u64) -> Result<Vec<u8>> {
    let mut json = Vec::new();
    GzDecoder::new(packed).take(max_bytes + 1).read_to_end(&mut json).context("decompressing document")?;
    if json.len() as u64 > max_bytes {
        anyhow::bail!("document exceeds the maximum decompressed size ({max_bytes} bytes)");
    }
    Ok(json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::document::*;
    use std::io::BufWriter;
    use uuid::Uuid;

    #[test]
    fn a_document_from_before_layers_has_one_layer_with_every_mark() {
        let mut doc = sample();
        let mut value = serde_json::to_value(&doc).unwrap();
        value.as_object_mut().unwrap().remove("layers");
        let old: Document = serde_json::from_value(value).unwrap();
        assert_eq!(old.layers, vec![Layer::first()]);
        assert!(old.pages[0].annotations.iter().all(|a| a.layer.is_nil()));
        // Marks on the first layer don't write their layer out.
        doc.layers.push(Layer { id: Uuid::new_v4(), name: "Top".into(), visible: false, locked: true });
        let json = serde_json::to_string(&doc).unwrap();
        assert!(!json.contains("\"layer\""), "{json}");
        assert_eq!(serde_json::from_str::<Document>(&json).unwrap(), doc);
    }

    fn sample() -> Document {
        Document {
            source: Some(PdfSource {
                name: "sample.pdf".into(),
                bytes: vec![0x25, 0x50, 0x44, 0x46, 0x2d, 1, 2, 3, 4, 5].into(),
            }),
            extra_sources: Vec::new(),
            layers: vec![Layer::first()],
            pages: vec![
                Page {
                    kind: PageKind::Pdf { page_index: 0, source: 0, turns: 0 },
                    width: 595.0,
                    height: 842.0,
                    margins: Margins::default(),
                    annotations: vec![Annotation {
                        id: Uuid::new_v4(),
                        layer: Uuid::nil(),
                        kind: AnnotationKind::Text(TextAnnotation {
                            x: 12.5,
                            y: 33.0,
                            size: 14.0,
                            runs: vec![TextRun {
                                text: "Hällo Ümlaut".into(),
                                style: TextStyle { color: Color::BLACK, ..Default::default() },
                            }],
                        }),
                    }],
                }
                .into(),
                Page {
                    kind: PageKind::Blank {
                        color: Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
                        pattern: PagePattern::Plain,
                        pattern_spacing: DEFAULT_PATTERN_SPACING,
                    },
                    width: 595.0,
                    height: 842.0,
                    margins: Margins::default(),
                    annotations: vec![],
                }
                .into(),
            ],
        }
    }

    fn temp_path() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("inkpdf-test-{}.inkpdf", Uuid::new_v4()))
    }

    #[test]
    fn roundtrip_preserves_document() {
        let doc = sample();
        let path = temp_path();

        save(&doc, &path).unwrap();
        let loaded = load(&path).unwrap();
        std::fs::remove_file(&path).ok();

        assert_eq!(doc, loaded);
    }

    #[cfg(unix)]
    #[test]
    fn saving_keeps_links_and_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!("inkpdf-links-{}", Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("real")).unwrap();
        let file = dir.join("real/notes.inkpdf");
        let link = dir.join("link.inkpdf");
        symlink("real/notes.inkpdf", &link).unwrap();

        // The link leads nowhere yet: the file is made where it points.
        save(&Document::new(), &link).unwrap();
        assert!(link.is_symlink() && !file.is_symlink());
        assert_eq!(load(&file).unwrap(), Document::new());

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        save(&sample(), &link).unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(load(&file).unwrap().pages.len(), 2);
        assert_eq!(std::fs::read_dir(dir.join("real")).unwrap().count(), 1, "no temporary file is left");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn impossible_pages_are_repaired_on_loading() {
        for spacing in [0.0, -5.0, 1e-300] {
            let mut doc = sample();
            let PageKind::Blank { pattern_spacing, .. } = &mut doc.pages[1].kind else { unreachable!() };
            *pattern_spacing = spacing;
            doc.pages[1].width = -1e300;
            doc.pages[0].height = 1e300;
            let loaded = from_bytes(&to_bytes(&doc).unwrap()).unwrap();
            let PageKind::Blank { pattern_spacing, .. } = loaded.pages[1].kind else { unreachable!() };
            assert_eq!(pattern_spacing, DEFAULT_PATTERN_SPACING);
            assert!(loaded.pages[1].width >= 1.0 && loaded.pages[0].height <= 1e6);
        }
    }

    #[test]
    fn files_in_the_format_before_still_load() {
        let doc = sample();
        let json = serde_json::to_vec(&doc).unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&json).unwrap();
        let old = encoder.finish().unwrap();
        assert_eq!(from_bytes(&old).unwrap(), doc);
    }

    #[test]
    fn embedded_bytes_are_stored_raw_and_once() {
        let mut doc = sample();
        let pdf = doc.source.as_ref().unwrap().bytes.clone();
        // The same picture twice (a copied page shares it).
        let mut seed = 0x2545_f491_u32;
        let picture: Arc<[u8]> = (0..50_000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect::<Vec<_>>()
            .into();
        for _ in 0..2 {
            doc.pages[1].annotations.push(Annotation {
                id: Uuid::new_v4(),
                layer: Uuid::nil(),
                kind: AnnotationKind::Image(ImageAnnotation {
                    x: 0.0,
                    y: 0.0,
                    width: 10.0,
                    height: 10.0,
                    bytes: picture.clone(),
                    crop: None,
                }),
            });
        }
        let bytes = to_bytes(&doc).unwrap();
        assert!(bytes.starts_with(MAGIC));
        // Raw, once each: hardly bigger than the two blobs together.
        assert!(bytes.len() < pdf.len() + picture.len() + 2_000, "{} bytes", bytes.len());
        let windows = |needle: &[u8]| bytes.windows(needle.len()).filter(|w| *w == needle).count();
        assert_eq!(windows(&picture[..64]), 1);
        let loaded = from_bytes(&bytes).unwrap();
        assert_eq!(loaded, doc);
        // Read back, the two pictures share their bytes again.
        let shared: Vec<_> = loaded.pages[1]
            .annotations
            .iter()
            .filter_map(|a| match &a.kind {
                AnnotationKind::Image(img) => Some(img.bytes.clone()),
                _ => None,
            })
            .collect();
        assert!(Arc::ptr_eq(&shared[0], &shared[1]));
    }

    #[test]
    fn a_cut_short_or_lying_file_is_refused() {
        let bytes = to_bytes(&sample()).unwrap();
        for cut in [4, 12, 20, bytes.len() - 1] {
            assert!(from_bytes(&bytes[..cut]).is_err(), "cut at {cut}");
        }
        // A blob length far past the end of the file.
        let mut lying = bytes.clone();
        let count_at = 16 + u64::from_le_bytes(bytes[8..16].try_into().unwrap()) as usize;
        lying[count_at + 4..count_at + 12].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(from_bytes(&lying).is_err());
    }

    #[test]
    fn saving_leaves_no_temporary_file() {
        let path = temp_path();
        save(&sample(), &path).unwrap();
        save(&sample(), &path).unwrap();
        let dir = path.parent().unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let leftovers = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(&format!(".{name}")))
            .count();
        std::fs::remove_file(&path).ok();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn load_rejects_garbage() {
        let path = temp_path();
        std::fs::write(&path, b"not gzip").unwrap();
        let result = load(&path);
        std::fs::remove_file(&path).ok();
        assert!(result.is_err());
    }

    #[test]
    fn load_capped_rejects_a_gzip_bomb() {
        // Small on disk, but decompresses to far more than a tiny cap allows.
        let path = temp_path();
        let file = File::create(&path).unwrap();
        let mut encoder = GzEncoder::new(BufWriter::new(file), Compression::default());
        encoder.write_all(&vec![0u8; 10_000]).unwrap();
        encoder.finish().unwrap();

        let result = from_bytes_capped(&std::fs::read(&path).unwrap(), 100);
        std::fs::remove_file(&path).ok();
        assert!(result.is_err(), "decompressing past the cap should error out, not allocate unbounded memory");
    }

    #[test]
    fn load_capped_accepts_documents_within_the_cap() {
        let doc = sample();
        let path = temp_path();
        save(&doc, &path).unwrap();
        let loaded = from_bytes_capped(&std::fs::read(&path).unwrap(), MAX_DECOMPRESSED_BYTES);
        std::fs::remove_file(&path).ok();
        assert_eq!(doc, loaded.unwrap());
    }
}

