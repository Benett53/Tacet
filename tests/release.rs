//! Mutes must not outlive Tacet. Needs a sound server of its own, never the
//! one of the desktop session:
//!
//!   tools/isolated-audio.sh cargo test --test release -- --ignored

use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, Instant};

use tacet::audio::{self, AudioHandle, Command, Event, Rules};

const APP: &str = "tacet-test-app";

fn pactl(args: &[&str]) -> String {
    let output = Process::new("pactl").args(args).output().expect("pactl");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Index and mute state of the probe's recording stream.
fn probe_stream() -> Option<(u32, bool)> {
    let list: serde_json::Value =
        serde_json::from_str(&pactl(&["--format=json", "list", "source-outputs"])).ok()?;
    let stream = list
        .as_array()?
        .iter()
        .find(|stream| stream["properties"]["application.name"] == APP)?;
    Some((stream["index"].as_u64()? as u32, stream["mute"].as_bool()?))
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A program recording from the default input.
struct Probe(Child);

impl Probe {
    fn start() -> Self {
        let child = Process::new("parec")
            .arg(format!("--client-name={APP}"))
            .stdout(Stdio::null())
            .spawn()
            .expect("parec");
        until("probe records", || probe_stream().is_some());
        // WirePlumber applies its stored state just after the stream appears.
        std::thread::sleep(Duration::from_millis(500));
        Self(child)
    }

    fn muted() -> bool {
        probe_stream().expect("probe stream").1
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        until("probe gone", || probe_stream().is_none());
    }
}

fn start(ledger: &std::path::Path, blocked: Option<&str>) -> AudioHandle {
    let engine = audio::spawn(ledger.to_path_buf(), || {});
    let mut rules = Rules::default();
    rules.blocked.extend(blocked.map(str::to_string));
    engine.send(Command::Rules(rules));
    engine
}

fn program_key(engine: &AudioHandle) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(Event::Snapshot(snapshot)) =
            engine.events.recv_timeout(Duration::from_millis(100))
            && let Some(recorder) = snapshot.recorders.first()
        {
            return recorder.key.clone();
        }
    }
    panic!("the probe was not listed");
}

#[test]
#[ignore = "needs tools/isolated-audio.sh"]
fn mutes_are_given_back() {
    assert_eq!(
        std::env::var("TACET_ISOLATED_AUDIO").as_deref(),
        Ok("1"),
        "run through tools/isolated-audio.sh"
    );
    pactl(&[
        "load-module",
        "module-null-sink",
        "media.class=Audio/Source/Virtual",
        "sink_name=testmic",
    ]);
    pactl(&["set-default-source", "testmic"]);
    let dir = std::env::temp_dir().join(format!("tacet-release-{}", std::process::id()));
    let ledger = dir.join("muted.json");

    // Blocked, still recording when Tacet quits.
    let key = {
        let probe = Probe::start();
        let engine = start(&ledger, None);
        let key = program_key(&engine);
        drop(engine);

        let engine = start(&ledger, Some(&key));
        until("blocked", Probe::muted);
        assert!(ledger.exists());
        drop(engine);
        assert!(!Probe::muted(), "quitting unmutes a running program");
        assert!(!ledger.exists());
        drop(probe);
        key
    };

    // Blocked, gone again before Tacet quits.
    {
        let engine = start(&ledger, Some(&key));
        let probe = Probe::start();
        until("blocked", Probe::muted);
        drop(probe);
        drop(engine);
        let _probe = Probe::start();
        assert!(!Probe::muted(), "quitting unmutes a closed program");
        assert!(!ledger.exists());
    }

    // What a crash leaves behind: a stored mute and a note of it.
    {
        let probe = Probe::start();
        let (index, _) = probe_stream().expect("probe stream");
        pactl(&["set-source-output-mute", &index.to_string(), "1"]);
        std::thread::sleep(Duration::from_millis(300));
        drop(probe);
        let probe = Probe::start();
        assert!(Probe::muted(), "WirePlumber restores the mute");
        drop(probe);

        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &ledger,
            format!(
                r#"[{{"program":"{key}","property":"application.name","value":"{APP}","channels":2}}]"#
            ),
        )
        .unwrap();
        let engine = start(&ledger, None);
        until("cleaned up", || !ledger.exists());
        drop(engine);
        let _probe = Probe::start();
        assert!(!Probe::muted(), "the next start cleans up");
    }

    let _ = std::fs::remove_dir_all(dir);
}
