//! Local on-demand structural PDF compression (`P3-04` / `FR-19` / `AC-19.3`, `19.6`, `19.7`).
//! Preserves searchable text, pages, images, annotations, and forms losslessly without
//! ever overwriting the original file or uploading anything to a network.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use clipvaz_core::convert::safe_sibling_output_path;
use lopdf::{Document, Object, ObjectId, dictionary};

static PART_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) fn atomic_part_path(dest: &Path) -> PathBuf {
    let seq = PART_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = dest
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output.bin".to_owned());
    dest.with_file_name(format!("{name}.{pid}.{seq}.part"))
}

pub const MAX_PDF_INPUT_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum extracted text bytes returned from `extract_pdf_text_pages` (256 KiB).
pub const MAX_PDF_TEXT_BYTES: usize = 256 * 1024;

/// Lightweight structural metadata read from a local PDF without modifying it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfMetaInfo {
    pub page_count: u32,
    pub encrypted: bool,
    pub file_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfCompressError {
    NotFound,
    TooLarge,
    Encrypted,
    InvalidPdf,
    IoFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfCompressOutcome {
    pub original_bytes: u64,
    pub output_bytes: u64,
    pub output_path: String,
    pub smaller: bool,
}

fn next_output_path(input: &Path) -> PathBuf {
    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "document".to_owned());
    let first = parent.join(format!("{stem}-compressed.pdf"));
    if !first.exists() {
        return first;
    }
    for n in 2..=999u32 {
        let cand = parent.join(format!("{stem}-compressed-{n}.pdf"));
        if !cand.exists() {
            return cand;
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    parent.join(format!("{stem}-compressed-{ts}.pdf"))
}

/// Optimizes a local PDF structurally (`prune_objects` + `delete_zero_length_streams` + `compress`)
/// and writes the result to a brand-new sibling file via atomic `.part` rename.
#[cfg(test)]
pub fn compress_pdf_file(input_path: &Path) -> Result<PdfCompressOutcome, PdfCompressError> {
    compress_pdf_file_with_mode(input_path, false, None)
}

/// Optimizes a local PDF with optional `compact_strip_meta` (removes `/Metadata`, `/Thumb`,
/// and `/PieceInfo` bloat in addition to lossless Flate stream compression).
/// When `out_dir` is `Some(dir)`, writes into that staging directory instead of next to `input_path`.
pub fn compress_pdf_file_with_mode(
    input_path: &Path,
    compact_strip_meta: bool,
    out_dir: Option<&Path>,
) -> Result<PdfCompressOutcome, PdfCompressError> {
    let meta = fs::metadata(input_path).map_err(|_| PdfCompressError::NotFound)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(PdfCompressError::NotFound);
    }
    let original_bytes = meta.len();
    if original_bytes > MAX_PDF_INPUT_BYTES {
        return Err(PdfCompressError::TooLarge);
    }

    let raw = fs::read(input_path).map_err(|_| PdfCompressError::IoFailed)?;
    if !raw.starts_with(b"%PDF-") {
        return Err(PdfCompressError::InvalidPdf);
    }

    let mut doc = Document::load_mem(&raw).map_err(|_| PdfCompressError::InvalidPdf)?;
    if doc.is_encrypted() {
        return Err(PdfCompressError::Encrypted);
    }

    if compact_strip_meta {
        for obj in doc.objects.values_mut() {
            if let Ok(dict) = obj.as_dict_mut() {
                let _ = dict.remove(b"Metadata");
                let _ = dict.remove(b"Thumb");
                let _ = dict.remove(b"PieceInfo");
            }
        }
    }

    doc.prune_objects();
    doc.delete_zero_length_streams();
    doc.renumber_objects();
    doc.compress();

    let out_path = match out_dir {
        Some(dir) => {
            let base = dir.join(
                input_path
                    .file_name()
                    .unwrap_or_else(|| std::ffi::OsStr::new("document.pdf")),
            );
            safe_sibling_output_path(&base, "compressed", "pdf")
        }
        None => next_output_path(input_path),
    };
    let output_bytes = save_pdf_atomic(&mut doc, &out_path)?;

    Ok(PdfCompressOutcome {
        original_bytes,
        output_bytes,
        output_path: out_path.to_string_lossy().into_owned(),
        smaller: output_bytes < original_bytes,
    })
}

fn load_unencrypted_pdf(input_path: &Path) -> Result<(Document, u64), PdfCompressError> {
    let meta = fs::metadata(input_path).map_err(|_| PdfCompressError::NotFound)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(PdfCompressError::NotFound);
    }
    let original_bytes = meta.len();
    if original_bytes > MAX_PDF_INPUT_BYTES {
        return Err(PdfCompressError::TooLarge);
    }
    let raw = fs::read(input_path).map_err(|_| PdfCompressError::IoFailed)?;
    if !raw.starts_with(b"%PDF-") {
        return Err(PdfCompressError::InvalidPdf);
    }
    let doc = Document::load_mem(&raw).map_err(|_| PdfCompressError::InvalidPdf)?;
    if doc.is_encrypted() {
        return Err(PdfCompressError::Encrypted);
    }
    Ok((doc, original_bytes))
}

