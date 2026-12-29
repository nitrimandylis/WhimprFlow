//! Local speech-to-text with Cohere Transcribe 2.0.
//!
//! whisper.cpp cannot run this model, so the engine starts llama.cpp's own
//! `llama-server` on a private localhost port and sends it one request per piece
//! of audio. Nothing leaves the machine.

use std::io::Read;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use whimpr_core::asr::{AsrEngine, AsrEngineId, Transcript};

/// The text decoder. This filename is also the model's name in Settings.
pub const MODEL_FILE: &str = "cohere-transcribe-2.0-Q8_0.gguf";
/// The audio encoder, which is most of the download.
pub const ENCODER_FILE: &str = "mmproj-cohere-transcribe-2.0-Q8_0.gguf";
/// Folder inside the models directory holding the llama.cpp build (v1.2.0).
pub const LLAMA_DIR: &str = "llama-b13368";

/// The languages the model was trained on.
const LANGUAGES: &[&str] = &[
    "ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh",
];

const SAMPLE_RATE: usize = 16_000;
/// The server rejects audio longer than 35 s, so longer dictations are split.
const MAX_CHUNK: usize = 30 * SAMPLE_RATE;
const MIN_CHUNK: usize = 15 * SAMPLE_RATE;
/// Shortest piece that may be left at the end. The model can invent a word when
/// it is given a fraction of a second.
const MIN_TAIL: usize = 5 * SAMPLE_RATE;

const START_TIMEOUT: Duration = Duration::from_secs(90);

/// Whether every file the engine needs is in the models directory.
pub fn is_installed(models_dir: &Path) -> bool {
    models_dir.join(MODEL_FILE).exists()
        && models_dir.join(ENCODER_FILE).exists()
        && server_path(models_dir).exists()
}

fn server_path(models_dir: &Path) -> PathBuf {
    models_dir.join(LLAMA_DIR).join("llama-server")
}

/// A running `llama-server`. Dropping it stops the server.
struct Server {
    child: Child,
    url: String,
    api_key: String,
}

