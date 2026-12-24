//! Core logic, kept free of GTK dependencies so it stays testable in isolation.

pub mod autosave;
pub mod document;
pub mod handwriting;
pub mod ipc;
pub mod merge;
pub mod pdf;
pub mod pdf_worker;
pub mod perf;
pub mod sandbox;
pub mod storage;
pub mod worker_protocol;

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;

use document::{Document, Page, PageKind, PdfSource};
use pdf::PdfDocument;

/// A loaded document plus the runtime poppler handle needed to render its PDF pages.
/// The `model` is what gets serialized; `pdf` is rebuilt from the embedded bytes.
pub struct OpenDocument {
    pub model: Document,
    pub pdf: Option<PdfDocument>,
}

impl OpenDocument {
    pub fn from_pdf_path(path: &Path) -> Result<Self> {
        let data = std::fs::read(path)
            .map_err(|e| anyhow::anyhow!("could not read PDF: {e}"))?;
        let name = file_name(path);
        Self::from_pdf_bytes(name, data)
    }

    pub fn from_pdf_bytes(name: String, data: Vec<u8>) -> Result<Self> {
        let data: Arc<[u8]> = Arc::from(data);
        let pdf = PdfDocument::from_bytes(data.clone())?;
        let pages = (0..pdf.n_pages())
            .map(|i| {
                let (w, h) = pdf.page_size(i);
                Page {
                    id: uuid::Uuid::new_v4(),
                    kind: PageKind::Pdf { page_index: i, source: 0, turns: 0 },
                    width: w,
                    height: h,
                    margins: document::Margins::default(),
                    annotations: Vec::new(),
                }
                .into()
            })
            .collect();

        let model = Document { source: Some(PdfSource { name, bytes: data }), extra_sources: Vec::new(), pages, layers: vec![document::Layer::first()] };
        Ok(Self { model, pdf: Some(pdf) })
    }

    /// The document in the file, and the stamp of that.
    pub fn from_inkpdf_path(path: &Path) -> Result<(Self, storage::Stamp)> {
        let (model, seen) = storage::load_stamped(path)?;
        // Cheap Arc clones (refcount bumps), not duplicates of the bytes.
        let pdf = PdfDocument::from_sources(model.sources().map(|src| src.bytes.clone()))?;
        Ok((Self { model, pdf }, seen))
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PDF with one empty page per (width, height), written by cairo.
    fn pdf_with_pages(sizes: &[(f64, f64)]) -> Vec<u8> {
        let path = std::env::temp_dir().join(format!("inkpdf-it-{}.pdf", uuid::Uuid::new_v4()));
        {
            let surface = gtk::cairo::PdfSurface::new(sizes[0].0, sizes[0].1, &path).unwrap();
            let ctx = gtk::cairo::Context::new(&surface).unwrap();
            for &(w, h) in sizes {
                surface.set_size(w, h).unwrap();
                ctx.show_page().unwrap();
            }
            surface.finish();
        }
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).ok();
        bytes
    }

    #[test]
    fn a_document_with_an_inserted_pdf_reopens_with_both_renderers() {
        let mut opened =
            OpenDocument::from_pdf_bytes("first.pdf".into(), pdf_with_pages(&[(200.0, 300.0)])).unwrap();

        // What "Insert PDF" does: a second renderer, a second embedded
        // source, and that PDF's pages spliced in.
        let second: std::sync::Arc<[u8]> = pdf_with_pages(&[(400.0, 100.0), (400.0, 120.0)]).into();
        let pdf = opened.pdf.as_mut().unwrap();
        pdf.add_source(second.clone()).unwrap();
        let source = opened.model.add_source(document::PdfSource { name: "second.pdf".into(), bytes: second });
        assert_eq!(source, 1);
        let sizes = pdf.source_page_sizes(source).to_vec();
        assert_eq!(sizes, vec![(400.0, 100.0), (400.0, 120.0)]);
        opened.model.insert_pdf_pages(0, source, &sizes);

        let out = std::env::temp_dir().join(format!("inkpdf-it-{}.inkpdf", uuid::Uuid::new_v4()));
        storage::save(&opened.model, &out).unwrap();
        let reopened = OpenDocument::from_inkpdf_path(&out).unwrap().0;
        std::fs::remove_file(&out).ok();

        assert_eq!(opened.model, reopened.model);
        assert_eq!(reopened.model.pages.len(), 3);
        let pdf = reopened.pdf.expect("renderers rebuilt from the embedded bytes");
        assert_eq!(pdf.n_sources(), 2);
        assert_eq!(pdf.source_page_sizes(0)[..], [(200.0, 300.0)]);
        assert_eq!(pdf.source_page_sizes(1)[..], [(400.0, 100.0), (400.0, 120.0)]);
        // A page of the inserted PDF renders through its own renderer.
        assert!(pdf.render_page_argb(1, 1, 400, 120, 1.0).is_ok());
    }

    #[test]
    fn pdf_to_inkpdf_roundtrip_rebuilds_renderer() {
        let Ok(path) = std::env::var("INKPDF_TEST_PDF") else {
            eprintln!("INKPDF_TEST_PDF not set - skipping");
            return;
        };

        let opened = OpenDocument::from_pdf_path(Path::new(&path)).unwrap();
        assert!(!opened.model.pages.is_empty());
        assert!(opened.model.source.is_some());

        let out = std::env::temp_dir().join(format!("inkpdf-it-{}.inkpdf", uuid::Uuid::new_v4()));
        storage::save(&opened.model, &out).unwrap();

        let reopened = OpenDocument::from_inkpdf_path(&out).unwrap().0;
        std::fs::remove_file(&out).ok();

        assert_eq!(opened.model, reopened.model);
        // The poppler handle is rebuilt from the embedded bytes, not the original file.
        let pdf = reopened.pdf.expect("renderer rebuilt from embedded bytes");
        assert_eq!(pdf.n_pages(), opened.model.pages.len());
    }
}