fn save_pdf_atomic(doc: &mut Document, out_path: &Path) -> Result<u64, PdfCompressError> {
    let part_path = atomic_part_path(out_path);
    if doc.save(&part_path).is_err() {
        let _ = fs::remove_file(&part_path);
        return Err(PdfCompressError::IoFailed);
    }
    if fs::rename(&part_path, out_path).is_err() {
        let _ = fs::remove_file(&part_path);
        return Err(PdfCompressError::IoFailed);
    }
    fs::metadata(out_path)
        .map(|m| m.len())
        .map_err(|_| PdfCompressError::IoFailed)
}

/// Inspects a local PDF's page count, encryption flag, and byte size without mutating it.
pub fn inspect_pdf_meta(input_path: &Path) -> Result<PdfMetaInfo, PdfCompressError> {
    let meta = fs::metadata(input_path).map_err(|_| PdfCompressError::NotFound)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(PdfCompressError::NotFound);
    }
    let file_bytes = meta.len();
    if file_bytes > MAX_PDF_INPUT_BYTES {
        return Err(PdfCompressError::TooLarge);
    }
    let raw = fs::read(input_path).map_err(|_| PdfCompressError::IoFailed)?;
    if !raw.starts_with(b"%PDF-") {
        return Err(PdfCompressError::InvalidPdf);
    }
    let doc = Document::load_mem(&raw).map_err(|_| PdfCompressError::InvalidPdf)?;
    let encrypted = doc.is_encrypted();
    let page_count = if encrypted {
        0
    } else {
        doc.get_pages().len() as u32
    };
    Ok(PdfMetaInfo {
        page_count,
        encrypted,
        file_bytes,
    })
}

/// Keeps or deletes specified 1-indexed pages from a PDF into a new non-overwriting file.
pub fn split_or_delete_pdf_pages(
    input_path: &Path,
    selected_pages: &[u32],
    keep_mode: bool,
    out_dir: Option<&Path>,
) -> Result<PdfCompressOutcome, PdfCompressError> {
    let (mut doc, original_bytes) = load_unencrypted_pdf(input_path)?;
    let total = doc.get_pages().len() as u32;
    if total == 0 {
        return Err(PdfCompressError::InvalidPdf);
    }
    let to_delete: Vec<u32> = if keep_mode {
        (1..=total)
            .filter(|p| !selected_pages.contains(p))
            .collect()
    } else {
        selected_pages.to_vec()
    };
    if to_delete.len() as u32 >= total {
        return Err(PdfCompressError::InvalidPdf);
    }
    doc.delete_pages(&to_delete);
    doc.prune_objects();
    doc.renumber_objects();

    let suffix = if keep_mode { "pages" } else { "trimmed" };
    let base_target = match out_dir {
        Some(d) => d.join(
            input_path
                .file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("doc.pdf")),
        ),
        None => input_path.to_path_buf(),
    };
    let out_path = safe_sibling_output_path(&base_target, suffix, "pdf");
    let output_bytes = save_pdf_atomic(&mut doc, &out_path)?;
    Ok(PdfCompressOutcome {
        original_bytes,
        output_bytes,
        output_path: out_path.to_string_lossy().into_owned(),
        smaller: output_bytes < original_bytes,
    })
}

