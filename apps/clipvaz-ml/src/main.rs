//! Single optional zero-idle ML worker (`clipvaz-ml.exe`, `FR-34`).
//!
//! Spawned on-demand by `clipvaz-daemon` over stdin/stdout JSON (with optional 20s keepalive
//! for burst translations) and exits automatically when idle so RAM returns to 0 MB.
//! Never logs clipboard text or translation outputs (`NFR-07`).

mod onnx_engine;

use clipvaz_core::translation::{
    MAX_TRANSLATE_CHUNK_BYTES, TranslationPreset, normalize_language_code,
    split_translation_chunks, validate_translation_input,
};
use onnx_engine::OnnxTranslator;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

/// Hard cap on stdin JSON request size before allocation (256 KB text + JSON envelope headroom).
const MAX_WORKER_STDIN_BYTES: usize = 300 * 1024;

#[derive(Debug, Deserialize)]
struct WorkerRequest {
    op: String,
    text: String,
    source_lang: String,
    target_lang: String,
    preset: String,
    model_dir: String,
    #[serde(default)]
    stream_chunks: bool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "snake_case")]
enum StreamEvent {
    Chunk {
        completed: u32,
        total: u32,
        text: String,
    },
    Done {
        source_lang: String,
        target_lang: String,
    },
    Error {
        error_code: String,
    },
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct WorkerResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_lang: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    translated_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ModelManifest {
    /// Expected BLAKE3 hex digests keyed by relative filename inside `model_dir`.
    #[serde(default)]
    files_blake3: HashMap<String, String>,
}

impl WorkerResponse {
    fn ok(source_lang: &str, target_lang: &str, translated_text: String) -> Self {
        Self {
            ok: true,
            source_lang: Some(source_lang.to_owned()),
            target_lang: Some(target_lang.to_owned()),
            translated_text: Some(translated_text),
            error_code: None,
        }
    }

    fn err(code: &str) -> Self {
        Self {
            ok: false,
            source_lang: None,
            target_lang: None,
            translated_text: None,
            error_code: Some(code.to_owned()),
        }
    }
}

#[derive(Default)]
struct WorkerCaches {
    glossaries: HashMap<PathBuf, GlossaryPack>,
    onnx_models: HashMap<PathBuf, OnnxTranslator>,
}

fn main() {
    let mut keepalive_ms: Option<u64> = None;
    let mut threads: usize = 2;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--keepalive-ms" => {
                if let Some(val) = args.next()
                    && let Ok(ms) = val.parse::<u64>()
                {
                    keepalive_ms = Some(ms.clamp(500, 60_000));
                }
            }
            "--threads" => {
                if let Some(val) = args.next()
                    && let Ok(n) = val.parse::<usize>()
                {
                    threads = n.clamp(1, 4);
                }
            }
            "--ocr" => {
                write_json_line(&WorkerResponse::err("not_implemented"));
                std::process::exit(2);
            }
            _ => {
                write_json_line(&WorkerResponse::err("unsupported_arg"));
                std::process::exit(2);
            }
        }
    }

    if let Some(idle_ms) = keepalive_ms {
        run_keepalive_loop(idle_ms, threads);
        return;
    }

    let mut raw = Vec::new();
    let mut limited = io::stdin().take((MAX_WORKER_STDIN_BYTES + 1) as u64);
    if limited.read_to_end(&mut raw).is_err() {
        write_json_line(&WorkerResponse::err("io_error"));
        return;
    }
    if raw.is_empty() || raw.len() > MAX_WORKER_STDIN_BYTES {
        write_json_line(&WorkerResponse::err("limit_exceeded"));
        return;
    }

    let req: WorkerRequest = match serde_json::from_slice(&raw) {
        Ok(r) => r,
        Err(_) => {
            write_json_line(&WorkerResponse::err("invalid_input"));
            return;
        }
    };

    if req.stream_chunks {
        run_streaming(&req, None, threads);
    } else {
        let response = handle_request(&req, threads);
        write_json_line(&response);
    }
}

fn write_json_line<T: Serialize>(value: &T) {
    if let Ok(line) = serde_json::to_string(value) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}

