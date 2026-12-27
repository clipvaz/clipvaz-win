//! Real ONNX INT8 Encoder-Decoder translation engine for `clipvaz-ml.exe` (`FR-34`).
//!
//! Supports both:
//! - **Fast (`marian`)**: `Xenova/opus-mt-*` (Opus-MT / Bergamot INT8)
//! - **High Quality (`m2m_100`)**: `Xenova/nllb-200-distilled-600M` (200-language INT8)
//!
//! Never logs clipboard text or translation outputs (`NFR-07`).

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use clipvaz_core::translation::find_language;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::Tensor;
use serde::Deserialize;
use tokenizers::Tokenizer;

#[derive(Debug, Deserialize)]
struct ModelConfig {
    #[serde(default)]
    model_type: String,
    #[serde(default)]
    decoder_start_token_id: Option<i64>,
    #[serde(default)]
    eos_token_id: Option<i64>,
    #[serde(default)]
    pad_token_id: Option<i64>,
    #[serde(default)]
    max_length: Option<usize>,
}

/// Cached ONNX encoder + decoder sessions + HuggingFace tokenizer for one model pack directory.
pub struct OnnxTranslator {
    config: ModelConfig,
    tokenizer: Tokenizer,
    encoder: Session,
    decoder: Session,
    decoder_wants_encoder_mask: bool,
}

impl OnnxTranslator {
    /// Loads `config.json`, `tokenizer.json`, `encoder_model_quantized.onnx`, and
    /// `decoder_model_quantized.onnx` with bounded CPU threads.
    pub fn load(model_dir: &Path, threads: usize) -> Result<Self, &'static str> {
        let cfg_raw = fs::read(model_dir.join("config.json")).map_err(|_| "model_missing")?;
        let config: ModelConfig =
            serde_json::from_slice(&cfg_raw).map_err(|_| "inference_failed")?;

        let tok_raw = fs::read(model_dir.join("tokenizer.json")).map_err(|_| "model_missing")?;
        let tok_sanitized = sanitize_tokenizer_json(&tok_raw);
        let tokenizer = Tokenizer::from_bytes(&tok_sanitized).map_err(|_| "inference_failed")?;