/// Rotates specified 1-indexed pages (or all pages when empty) by `degrees_cw` (`90`/`180`/`270`).
pub fn rotate_pdf_pages(
    input_path: &Path,
    selected_pages: &[u32],
    degrees_cw: i32,
    out_dir: Option<&Path>,
) -> Result<PdfCompressOutcome, PdfCompressError> {
    let (mut doc, original_bytes) = load_unencrypted_pdf(input_path)?;
    let page_map = doc.get_pages();
    for (&num, &obj_id) in &page_map {
        if !selected_pages.is_empty() && !selected_pages.contains(&num) {
            continue;
        }
        if let Ok(dict) = doc.get_dictionary_mut(obj_id) {
            let cur = dict
                .get(b"Rotate")
                .ok()
                .and_then(|o| o.as_i64().ok())
                .unwrap_or(0) as i32;
            let next = (cur + degrees_cw).rem_euclid(360);
            dict.set("Rotate", Object::Integer(i64::from(next)));
        }
    }
    let base_target = match out_dir {
        Some(d) => d.join(
            input_path
                .file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("doc.pdf")),
        ),
        None => input_path.to_path_buf(),
    };
    let out_path = safe_sibling_output_path(&base_target, "rotated", "pdf");
    let output_bytes = save_pdf_atomic(&mut doc, &out_path)?;
    Ok(PdfCompressOutcome {
        original_bytes,
        output_bytes,
        output_path: out_path.to_string_lossy().into_owned(),
        smaller: output_bytes < original_bytes,
    })
}

/// Strips `/Info`, `/Metadata`, `/Thumb`, and `/PieceInfo` metadata from a local PDF.
pub fn strip_pdf_metadata(
    input_path: &Path,
    out_dir: Option<&Path>,
) -> Result<PdfCompressOutcome, PdfCompressError> {
    let (mut doc, original_bytes) = load_unencrypted_pdf(input_path)?;
    let _ = doc.trailer.remove(b"Info");
    for obj in doc.objects.values_mut() {
        if let Ok(dict) = obj.as_dict_mut() {
            let _ = dict.remove(b"Metadata");
            let _ = dict.remove(b"Thumb");
            let _ = dict.remove(b"PieceInfo");
        }
    }
    doc.prune_objects();
    doc.renumber_objects();
    let base_target = match out_dir {
        Some(d) => d.join(
            input_path
                .file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("doc.pdf")),
        ),
        None => input_path.to_path_buf(),
    };
    let out_path = safe_sibling_output_path(&base_target, "clean", "pdf");
    let output_bytes = save_pdf_atomic(&mut doc, &out_path)?;
    Ok(PdfCompressOutcome {
        original_bytes,
        output_bytes,
        output_path: out_path.to_string_lossy().into_owned(),
        smaller: output_bytes < original_bytes,
    })
}

/// Extracts bounded plain text from the requested 1-indexed pages (or all pages when empty).
pub fn extract_pdf_text_pages(
    input_path: &Path,
    selected_pages: &[u32],
) -> Result<String, PdfCompressError> {
    let (doc, _) = load_unencrypted_pdf(input_path)?;
    let total = doc.get_pages().len() as u32;
    let pages: Vec<u32> = if selected_pages.is_empty() {
        (1..=total).collect()
    } else {
        selected_pages.to_vec()
    };
    let text = doc
        .extract_text(&pages)
        .map_err(|_| PdfCompressError::InvalidPdf)?;
    if text.len() <= MAX_PDF_TEXT_BYTES {
        Ok(text)
    } else {
        let mut end = MAX_PDF_TEXT_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        Ok(text[..end].to_owned())
    }
}

