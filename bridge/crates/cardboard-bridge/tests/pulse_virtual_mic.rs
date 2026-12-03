//! Exercises a real PulseAudio server, not a mocked source. CI starts a
//! private daemon with a separate default source before invoking this test.
#![cfg(target_os = "linux")]
use cardboard_bridge::audio::linux_virtual_mic::LinuxVirtualMic;
use std::process::{Command, Stdio};
use std::time::Duration;

fn pactl(args: &[&str]) -> String {
    let result = Command::new("pactl").args(args).output().expect("pactl installed");
    assert!(result.status.success(), "pactl failed: {}", String::from_utf8_lossy(&result.stderr));
    String::from_utf8_lossy(&result.stdout).trim().to_string()
}

#[test]
fn creates_records_and_removes_a_real_source_without_changing_default() {
    if std::env::var_os("CBPP_TEST_PULSE").is_none() { return; }
    let default_before = pactl(&["get-default-source"]);
    for _ in 0..2 {
        let mut mic = LinuxVirtualMic::create().expect("create virtual source");
        let name = mic.source_name().to_string();
        assert!(pactl(&["list", "short", "sources"]).contains(&name));
        assert_eq!(pactl(&["get-default-source"]), default_before);
        assert!(mic.write_frame(&[0; 4]).is_err());

        // parec opens the OS recording endpoint an ordinary application uses.
        // A bounded timeout prevents a broken daemon from hanging the suite.
        let reader = Command::new("timeout").args(["4s", "parec", "--raw", "--format=s16le", "--rate=48000", "--channels=1", "--device", &name])
            .stdout(Stdio::piped()).stderr(Stdio::null()).spawn().expect("start recording application");
        std::thread::sleep(Duration::from_millis(300));
        let mut frame = vec![0u8; 1920];
        for sample in frame.chunks_exact_mut(2) { sample.copy_from_slice(&[0x34, 0x12]); }
        let mut accepted = 0;
        for _ in 0..100 {
            if mic.write_frame(&frame).expect("write virtual microphone") { accepted += 1; }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(accepted > 0, "no audio was accepted");
        let output = reader.wait_with_output().expect("recorded output");
        assert!(output.stdout.windows(64).any(|w| w.chunks_exact(2).all(|s| s == [0x34, 0x12])),
            "recording client did not receive the injected PCM ({} bytes)", output.stdout.len());
        drop(mic);
        assert!(!pactl(&["list", "short", "sources"]).contains(&name), "source leaked after shutdown");
        assert_eq!(pactl(&["get-default-source"]), default_before);
    }
}