impl Server {
    fn start(models_dir: &Path, client: &reqwest::blocking::Client) -> anyhow::Result<Self> {
        // Ask the system for a free port, then release it for the server to use.
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        // The key stops web pages and other apps from using the server.
        let api_key = random_key()?;

        // The shell waits on its stdin, which this process holds open, and stops
        // the server when it closes. That also covers WhimprFlow crashing, which
        // would otherwise leave a 2.5 GB server running.
        let child = Command::new("/bin/sh")
            .arg("-c")
            .arg(r#""$@" & server=$!; cat > /dev/null; kill $server"#)
            .arg("sh")
            .arg(server_path(models_dir))
            .arg("--model")
            .arg(models_dir.join(MODEL_FILE))
            .arg("--mmproj")
            .arg(models_dir.join(ENCODER_FILE))
            .args(["--host", "127.0.0.1", "--no-webui"])
            .args(["--port", &port.to_string()])
            .env("LLAMA_API_KEY", &api_key)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let server = Self {
            child,
            url: format!("http://127.0.0.1:{port}"),
            api_key,
        };

        let started = Instant::now();
        while started.elapsed() < START_TIMEOUT {
            let health = client.get(format!("{}/health", server.url)).send();
            if health.is_ok_and(|r| r.status().is_success()) {
                return Ok(server);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        anyhow::bail!("llama-server was not ready after {}s", START_TIMEOUT.as_secs());
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // Closing stdin tells the shell to stop the server.
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

fn random_key() -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub struct CohereEngine {
    models_dir: PathBuf,
    client: reqwest::blocking::Client,
    server: Mutex<Server>,
    language: RwLock<String>,
}

impl CohereEngine {
    /// Start the server and run one throwaway request, so the first dictation is
    /// not slowed down by Metal compiling its shaders.
    pub fn load(models_dir: &Path) -> anyhow::Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60))
            .no_proxy()
            .build()?;
        let server = Server::start(models_dir, &client)?;
        let engine = Self {
            models_dir: models_dir.to_path_buf(),
            client,
            server: Mutex::new(server),
            language: RwLock::new("en".to_string()),
        };
        engine.transcribe(&[0.0; SAMPLE_RATE])?;
        Ok(engine)
    }

    fn request(&self, server: &Server, body: &serde_json::Value) -> reqwest::Result<reqwest::blocking::Response> {
        self.client
            .post(format!("{}/v1/chat/completions", server.url))
            .bearer_auth(&server.api_key)
            .json(body)
            .send()
    }

    fn transcribe_chunk(&self, pcm16k: &[f32], language: &str) -> anyhow::Result<String> {
        let wav = crate::encode_wav_16k_mono(pcm16k)?;
        let audio = base64::engine::general_purpose::STANDARD.encode(wav);
        // "clean" leaves out filler words and false starts. The other mode,
        // "verbatim", writes every "um".
        let body = serde_json::json!({
            "temperature": 0,
            "messages": [
                { "role": "system", "content": format!("<|clean|><|{language}|>") },
                { "role": "user", "content": [
                    { "type": "input_audio", "input_audio": { "data": audio, "format": "wav" } }
                ]}
            ]
        });

        let mut server = self.server.lock().unwrap_or_else(|e| e.into_inner());
        let mut result = self.request(&server, &body);
        // An error here means no reply arrived, so the server has died or hung.
        // Restart it and try once more rather than lose the dictation.
        if let Err(e) = &result {
            eprintln!("[whimpr] llama-server did not reply ({e}), starting it again");
            *server = Server::start(&self.models_dir, &self.client)?;
            result = self.request(&server, &body);
        }

        let response = result?;
        let status = response.status();
        if !status.is_success() {
            anyhow::bail!("llama-server HTTP {status}: {}", response.text().unwrap_or_default());
        }
        let json: serde_json::Value = response.json()?;
        let text = json["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("llama-server sent no text"))?;
        Ok(text.trim().to_string())
    }
}

impl AsrEngine for CohereEngine {
    fn id(&self) -> AsrEngineId {
        AsrEngineId::CohereTranscribe
    }

    fn set_language(&self, language: &str) {
        if let Ok(mut current) = self.language.write() {
            *current = language.to_string();
        }
    }

    fn transcribe(&self, pcm16k: &[f32]) -> anyhow::Result<Transcript> {
        let setting = self.language.read().map(|l| l.clone()).unwrap_or_default();
        let language = if setting.is_empty() || setting == "auto" {
            "unklang" // the model's own marker for "detect it"
        } else if LANGUAGES.contains(&setting.as_str()) {
            setting.as_str()
        } else {
            anyhow::bail!("Cohere Transcribe does not support the language \"{setting}\"");
        };

        let mut texts = Vec::new();
        for chunk in split_at_pauses(pcm16k) {
            let text = self.transcribe_chunk(chunk, language)?;
            if !text.is_empty() {
                texts.push(text);
            }
        }
        Ok(Transcript {
            text: texts.join(" "),
            confidence: None,
        })
    }
}

/// Split audio into pieces of at most 30 s, cutting at the quietest moment
/// between 15 s and 30 s so a cut does not land in the middle of a word.
fn split_at_pauses(pcm: &[f32]) -> Vec<&[f32]> {
    let window = SAMPLE_RATE / 5; // 200 ms
    let step = SAMPLE_RATE / 50; // 20 ms
    let mut chunks = Vec::new();
    let mut rest = pcm;

    while rest.len() > MAX_CHUNK {
        let last_cut = MAX_CHUNK.min(rest.len() - MIN_TAIL);
        let mut best_cut = last_cut;
        let mut lowest_energy = f32::MAX;
        let mut start = MIN_CHUNK;
        while start + window <= last_cut {
            let energy: f32 = rest[start..start + window].iter().map(|s| s * s).sum();
            if energy < lowest_energy {
                lowest_energy = energy;
                best_cut = start + window / 2;
            }
            start += step;
        }
        let (chunk, remaining) = rest.split_at(best_cut);
        chunks.push(chunk);
        rest = remaining;
    }
    chunks.push(rest);
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_audio_is_not_split() {
        let pcm = vec![0.5; MAX_CHUNK];
        assert_eq!(split_at_pauses(&pcm).len(), 1);
        assert_eq!(split_at_pauses(&[]).len(), 1);
    }

    #[test]
    fn cuts_inside_the_pause() {
        let mut pcm = vec![0.5; 40 * SAMPLE_RATE];
        let pause = 20 * SAMPLE_RATE..20 * SAMPLE_RATE + SAMPLE_RATE / 2;
        pcm[pause.clone()].fill(0.0);
        let chunks = split_at_pauses(&pcm);
        assert_eq!(chunks.len(), 2);
        assert!(pause.contains(&chunks[0].len()));
    }

    #[test]
    fn no_sample_is_lost_and_every_piece_fits() {
        for tenths in (301..2000).step_by(113) {
            let pcm = vec![0.5; tenths * SAMPLE_RATE / 10];
            let chunks = split_at_pauses(&pcm);
            assert_eq!(chunks.iter().map(|c| c.len()).sum::<usize>(), pcm.len());
            assert!(chunks.iter().all(|c| c.len() <= MAX_CHUNK && c.len() >= MIN_TAIL));
        }
    }
}
