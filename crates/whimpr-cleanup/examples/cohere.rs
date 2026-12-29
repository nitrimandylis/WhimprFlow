//! Transcribe 16 kHz mono WAV files with the Cohere engine, one line per file.
//! Usage: cargo run --release -p whimpr-cleanup --example cohere -- <models dir> <language> <wav>...

// The Cohere engine only exists on macOS, but tests build this file everywhere.
#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    use whimpr_core::AsrEngine;

    let args: Vec<String> = std::env::args().skip(1).collect();
    anyhow::ensure!(args.len() >= 3, "usage: cohere <models dir> <language> <wav>...");
    let engine = whimpr_cleanup::cohere::CohereEngine::load(args[0].as_ref())?;
    engine.set_language(&args[1]);
    for path in &args[2..] {
        let mut reader = hound::WavReader::open(path)?;
        let samples: Result<Vec<i16>, _> = reader.samples::<i16>().collect();
        let pcm: Vec<f32> = samples?.iter().map(|s| *s as f32 / i16::MAX as f32).collect();
        let started = std::time::Instant::now();
        let text = engine.transcribe(&pcm)?.text;
        eprintln!("{:.1}s audio in {:.2}s", pcm.len() as f32 / 16000.0, started.elapsed().as_secs_f32());
        println!("{text}");
    }
    Ok(())
}