/// Serves consecutive NDJSON translation requests over persistent stdin/stdout pipes while
/// caching verified ONNX/glossary models in RAM, then exits automatically after `idle_ms`
/// of inactivity so idle RAM returns to 0 MB (`NFR-01`).
fn run_keepalive_loop(idle_ms: u64, threads: usize) {
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = BufReader::new(stdin.lock());
        let mut line = String::new();
        loop {
            line.clear();
            let mut limited = reader.by_ref().take((MAX_WORKER_STDIN_BYTES + 1) as u64);
            match limited.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line.len() > MAX_WORKER_STDIN_BYTES {
                        let _ = tx.send(String::new());
                        // Discard remainder of oversized line so the next frame stays aligned.
                        let mut sink = [0u8; 4096];
                        while let Ok(n) = reader.read(&mut sink) {
                            if n == 0 || sink[..n].contains(&b'\n') {
                                break;
                            }
                        }
                        continue;
                    }
                    if tx.send(line.clone()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut caches = WorkerCaches::default();
    let timeout = Duration::from_millis(idle_ms);
    while let Ok(line) = rx.recv_timeout(timeout) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            write_json_line(&StreamEvent::Error {
                error_code: "limit_exceeded".to_owned(),
            });
            continue;
        }
        match serde_json::from_str::<WorkerRequest>(trimmed) {
            Ok(req) if req.stream_chunks => run_streaming(&req, Some(&mut caches), threads),
            Ok(req) => write_json_line(&handle_request(&req, threads)),
            Err(_) => write_json_line(&StreamEvent::Error {
                error_code: "invalid_input".to_owned(),
            }),
        }
    }
}

fn has_onnx_pack(model_dir: &Path) -> bool {
    model_dir.join("encoder_model_quantized.onnx").is_file()
        && model_dir.join("decoder_model_quantized.onnx").is_file()
        && model_dir.join("tokenizer.json").is_file()
        && model_dir.join("config.json").is_file()
}