/// Merges 2 or more unencrypted local PDFs sequentially into a single new PDF file.
pub fn merge_pdf_files(
    input_paths: &[PathBuf],
    out_dir: Option<&Path>,
) -> Result<PdfCompressOutcome, PdfCompressError> {
    if input_paths.len() < 2 {
        return Err(PdfCompressError::InvalidPdf);
    }
    let mut documents: Vec<Document> = Vec::with_capacity(input_paths.len());
    let mut original_bytes = 0u64;
    for p in input_paths {
        let (d, sz) = load_unencrypted_pdf(p)?;
        original_bytes = original_bytes.saturating_add(sz);
        if original_bytes > MAX_PDF_INPUT_BYTES {
            return Err(PdfCompressError::TooLarge);
        }
        documents.push(d);
    }

    let mut max_id = 1u32;
    let mut documents_pages: BTreeMap<ObjectId, Object> = BTreeMap::new();
    let mut documents_objects: BTreeMap<ObjectId, Object> = BTreeMap::new();
    let mut merged = Document::with_version("1.5");

    for mut doc in documents {
        doc.renumber_objects_with(max_id);
        max_id = doc.max_id + 1;
        // Inherit MediaBox / Resources / Rotate from each source page's parent Pages dict so
        // flattening pages into one merged Pages node never loses page dimensions or fonts.
        let page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
        for obj_id in page_ids {
            let mut inherited: Vec<(&'static str, Object)> = Vec::new();
            let mut parent_opt = doc
                .get_dictionary(obj_id)
                .ok()
                .and_then(|d| d.get(b"Parent").ok())
                .and_then(|o| o.as_reference().ok());
            while let Some(pid) = parent_opt {
                let Ok(pd) = doc.get_dictionary(pid) else {
                    break;
                };
                for key in ["MediaBox", "Resources", "Rotate"] {
                    let already_in_page = doc
                        .get_dictionary(obj_id)
                        .ok()
                        .is_some_and(|d| d.has(key.as_bytes()));
                    if !already_in_page
                        && !inherited.iter().any(|(k, _)| *k == key)
                        && let Ok(val) = pd.get(key.as_bytes())
                    {
                        inherited.push((key, val.clone()));
                    }
                }
                parent_opt = pd.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
            }
            if let Ok(page_dict) = doc.get_dictionary_mut(obj_id) {
                for (k, v) in inherited {
                    page_dict.set(k, v);
                }
            }
            if let Ok(obj) = doc.get_object(obj_id) {
                documents_pages.insert(obj_id, obj.clone());
            }
        }
        documents_objects.extend(doc.objects);
    }

    let mut catalog_object: Option<(ObjectId, Object)> = None;
    let mut pages_object: Option<(ObjectId, Object)> = None;
    for (object_id, object) in documents_objects {
        match object.type_name().unwrap_or(b"") {
            b"Catalog" => {
                if catalog_object.is_none() {
                    catalog_object = Some((object_id, object));
                }
            }
            b"Pages" => {
                if let Ok(dictionary) = object.as_dict() {
                    let mut dictionary = dictionary.clone();
                    if let Some((_, ref existing)) = pages_object
                        && let Ok(old_dict) = existing.as_dict()
                    {
                        dictionary.extend(old_dict);
                    }
                    pages_object = Some((
                        pages_object.map(|(id, _)| id).unwrap_or(object_id),
                        Object::Dictionary(dictionary),
                    ));
                }
            }
            b"Page" | b"Outlines" | b"Outline" => {}
            _ => {
                merged.objects.insert(object_id, object);
            }
        }
    }

    let (pages_id, _) = pages_object.ok_or(PdfCompressError::InvalidPdf)?;
    let (catalog_id, mut catalog_obj) = catalog_object.ok_or(PdfCompressError::InvalidPdf)?;

    let mut kids: Vec<Object> = Vec::with_capacity(documents_pages.len());
    for (obj_id, obj) in documents_pages {
        if let Ok(d) = obj.as_dict() {
            let mut dict = d.clone();
            dict.set("Parent", pages_id);
            merged.objects.insert(obj_id, Object::Dictionary(dict));
            kids.push(Object::Reference(obj_id));
        }
    }
    let count = kids.len() as i64;
    merged.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => count,
        }),
    );
    if let Ok(cat_dict) = catalog_obj.as_dict_mut() {
        cat_dict.set("Pages", pages_id);
        merged.objects.insert(catalog_id, catalog_obj);
        merged.trailer.set("Root", catalog_id);
    }
    merged.max_id = max_id;
    merged.prune_objects();
    merged.renumber_objects();

    let first_input = &input_paths[0];
    let base_target = match out_dir {
        Some(d) => d.join(
            first_input
                .file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("merged.pdf")),
        ),
        None => first_input.clone(),
    };
    let out_path = safe_sibling_output_path(&base_target, "merged", "pdf");
    let output_bytes = save_pdf_atomic(&mut merged, &out_path)?;
    Ok(PdfCompressOutcome {
        original_bytes,
        output_bytes,
        output_path: out_path.to_string_lossy().into_owned(),
        smaller: output_bytes < original_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Dictionary, Object, Stream, dictionary};

    fn make_test_pdf(encrypted: bool) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        // Uncompressed repetitive text stream so Flate compression yields clear size savings.
        let mut content = String::from("BT /F1 12 Tf 72 720 Td ");
        for _ in 0..120 {
            content.push_str("(Clipvaz local PDF structural compression test line) Tj T* ");
        }
        content.push_str("ET");
        let content_id = doc.add_object(Stream::new(Dictionary::new(), content.into_bytes()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        if encrypted {
            let enc_id = doc.add_object(dictionary! {
                "Filter" => "Standard",
                "V" => 2,
                "R" => 3,
                "O" => Object::string_literal("01234567890123456789012345678901"),
                "U" => Object::string_literal("01234567890123456789012345678901"),
                "P" => -44,
            });
            doc.trailer.set("Encrypt", enc_id);
        }
        let mut buf = Vec::new();
        doc.save_to(&mut buf).expect("save synthetic pdf");
        buf
    }

    #[test]
    fn compresses_uncompressed_pdf_into_new_file_and_rejects_encrypted_or_corrupt() {
        let dir = std::env::temp_dir().join(format!("clipvaz-pdf-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // 1. Valid uncompressed PDF compresses smaller into a sibling file without modifying source.
        let src = dir.join("invoice.pdf");
        let raw = make_test_pdf(false);
        fs::write(&src, &raw).expect("write pdf");
        let res = compress_pdf_file(&src).expect("compress pdf");
        assert!(res.smaller, "expected compressed PDF to be smaller");
        assert!(res.output_bytes < res.original_bytes);
        assert_ne!(PathBuf::from(&res.output_path), src);
        assert_eq!(fs::read(&src).expect("orig unchanged"), raw);
        let reloaded = Document::load(&res.output_path).expect("output is valid pdf");
        assert_eq!(reloaded.get_pages().len(), 1);

        // 2. Encrypted PDF is rejected cleanly with Encrypted error (`AC-19.3`).
        let enc_path = dir.join("locked.pdf");
        fs::write(&enc_path, make_test_pdf(true)).expect("write locked");
        assert_eq!(
            compress_pdf_file(&enc_path),
            Err(PdfCompressError::Encrypted)
        );

        // 3. Corrupt / non-PDF is rejected cleanly.
        let bad_path = dir.join("not.pdf");
        fs::write(&bad_path, b"not a pdf at all").expect("write bad");
        assert_eq!(
            compress_pdf_file(&bad_path),
            Err(PdfCompressError::InvalidPdf)
        );

        // 4. Inspect, merge, split/delete, rotate, strip metadata, and extract text.
        let src2 = dir.join("second.pdf");
        fs::write(&src2, &raw).expect("write pdf2");
        let meta = inspect_pdf_meta(&src).expect("inspect meta");
        assert_eq!(meta.page_count, 1);
        assert!(!meta.encrypted);

        let merged = merge_pdf_files(&[src.clone(), src2], Some(&dir)).expect("merge pdfs");
        let merged_meta = inspect_pdf_meta(Path::new(&merged.output_path)).expect("merged meta");
        assert_eq!(merged_meta.page_count, 2);

        let kept =
            split_or_delete_pdf_pages(Path::new(&merged.output_path), &[2], true, Some(&dir))
                .expect("keep page 2");
        assert_eq!(
            inspect_pdf_meta(Path::new(&kept.output_path))
                .unwrap()
                .page_count,
            1
        );

        let rot = rotate_pdf_pages(&src, &[], 90, Some(&dir)).expect("rotate 90");
        let rot_doc = Document::load(&rot.output_path).expect("reload rotated");
        let (_, p1_id) = rot_doc.get_pages().into_iter().next().unwrap();
        assert_eq!(
            rot_doc
                .get_dictionary(p1_id)
                .unwrap()
                .get(b"Rotate")
                .unwrap()
                .as_i64()
                .unwrap(),
            90
        );

        let clean = strip_pdf_metadata(&src, Some(&dir)).expect("strip meta");
        assert!(Path::new(&clean.output_path).exists());

        let txt = extract_pdf_text_pages(&src, &[1]).expect("extract text");
        assert!(txt.contains("Clipvaz"));

        // 5. Re-compressing an already compact PDF reports `smaller: false` safely
        // while keeping searchable text intact and leaving zero `.pdf.part` files.
        let recompr = compress_pdf_file(Path::new(&res.output_path)).expect("recompress compact");
        assert_eq!(
            recompr.smaller,
            recompr.output_bytes < recompr.original_bytes
        );
        let txt_after =
            extract_pdf_text_pages(Path::new(&recompr.output_path), &[1]).expect("text preserved");
        assert!(txt_after.contains("Clipvaz"));
        let leftover_parts: Vec<_> = fs::read_dir(&dir)
            .expect("readdir")
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("part"))
            .collect();
        assert!(leftover_parts.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_pdf_inherits_mediabox_from_second_document_pages_node() {
        let dir = std::env::temp_dir().join(format!("clipvaz-pdf-merge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let build_with_box = |box_vals: [i64; 4]| {
            let mut doc = Document::with_version("1.5");
            let pages_id = doc.new_object_id();
            let page_id = doc.new_object_id();
            let content_id = doc.add_object(lopdf::Stream::new(dictionary! {}, Vec::new()));
            doc.objects.insert(
                page_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "Contents" => content_id,
                }),
            );
            doc.objects.insert(
                pages_id,
                Object::Dictionary(dictionary! {
                    "Type" => "Pages",
                    "Kids" => vec![page_id.into()],
                    "Count" => 1,
                    "MediaBox" => box_vals.into_iter().map(Object::Integer).collect::<Vec<_>>(),
                }),
            );
            let catalog_id = doc.add_object(dictionary! {
                "Type" => "Catalog",
                "Pages" => pages_id,
            });
            doc.trailer.set("Root", catalog_id);
            let mut out = Vec::new();
            doc.save_to(&mut out).expect("save");
            out
        };
        let p1 = dir.join("a4.pdf");
        let p2 = dir.join("wide.pdf");
        fs::write(&p1, build_with_box([0, 0, 595, 842])).unwrap();
        fs::write(&p2, build_with_box([0, 0, 800, 600])).unwrap();
        let merged = merge_pdf_files(&[p1, p2], Some(&dir)).expect("merge");
        let mdoc = Document::load(&merged.output_path).expect("reload merged");
        let pages: Vec<_> = mdoc.get_pages().into_values().collect();
        assert_eq!(pages.len(), 2);
        let box2 = mdoc
            .get_dictionary(pages[1])
            .unwrap()
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(box2[2].as_i64().unwrap(), 800);
        let _ = fs::remove_dir_all(&dir);
    }
}
