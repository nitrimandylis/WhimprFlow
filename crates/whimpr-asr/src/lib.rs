//! Local speech-to-text via whisper.cpp (whisper-rs), implementing
//! [`whimpr_core::AsrEngine`]. Expects 16 kHz mono f32 samples.

use std::path::Path;
use std::sync::RwLock;

use whimpr_core::asr::{AsrCaps, AsrEngine, AsrEngineId, Transcript};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

/// A loaded whisper model ready to transcribe utterances.
pub struct WhisperEngine {
    ctx: WhisperContext,
    /// Whisper language code, or "auto" to let the model detect it. Held behind a
    /// lock so it can be changed from the Hub without reloading the model, which
    /// takes about a second.
    language: RwLock<String>,
}

impl WhisperEngine {
    /// Load a GGML/GGUF whisper model from `model_path`.
    pub fn load(model_path: &Path) -> anyhow::Result<Self> {
        let path = model_path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("model path is not valid UTF-8"))?;
        let ctx = WhisperContext::new_with_params(path, WhisperContextParameters::default())
            .map_err(|e| anyhow::anyhow!("failed to load whisper model: {e}"))?;
        Ok(Self {
            ctx,
            language: RwLock::new("en".to_string()),
        })
    }

    /// Set the spoken language. Only has an effect with a multilingual model —
    /// the `.en` builds ignore it and always transcribe English.
    pub fn set_language(&self, language: &str) {
        if let Ok(mut g) = self.language.write() {
            *g = language.to_string();
        }
    }
}

impl AsrEngine for WhisperEngine {
    fn id(&self) -> AsrEngineId {
        AsrEngineId::WhisperCpp
    }

    fn caps(&self) -> AsrCaps {
        AsrCaps {
            supports_streaming: false,
        }
    }

    fn set_language(&self, language: &str) {
        if let Ok(mut g) = self.language.write() {
            *g = language.to_string();
        }
    }

    fn transcribe(&self, pcm16k: &[f32]) -> anyhow::Result<Transcript> {
        let mut state = self
            .ctx
            .create_state()
            .map_err(|e| anyhow::anyhow!("whisper create_state: {e}"))?;

        // Bound before `params` so the borrow passed to set_language outlives it.
        let language = self
            .language
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "en".to_string());

        let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        // `None` puts whisper into auto-detect.
        if language == "auto" {
            params.set_language(None);
        } else {
            params.set_language(Some(&language));
        }
        params.set_translate(false);
        params.set_print_special(false);
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_suppress_blank(true);
        // Multi-segment mode. Single-segment mode was tried to stop short clips
        // repeating a sentence, but on dictations past ~30 s it silently drops
        // whole sentences mid-clip (a 44 s test clip lost 25 words; with this off
        // it lost 1). Short clips were re-checked with this off and did not repeat.
        params.set_single_segment(false);
        params.set_no_context(true);

        state
            .full(params, pcm16k)
            .map_err(|e| anyhow::anyhow!("whisper full: {e}"))?;

        let n = state
            .full_n_segments()
            .map_err(|e| anyhow::anyhow!("whisper n_segments: {e}"))?;
        let mut text = String::new();
        for i in 0..n {
            if let Ok(seg) = state.full_get_segment_text(i) {
                text.push_str(&seg);
            }
        }

        Ok(Transcript {
            text: text.trim().to_string(),
            confidence: None,
        })
    }
}