fn run_streaming(req: &WorkerRequest, caches: Option<&mut WorkerCaches>, threads: usize) {
    if req.op != "translate" {
        write_json_line(&StreamEvent::Error {
            error_code: "unsupported_op".to_owned(),
        });
        return;
    }
    let clean_text = match validate_translation_input(&req.text) {
        Ok(t) => t,
        Err(_) => {
            write_json_line(&StreamEvent::Error {
                error_code: "invalid_input".to_owned(),
            });
            return;
        }
    };
    let Some(source_lang) = normalize_language_code(&req.source_lang) else {
        write_json_line(&StreamEvent::Error {
            error_code: "invalid_input".to_owned(),
        });
        return;
    };
    let Some(target_lang) = normalize_language_code(&req.target_lang) else {
        write_json_line(&StreamEvent::Error {
            error_code: "invalid_input".to_owned(),
        });
        return;
    };
    if TranslationPreset::parse(&req.preset).is_none() {
        write_json_line(&StreamEvent::Error {
            error_code: "invalid_input".to_owned(),
        });
        return;
    }

    let chunks = split_translation_chunks(clean_text, MAX_TRANSLATE_CHUNK_BYTES);
    let total = chunks.len().max(1) as u32;

    if source_lang == target_lang {
        for (idx, chunk) in chunks.iter().enumerate() {
            write_json_line(&StreamEvent::Chunk {
                completed: (idx + 1) as u32,
                total,
                text: (*chunk).to_owned(),
            });
        }
        write_json_line(&StreamEvent::Done {
            source_lang: source_lang.to_owned(),
            target_lang: target_lang.to_owned(),
        });
        return;
    }

    let model_dir = PathBuf::from(&req.model_dir);
    if !model_dir.is_dir() {
        write_json_line(&StreamEvent::Error {
            error_code: "model_missing".to_owned(),
        });
        return;
    }
    if let Err(code) = verify_manifest_if_present(&model_dir) {
        write_json_line(&StreamEvent::Error {
            error_code: code.to_owned(),
        });
        return;
    }

    // 1. Real ONNX INT8 Encoder-Decoder backend (`opus-mt-*` / `nllb-200-distilled-600M`).
    if has_onnx_pack(&model_dir) {
        let mut owned_translator: Option<OnnxTranslator> = None;
        let translator: &mut OnnxTranslator = if let Some(c) = caches {
            if !c.onnx_models.contains_key(&model_dir) {
                match OnnxTranslator::load(&model_dir, threads) {
                    Ok(t) => {
                        // Keep at most 1 heavy ONNX session warm in RAM at a time.
                        c.onnx_models.clear();
                        c.onnx_models.insert(model_dir.clone(), t);
                    }
                    Err(code) => {
                        write_json_line(&StreamEvent::Error {
                            error_code: code.to_owned(),
                        });
                        return;
                    }
                }
            }
            match c.onnx_models.get_mut(&model_dir) {
                Some(t) => t,
                None => {
                    write_json_line(&StreamEvent::Error {
                        error_code: "model_load_failed".to_owned(),
                    });
                    return;
                }
            }
        } else {
            match OnnxTranslator::load(&model_dir, threads) {
                Ok(t) => owned_translator.insert(t),
                Err(code) => {
                    write_json_line(&StreamEvent::Error {
                        error_code: code.to_owned(),
                    });
                    return;
                }
            }
        };

        for (idx, chunk) in chunks.iter().enumerate() {
            match translator.translate_chunk(chunk.trim(), source_lang, target_lang) {
                Ok(mut piece) => {
                    if chunk.ends_with("\n\n") {
                        piece.push_str("\n\n");
                    } else if chunk.ends_with('\n') {
                        piece.push('\n');
                    } else if idx + 1 < chunks.len() {
                        piece.push(' ');
                    }
                    write_json_line(&StreamEvent::Chunk {
                        completed: (idx + 1) as u32,
                        total,
                        text: piece,
                    });
                }
                Err(code) => {
                    write_json_line(&StreamEvent::Error {
                        error_code: code.to_owned(),
                    });
                    return;
                }
            }
        }
        write_json_line(&StreamEvent::Done {
            source_lang: source_lang.to_owned(),
            target_lang: target_lang.to_owned(),
        });
        return;
    }

    // 2. Offline glossary/pack backend (lightweight packs & deterministic E2E tests).
    let glossary_path = model_dir.join("glossary.json");
    let loaded_pack: GlossaryPack;
    let pack_ref: &GlossaryPack = if let Some(c) = caches {
        if !c.glossaries.contains_key(&glossary_path) {
            const MAX_GLOSSARY_BYTES: u64 = 16 * 1024 * 1024;
            let Ok(raw) = read_file_bounded(&glossary_path, MAX_GLOSSARY_BYTES) else {
                write_json_line(&StreamEvent::Error {
                    error_code: "model_missing".to_owned(),
                });
                return;
            };
            let Ok(parsed) = serde_json::from_slice::<GlossaryPack>(&raw) else {
                write_json_line(&StreamEvent::Error {
                    error_code: "inference_failed".to_owned(),
                });
                return;
            };
            if c.glossaries.len() >= 8 {
                c.glossaries.clear();
            }
            c.glossaries.insert(glossary_path.clone(), parsed);
        }
        &c.glossaries[&glossary_path]
    } else {
        let Ok(raw) = fs::read(&glossary_path) else {
            write_json_line(&StreamEvent::Error {
                error_code: "model_missing".to_owned(),
            });
            return;
        };
        let Ok(parsed) = serde_json::from_slice::<GlossaryPack>(&raw) else {
            write_json_line(&StreamEvent::Error {
                error_code: "inference_failed".to_owned(),
            });
            return;
        };
        loaded_pack = parsed;
        &loaded_pack
    };

    for (idx, chunk) in chunks.iter().enumerate() {
        let translated = translate_chunk_with_glossary(pack_ref, chunk, source_lang, target_lang);
        write_json_line(&StreamEvent::Chunk {
            completed: (idx + 1) as u32,
            total,
            text: translated,
        });
    }
    write_json_line(&StreamEvent::Done {
        source_lang: source_lang.to_owned(),
        target_lang: target_lang.to_owned(),
    });
}

