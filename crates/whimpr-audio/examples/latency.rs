//! Times how long a microphone takes to deliver its first real audio, opened
//! fresh and then reused while still open.
//! cargo run --release -p whimpr-audio --example latency [-- "<device name>"]
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn main() {
    println!("devices: {:?}", whimpr_audio::input_device_names());
    let device = std::env::args().nth(1).unwrap_or_default();
    for run in 1..=3 {
        let (live_tx, live_rx) = channel();
        let on_live = move || {
            let _ = live_tx.send(());
        };
        let pressed = Instant::now();
        let mic = whimpr_audio::start_on_device(&device, on_live, |_| {}).expect("microphone");
        let fresh = live_rx.recv_timeout(Duration::from_secs(4)).map(|_| pressed.elapsed());
        std::thread::sleep(Duration::from_millis(500));
        let first = mic.take();

        // Audio that arrives between utterances must not leak into the next one.
        std::thread::sleep(Duration::from_secs(2));
        assert!(mic.can_reuse(&device));
        let pressed = Instant::now();
        mic.resume();
        let reused = live_rx.recv_timeout(Duration::from_secs(4)).map(|_| pressed.elapsed());
        std::thread::sleep(Duration::from_millis(500));
        let second = mic.stop();
        assert!(second.duration_secs() < 1.0, "old audio leaked: {} s", second.duration_secs());

        println!(
            "run {run}: fresh {fresh:?} ({:.2} s kept), reused {reused:?} ({:.2} s kept)",
            first.duration_secs(),
            second.duration_secs()
        );
        std::thread::sleep(Duration::from_secs(3));
    }
}