        let intra = threads.clamp(1, 4);
        static ORT_ENV: OnceLock<Result<ort::environment::Environment, &'static str>> =
            OnceLock::new();
        let env = ORT_ENV
            .get_or_init(|| ort::init().build().map_err(|_| "inference_failed"))
            .as_ref()
            .map_err(|&e| e)?;
        let encoder = Session::builder(env)
            .map_err(|_| "inference_failed")?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|_| "inference_failed")?
            .with_intra_threads(intra)
            .map_err(|_| "inference_failed")?
            .commit_from_file(model_dir.join("encoder_model_quantized.onnx"))
            .map_err(|_| "inference_failed")?;

        let decoder = Session::builder(env)
            .map_err(|_| "inference_failed")?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|_| "inference_failed")?
            .with_intra_threads(intra)
            .map_err(|_| "inference_failed")?
            .commit_from_file(model_dir.join("decoder_model_quantized.onnx"))
            .map_err(|_| "inference_failed")?;

        let decoder_wants_encoder_mask = decoder
            .inputs()
            .iter()
            .any(|inp| inp.name() == "encoder_attention_mask");

        Ok(Self {
            config,
            tokenizer,
            encoder,
            decoder,
            decoder_wants_encoder_mask,
        })
    }

    /// Translates one bounded text chunk (`<= 1500` bytes) using greedy encoder-decoder inference.
    pub fn translate_chunk(
        &mut self,
        text: &str,
        source_lang: &str,
        target_lang: &str,
    ) -> Result<String, &'static str> {
        let is_nllb = self.config.model_type.eq_ignore_ascii_case("m2m_100");
        let encoding = self
            .tokenizer
            .encode(text, true)
            .map_err(|_| "inference_failed")?;

        let mut input_ids: Vec<i64> = encoding.get_ids().iter().map(|&id| i64::from(id)).collect();
        if input_ids.is_empty() {
            return Ok(String::new());
        }
        // Truncate safely to model max_length (512 tokens).
        let max_src = self.config.max_length.unwrap_or(512).min(512);
        if input_ids.len() > max_src {
            input_ids.truncate(max_src);
        }

        // For NLLB-200 (`m2m_100`), prepend source BCP-47 language token if not already present.
        if is_nllb
            && let Some(src_info) = find_language(source_lang)
            && let Some(src_tok) = self.tokenizer.token_to_id(src_info.nllb_code)
            && input_ids.first().copied() != Some(i64::from(src_tok))
        {
            input_ids.insert(0, i64::from(src_tok));
            if input_ids.len() > max_src {
                input_ids.truncate(max_src);
            }
        }

        let seq_len = input_ids.len();
        let attn_mask: Vec<i64> = vec![1i64; seq_len];

        let enc_ids_val =
            Tensor::from_array(([1usize, seq_len], input_ids)).map_err(|_| "inference_failed")?;
        let enc_mask_val = Tensor::from_array(([1usize, seq_len], attn_mask.clone()))
            .map_err(|_| "inference_failed")?;

        let enc_outputs = self
            .encoder
            .run(ort::inputs![
                "input_ids" => enc_ids_val,
                "attention_mask" => enc_mask_val,
            ])
            .map_err(|_| "inference_failed")?;

        if enc_outputs.len() == 0 {
            return Err("inference_failed");
        }
        let (hidden_shape, hidden_slice) = enc_outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|_| "inference_failed")?;
        let hidden_dims: Vec<usize> = hidden_shape
            .iter()
            .map(|&d| usize::try_from(d).map_err(|_| "inference_failed"))
            .collect::<Result<_, _>>()?;
        let hidden_data: Vec<f32> = hidden_slice.to_vec();
        drop(enc_outputs);

        let eos_id = self.config.eos_token_id.unwrap_or(0);
        let pad_id = self.config.pad_token_id.unwrap_or(eos_id);
        let start_id = self.config.decoder_start_token_id.unwrap_or(pad_id);

        let mut dec_ids: Vec<i64> = vec![start_id];
        // For NLLB-200 (`m2m_100`), force target BCP-47 language token as the first generated token.
        if is_nllb
            && let Some(tgt_info) = find_language(target_lang)
            && let Some(tgt_tok) = self.tokenizer.token_to_id(tgt_info.nllb_code)
        {
            dec_ids.push(i64::from(tgt_tok));
        }

        let max_new_tokens = (seq_len * 3).clamp(32, 400);
        let mut generated: Vec<u32> = Vec::with_capacity(max_new_tokens.min(128));
        let mut repeat_streak = 0u32;
        let mut last_tok: i64 = -1;

        for _ in 0..max_new_tokens {
            let dec_len = dec_ids.len();
            let dec_ids_val = Tensor::from_array(([1usize, dec_len], dec_ids.clone()))
                .map_err(|_| "inference_failed")?;
            let hidden_val = Tensor::from_array((hidden_dims.clone(), hidden_data.clone()))
                .map_err(|_| "inference_failed")?;

            let dec_outputs = if self.decoder_wants_encoder_mask {
                let enc_mask_val = Tensor::from_array(([1usize, seq_len], attn_mask.clone()))
                    .map_err(|_| "inference_failed")?;
                self.decoder
                    .run(ort::inputs![
                        "input_ids" => dec_ids_val,
                        "encoder_hidden_states" => hidden_val,
                        "encoder_attention_mask" => enc_mask_val,
                    ])
                    .map_err(|_| "inference_failed")?
            } else {
                self.decoder
                    .run(ort::inputs![
                        "input_ids" => dec_ids_val,
                        "encoder_hidden_states" => hidden_val,
                    ])
                    .map_err(|_| "inference_failed")?
            };

            if dec_outputs.len() == 0 {
                return Err("inference_failed");
            }
            let (logits_shape, logits_slice) = dec_outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|_| "inference_failed")?;
            if logits_shape.len() != 3 {
                return Err("inference_failed");
            }
            let vocab_size = usize::try_from(logits_shape[2]).map_err(|_| "inference_failed")?;
            let last_step_offset = (dec_len - 1)
                .checked_mul(vocab_size)
                .ok_or("inference_failed")?;
            let end_offset = last_step_offset
                .checked_add(vocab_size)
                .ok_or("inference_failed")?;
            let step_logits = logits_slice
                .get(last_step_offset..end_offset)
                .ok_or("inference_failed")?;

            // Greedy argmax over the vocabulary for the latest decoder step.
            let mut best_id = 0usize;
            let mut best_val = f32::NEG_INFINITY;
            for (idx, &val) in step_logits.iter().enumerate() {
                if val > best_val {
                    best_val = val;
                    best_id = idx;
                }
            }
            let next_id = best_id as i64;
            if next_id == eos_id {
                break;
            }
            // Guard against degenerate repetition loops.
            if next_id == last_tok {
                repeat_streak += 1;
                if repeat_streak >= 6 {
                    break;
                }
            } else {
                repeat_streak = 0;
                last_tok = next_id;
            }

            dec_ids.push(next_id);
            if next_id != pad_id && next_id >= 0 {
                generated.push(next_id as u32);
            }
        }

        let decoded = self
            .tokenizer
            .decode(&generated, true)
            .map_err(|_| "inference_failed")?;
        Ok(decoded.trim().to_owned())
    }
}

/// Sanitizes HuggingFace `transformers.js` `tokenizer.json` quirks (such as `Xenova/opus-mt-*`
/// exporting `{"type": "Precompiled", "precompiled_charsmap": null}`, which causes the Rust
/// `tokenizers` crate to panic during deserialization).
fn sanitize_tokenizer_json(raw: &[u8]) -> Vec<u8> {
    let Ok(mut root) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return raw.to_vec();
    };
    if let Some(norm) = root.get_mut("normalizer")
        && sanitize_normalizer_value(norm)
        && let Ok(fixed) = serde_json::to_vec(&root)
    {
        return fixed;
    }
    raw.to_vec()
}

fn sanitize_normalizer_value(val: &mut serde_json::Value) -> bool {
    let Some(obj) = val.as_object_mut() else {
        return false;
    };
    if obj.get("type").and_then(|t| t.as_str()) == Some("Precompiled")
        && obj
            .get("precompiled_charsmap")
            .is_some_and(serde_json::Value::is_null)
    {
        *val = serde_json::Value::Null;
        return true;
    }
    if let Some(seq) = obj.get_mut("normalizers").and_then(|v| v.as_array_mut()) {
        let mut changed = false;
        seq.retain_mut(|child| {
            let mut copy = child.clone();
            if sanitize_normalizer_value(&mut copy) {
                changed = true;
                if copy.is_null() {
                    return false;
                }
                *child = copy;
            }
            true
        });
        return changed;
    }
    false
}