fn handle_request(req: &WorkerRequest, threads: usize) -> WorkerResponse {
    if req.op != "translate" {
        return WorkerResponse::err("unsupported_op");
    }

    let clean_text = match validate_translation_input(&req.text) {
        Ok(t) => t,
        Err(_) => return WorkerResponse::err("invalid_input"),
    };

    let Some(source_lang) = normalize_language_code(&req.source_lang) else {
        return WorkerResponse::err("invalid_input");
    };
    let Some(target_lang) = normalize_language_code(&req.target_lang) else {
        return WorkerResponse::err("invalid_input");
    };
    if TranslationPreset::parse(&req.preset).is_none() {
        return WorkerResponse::err("invalid_input");
    }

    if source_lang == target_lang {
        return WorkerResponse::ok(source_lang, target_lang, clean_text.to_owned());
    }

    let model_dir = PathBuf::from(&req.model_dir);
    if !model_dir.is_dir() {
        return WorkerResponse::err("model_missing");
    }

    if let Err(code) = verify_manifest_if_present(&model_dir) {
        return WorkerResponse::err(code);
    }

    // 1. Real ONNX INT8 Encoder-Decoder backend.
    if has_onnx_pack(&model_dir) {
        let mut translator = match OnnxTranslator::load(&model_dir, threads) {
            Ok(t) => t,
            Err(code) => return WorkerResponse::err(code),
        };
        let chunks = split_translation_chunks(clean_text, MAX_TRANSLATE_CHUNK_BYTES);
        let mut out = String::with_capacity(clean_text.len());
        for (idx, chunk) in chunks.iter().enumerate() {
            match translator.translate_chunk(chunk.trim(), source_lang, target_lang) {
                Ok(piece) => {
                    out.push_str(&piece);
                    if chunk.ends_with("\n\n") {
                        out.push_str("\n\n");
                    } else if chunk.ends_with('\n') {
                        out.push('\n');
                    } else if idx + 1 < chunks.len() {
                        out.push(' ');
                    }
                }
                Err(code) => return WorkerResponse::err(code),
            }
        }
        return WorkerResponse::ok(source_lang, target_lang, out);
    }

    // 2. Local offline glossary/pack backend.
    let glossary_path = model_dir.join("glossary.json");
    if glossary_path.is_file() {
        return run_glossary_translation(&glossary_path, clean_text, source_lang, target_lang);
    }

    WorkerResponse::err("model_missing")
}

/// Verifies file integrity against `manifest.json` if present (`AC-34.2`).
fn verify_manifest_if_present(model_dir: &Path) -> Result<(), &'static str> {
    let manifest_path = model_dir.join("manifest.json");
    if !manifest_path.is_file() {
        return Ok(());
    }
    const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
    let raw =
        read_file_bounded(&manifest_path, MAX_MANIFEST_BYTES).map_err(|_| "checksum_mismatch")?;
    let manifest: ModelManifest = serde_json::from_slice(&raw).map_err(|_| "checksum_mismatch")?;

    for (rel_name, expected_hex) in &manifest.files_blake3 {
        if rel_name.contains("..") || rel_name.contains('/') || rel_name.contains('\\') {
            return Err("checksum_mismatch");
        }
        let target = model_dir.join(rel_name);
        let bytes = fs::read(&target).map_err(|_| "checksum_mismatch")?;
        let actual = blake3::hash(&bytes).to_hex().to_string();
        if !actual.eq_ignore_ascii_case(expected_hex.trim()) {
            return Err("checksum_mismatch");
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct GlossaryPack {
    #[serde(default)]
    exact: HashMap<String, String>,
    #[serde(default)]
    words: HashMap<String, String>,
}

const MAX_GLOSSARY_BYTES: u64 = 16 * 1024 * 1024;

fn read_file_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    let meta = fs::metadata(path)?;
    if meta.len() > max_bytes {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
    }
    let file = fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if (buf.len() as u64) > max_bytes {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
    }
    Ok(buf)
}

fn run_glossary_translation(
    glossary_path: &Path,
    text: &str,
    source_lang: &str,
    target_lang: &str,
) -> WorkerResponse {
    let raw = match read_file_bounded(glossary_path, MAX_GLOSSARY_BYTES) {
        Ok(b) => b,
        Err(_) => return WorkerResponse::err("model_missing"),
    };
    let pack: GlossaryPack = match serde_json::from_slice(&raw) {
        Ok(p) => p,
        Err(_) => return WorkerResponse::err("inference_failed"),
    };

    let pair_key = format!("{source_lang}->{target_lang}:{}", text.to_ascii_lowercase());
    if let Some(hit) = pack.exact.get(&pair_key) {
        return WorkerResponse::ok(source_lang, target_lang, hit.clone());
    }
    if let Some(hit) = pack.exact.get(&text.to_ascii_lowercase()) {
        return WorkerResponse::ok(source_lang, target_lang, hit.clone());
    }

    let chunks = split_translation_chunks(text, MAX_TRANSLATE_CHUNK_BYTES);
    let mut out = String::with_capacity(text.len());
    for chunk in chunks {
        out.push_str(&translate_chunk_with_glossary(
            &pack,
            chunk,
            source_lang,
            target_lang,
        ));
    }

    WorkerResponse::ok(source_lang, target_lang, out)
}

fn translate_chunk_with_glossary(
    pack: &GlossaryPack,
    chunk: &str,
    source_lang: &str,
    target_lang: &str,
) -> String {
    let chunk_trimmed = chunk.trim();
    let chunk_pair = format!(
        "{source_lang}->{target_lang}:{}",
        chunk_trimmed.to_ascii_lowercase()
    );
    if let Some(hit) = pack.exact.get(&chunk_pair) {
        let mut s = hit.clone();
        if chunk.ends_with("\n\n") {
            s.push_str("\n\n");
        } else if chunk.ends_with('\n') {
            s.push('\n');
        }
        return s;
    }

    let mut out = String::with_capacity(chunk.len());
    let mut current_word = String::new();
    let flush_word = |buf: &mut String, dest: &mut String| {
        if buf.is_empty() {
            return;
        }
        let lower = buf.to_ascii_lowercase();
        if let Some(mapped) = pack.words.get(&lower) {
            dest.push_str(mapped);
        } else {
            dest.push_str(buf);
        }
        buf.clear();
    };

    for ch in chunk.chars() {
        if ch.is_alphabetic() {
            current_word.push(ch);
        } else {
            flush_word(&mut current_word, &mut out);
            out.push(ch);
        }
    }
    flush_word(&mut current_word, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_op_and_missing_model_dir() {
        let req = WorkerRequest {
            op: "unknown".to_owned(),
            text: "Hello".to_owned(),
            source_lang: "en".to_owned(),
            target_lang: "id".to_owned(),
            preset: "fast".to_owned(),
            model_dir: "nonexistent".to_owned(),
            stream_chunks: false,
        };
        assert_eq!(
            handle_request(&req, 1).error_code.as_deref(),
            Some("unsupported_op")
        );

        let missing = WorkerRequest {
            op: "translate".to_owned(),
            text: "Hello world".to_owned(),
            source_lang: "en".to_owned(),
            target_lang: "id".to_owned(),
            preset: "fast".to_owned(),
            model_dir: "Z:\\definitely_missing_clipvaz_ml_dir".to_owned(),
            stream_chunks: false,
        };
        assert_eq!(
            handle_request(&missing, 1).error_code.as_deref(),
            Some("model_missing")
        );
    }

    #[test]
    fn verifies_manifest_checksum_and_translates_offline_pack() {
        let dir = std::env::temp_dir().join(format!("clipvaz-ml-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let glossary_bytes = br#"{"exact":{"en->id:hello world":"Halo dunia"},"words":{"hello":"halo","world":"dunia"}}"#;
        fs::write(dir.join("glossary.json"), glossary_bytes).expect("write glossary");
        let digest = blake3::hash(glossary_bytes).to_hex().to_string();
        let manifest = format!(r#"{{"files_blake3":{{"glossary.json":"{digest}"}}}}"#);
        fs::write(dir.join("manifest.json"), manifest).expect("write manifest");

        let req = WorkerRequest {
            op: "translate".to_owned(),
            text: "Hello world".to_owned(),
            source_lang: "en".to_owned(),
            target_lang: "id".to_owned(),
            preset: "fast".to_owned(),
            model_dir: dir.to_string_lossy().into_owned(),
            stream_chunks: false,
        };
        let rep = handle_request(&req, 1);
        assert!(rep.ok);
        assert_eq!(rep.translated_text.as_deref(), Some("Halo dunia"));

        // Corrupt checksum fails closed.
        fs::write(
            dir.join("manifest.json"),
            r#"{"files_blake3":{"glossary.json":"0000000000000000"}}"#,
        )
        .expect("write bad manifest");
        let bad = handle_request(&req, 1);
        assert!(!bad.ok);
        assert_eq!(bad.error_code.as_deref(), Some("checksum_mismatch"));

        let _ = fs::remove_dir_all(&dir);
    }
}
