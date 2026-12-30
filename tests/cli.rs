//! Real executable tests with a private XDG tree and fake desktop commands.
//! No display mutation, keyboard injection or interactive dialog reaches KDE.
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

struct Fixture {
    root: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "multideck-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(root.join("mock")).unwrap();
        fs::create_dir_all(root.join("config/Multi-Deck")).unwrap();
        fs::create_dir_all(root.join("data/Multi-Deck")).unwrap();
        let fixture = Self { root };
        fixture.write(
            "config/Multi-Deck/config.json",
            &json!({
                "language":"en", "referenceMonitor":"UNKNOWN#TEST-B", "zoom":{"enabled":false},
                "monitors":{"UNKNOWN#TEST-A":{"scaleOverride":2.0}}, "scaling":{"mode":"off"}
            }),
        );
        fixture.write(
            "data/Multi-Deck/state.json",
            &json!({"setupCompleted":true}),
        );
        fixture.topology(2.0, 1320);
        fs::copy(
            fixture.root.join("outputs.json"),
            fixture.root.join("scaled.json"),
        )
        .unwrap();
        fixture.topology(1.0, 2600);
        fs::copy(
            fixture.root.join("outputs.json"),
            fixture.root.join("restored.json"),
        )
        .unwrap();
        fixture.script(
            "kscreen-doctor",
            r#"
if [ "$1" = '-j' ]; then
    if [ -f "$FIXTURE/query-fails" ]; then exit 7; fi
    cat "$FIXTURE/outputs.json"
    exit 0
fi
printf '%s\n' "$*" >> "$FIXTURE/applied"
if [ -f "$FIXTURE/apply-fails" ]; then echo 'simulated compositor refusal' >&2; exit 9; fi
if [ -f "$FIXTURE/ignore-apply" ]; then exit 0; fi
case "$*" in
    *output.TEST-A.scale.2*) cp "$FIXTURE/scaled.json" "$FIXTURE/outputs.json";;
    *) cp "$FIXTURE/restored.json" "$FIXTURE/outputs.json";;
esac
exit 0
"#,
        );
        for name in ["kpackagetool6", "kwriteconfig6", "qdbus6"] {
            fixture.script(
                name,
                "printf '%s\\n' \"$0 $*\" >> \"$FIXTURE/desktop-commands\"\nexit 0\n",
            );
        }
        for name in ["kdialog", "ydotool", "kdotool"] {
            fixture.script(
                name,
                "echo 'unexpected interactive/input command' >&2\nexit 99\n",
            );
        }
        fixture
    }
    fn script(&self, name: &str, script: &str) {
        let path = self.root.join("mock").join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn write(&self, path: &str, value: &Value) {
        fs::write(self.root.join(path), value.to_string()).unwrap();
    }
    fn topology(&self, scale: f64, second_x: i64) {
        let output = |name, scale, x| {
            json!({"name":name,"connected":true,"enabled":true,"scale":scale,
            "currentModeId":"1","modes":[{"id":"1","size":{"width":2560,"height":1440}}],"pos":{"x":x,"y":80}})
        };
        self.write(
            "outputs.json",
            &json!({"outputs":[output("TEST-A",scale,40),output("TEST-B",1.0,second_x)]}),
        );
    }
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("HOME", &self.root)
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("FIXTURE", &self.root)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("mock").display()),
            )
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/nonexistent-multideck-test-bus",
            );
        command
    }
    fn run(&self, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_multideck"))
            .args(args)
            .output()
            .unwrap()
    }
    fn state(&self) -> Value {
        serde_json::from_slice(&fs::read(self.root.join("data/Multi-Deck/state.json")).unwrap())
            .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}
fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn dry_run_never_mutates_or_records_a_backup() {
    let f = Fixture::new();
    let before = f.state();
    let output = success(f.run(&["--apply", "--dry-run"]));
    assert!(output.contains("output.TEST-A.scale.2"));
    assert!(output.contains("output.TEST-B.position.1320,80"));
    assert!(!f.root.join("applied").exists());
    assert_eq!(f.state(), before);
    for verb in ["install", "setup", "daemon", "diagnose"] {
        assert_eq!(f.run(&[verb, "--dry-run"]).status.code(), Some(2));
    }
    assert!(!f.root.join("desktop-commands").exists());
}

#[test]
fn apply_then_restore_preserves_original_scale_and_exact_positions() {
    let f = Fixture::new();
    success(f.run(&["apply"]));
    assert_eq!(f.state()["originalScales"]["TEST-A"], 1.0);
    assert_eq!(f.state()["originalPositions"]["TEST-B"], json!([2600, 80]));
    f.topology(2.0, 1320);
    success(f.run(&["restore"]));
    let commands = fs::read_to_string(f.root.join("applied")).unwrap();
    assert!(commands
        .lines()
        .last()
        .unwrap()
        .contains("output.TEST-A.scale.1"));
    assert!(commands
        .lines()
        .last()
        .unwrap()
        .contains("output.TEST-B.position.2600,80"));
    assert_eq!(f.state()["originalScales"]["TEST-A"], 1.0);
}

#[test]
fn unreadable_or_unsavable_backup_prevents_apply() {
    let f = Fixture::new();
    fs::write(f.root.join("data/Multi-Deck/state.json"), "{broken").unwrap();
    assert!(!f.run(&["apply"]).status.success());
    assert!(!f.root.join("applied").exists());
    assert_eq!(
        fs::read_to_string(f.root.join("data/Multi-Deck/state.json")).unwrap(),
        "{broken"
    );
    fs::remove_file(f.root.join("data/Multi-Deck/state.json")).unwrap();
    fs::create_dir(f.root.join("data/Multi-Deck/state.json")).unwrap();
    assert!(!f.run(&["apply"]).status.success());
    assert!(!f.root.join("applied").exists());
}

#[test]
fn failed_restore_and_purge_return_failure_and_retain_recovery_files() {
    let f = Fixture::new();
    success(f.run(&["apply"]));
    f.topology(2.0, 1320);
    fs::write(f.root.join("apply-fails"), "").unwrap();
    assert!(!f.run(&["restore"]).status.success());
    assert!(!f.run(&["purge"]).status.success());
    assert!(f.root.join("data/Multi-Deck/state.json").exists());
    assert!(f.root.join("config/Multi-Deck/config.json").exists());
    assert!(!f.root.join("desktop-commands").exists());
}

#[test]
fn query_failure_is_not_reported_as_nothing_to_do() {
    let f = Fixture::new();
    fs::write(f.root.join("query-fails"), "").unwrap();
    assert!(!f.run(&["status"]).status.success());
    assert!(!f.run(&["apply"]).status.success());
}

#[test]
fn installed_binary_can_reinstall_itself() {
    let f = Fixture::new();
    let output = success(f.run(&["install"]));
    let exe = f.root.join("data/Multi-Deck/bin/multideck");
    assert!(output.contains(exe.to_str().unwrap()));
    assert!(!output.contains("multideck-run"));
    success(
        f.command(exe.to_str().unwrap())
            .arg("install")
            .output()
            .unwrap(),
    );
    success(
        f.command(exe.to_str().unwrap())
            .arg("--help")
            .output()
            .unwrap(),
    );
    let desktop = fs::read_to_string(f.root.join("config/autostart/multideck.desktop")).unwrap();
    assert!(desktop.contains(&format!("Exec=\"{}\"", exe.display())));
}

#[test]
fn daemon_bus_failure_does_not_apply_startup_scales() {
    let f = Fixture::new();
    let mut cfg: Value =
        serde_json::from_slice(&fs::read(f.root.join("config/Multi-Deck/config.json")).unwrap())
            .unwrap();
    cfg["scaling"]["mode"] = json!("watch");
    f.write("config/Multi-Deck/config.json", &cfg);
    assert!(!f.run(&["daemon"]).status.success());
    assert!(!f.root.join("applied").exists());
}

#[test]
fn private_dbus_daemon_supports_pause_reload_single_instance_and_sigterm() {
    let f = Fixture::new();
    let script = r#"
set -eu
"$1" daemon > "$FIXTURE/daemon-output" 2>&1 &
agent=$!
trap 'kill -TERM "$agent" 2>/dev/null || true; wait "$agent" 2>/dev/null || true' EXIT
call() { gdbus call --session --dest org.multideck.Agent --object-path /org/multideck/Agent --method "org.multideck.Agent1.$@"; }
ready=false
for i in $(seq 1 50); do
    if call GetEnabled > "$FIXTURE/reply" 2>/dev/null; then ready=true; break; fi
    sleep 0.1
done
[ "$ready" = true ]
[ "$(cat "$FIXTURE/reply")" = '(true,)' ]
case "$(call GetWindowCorrection TEST-B TEST-A code editor)" in *'"factor":2.0'*) ;; *) exit 20;; esac
case "$(call GetWindowCorrection TEST-A TEST-B code editor)" in *'"factor":0.5'*) ;; *) exit 21;; esac
case "$(call GetWindowCorrection TEST-A TEST-B code steam)" in *'"factor":1.0'*) ;; *) exit 22;; esac
call SetEnabled false
case "$(call GetWindowCorrection TEST-A TEST-B code editor)" in *'"factor":1.0'*) ;; *) exit 23;; esac
[ "$(call GetEnabled)" = '(false,)' ]
case "$(call GetCorrectionConfig)" in *'"mode":"off"'*) ;; *) exit 11;; esac
"$1" daemon > "$FIXTURE/second-output"
case "$(cat "$FIXTURE/second-output")" in *'already running'*) ;; *) exit 12;; esac
call SetEnabled true
# Fit-only placement must be distinguishable from a paused or excluded window.
printf '%s' '{"windowScaling":{"fitOnly":true},"zoom":{"enabled":false},"monitors":{"UNKNOWN#TEST-A":{"scaleOverride":2.0}},"referenceMonitor":"UNKNOWN#TEST-B"}' > "$XDG_CONFIG_HOME/Multi-Deck/config.json"
for i in $(seq 1 50); do
    case "$(call GetWindowCorrection TEST-A TEST-B Chatgpt desktop)" in *'"fitOnly":true'*) break;; esac
    sleep 0.1
done
case "$(call GetWindowCorrection TEST-A TEST-B Chatgpt desktop)" in *'"factor":1.0'*'"fitOnly":true'*) ;; *) exit 24;; esac
case "$(call GetWindowCorrection TEST-B TEST-A code editor)" in *'"fitOnly":true'*) ;; *) exit 25;; esac
case "$(call GetWindowCorrection TEST-B TEST-A code steam)" in *'"fitOnly":false'*) ;; *) exit 26;; esac
case "$(call GetWindowCorrection TEST-B missing code editor)" in *'"fitOnly":false'*) ;; *) exit 27;; esac
call SetEnabled false
case "$(call GetWindowCorrection TEST-A TEST-B Chatgpt desktop)" in *'"fitOnly":false'*) ;; *) exit 28;; esac
call SetEnabled true
printf '%s' '{"enabled":false,"scaling":{"mode":"off"},"zoom":{"enabled":false}}' > "$XDG_CONFIG_HOME/Multi-Deck/config.json"
reloaded=false
for i in $(seq 1 70); do
    if [ "$(call GetEnabled)" = '(false,)' ]; then reloaded=true; break; fi
    sleep 0.1
done
[ "$reloaded" = true ]
# Let the separate config-triggered refresh finish before testing topology-only detection.
sleep 2
# A mode/scale change without an EDID change must refresh the resident model.
cp "$FIXTURE/scaled.json" "$FIXTURE/outputs.json"
refreshed=false
for i in $(seq 1 100); do
    case "$(call GetOutputInfo)" in *'"currentScale":2.0'*) refreshed=true; break;; esac
    sleep 0.1
done
[ "$refreshed" = true ]
kill -TERM "$agent"
wait "$agent"
trap - EXIT
"#;
    let output = f
        .command("timeout")
        .args([
            "20",
            "dbus-run-session",
            "--",
            "sh",
            "-c",
            script,
            "test",
            env!("CARGO_BIN_EXE_multideck"),
        ])
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .output()
        .unwrap();
    if !output.status.success() {
        panic!(
            "IPC smoke failed: {:?}\n{}\n{}\ndaemon: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            fs::read_to_string(f.root.join("daemon-output")).unwrap_or_default()
        );
    }
    assert!(!f.root.join("applied").exists());
}

#[test]
fn status_shows_window_preferences_without_changing_output_targets() {
    let f = Fixture::new();
    let before = success(f.run(&["apply", "--dry-run"]));
    let path = "config/Multi-Deck/config.json";
    let mut cfg: Value = serde_json::from_slice(&fs::read(f.root.join(path)).unwrap()).unwrap();
    cfg["monitors"]["UNKNOWN#TEST-A"]["windowSizePercent"] = json!(110);
    f.write(path, &cfg);
    let status = success(f.run(&["status"]));
    assert!(status.contains("Window size"));
    assert!(status
        .lines()
        .any(|line| line.starts_with("TEST-A") && line.contains("110%")));
    assert_eq!(success(f.run(&["apply", "--dry-run"])), before);
    assert!(!f.root.join("applied").exists());
}

#[test]
fn malformed_config_is_preserved_and_never_activates_corrections() {
    let f = Fixture::new();
    let invalid = r#"{"scaling":true}"#;
    fs::write(f.root.join("config/Multi-Deck/config.json"), invalid).unwrap();
    assert!(!f.run(&["apply"]).status.success());
    assert!(!f.run(&["daemon"]).status.success());
    assert!(!f.root.join("applied").exists());
    assert_eq!(
        fs::read_to_string(f.root.join("config/Multi-Deck/config.json")).unwrap(),
        invalid
    );
}

#[test]
fn disconnected_saved_output_blocks_purge() {
    let f = Fixture::new();
    f.write(
        "data/Multi-Deck/state.json",
        &json!({"setupCompleted":true,"originalScales":{"UNPLUGGED":1.0}}),
    );
    assert!(!f.run(&["purge"]).status.success());
    assert_eq!(f.state()["originalScales"]["UNPLUGGED"], 1.0);
    assert!(!f.root.join("applied").exists());
}

#[test]
fn compositor_false_success_is_detected_and_purge_retains_backup() {
    let f = Fixture::new();
    success(f.run(&["apply"]));
    fs::write(f.root.join("ignore-apply"), "").unwrap();
    assert!(!f.run(&["restore"]).status.success());
    assert!(!f.run(&["purge"]).status.success());
    assert_eq!(f.state()["originalScales"]["TEST-A"], 1.0);
    assert!(!f.root.join("desktop-commands").exists());
}

#[test]
fn update_unloads_old_kwin_script_before_reconfigure() {
    let f = Fixture::new();
    f.script(
        "qdbus6",
        r#"
printf '%s\n' "$*" >> "$FIXTURE/dbus-commands"
case "$*" in *isScriptLoaded*|*unloadScript*) echo true;; esac
"#,
    );
    success(f.run(&["install"]));
    let calls = fs::read_to_string(f.root.join("dbus-commands")).unwrap();
    assert!(calls.find("unloadScript").unwrap() < calls.find("reconfigure").unwrap());
}

#[test]
fn restore_refuses_a_concurrent_state_transaction() {
    use std::os::fd::AsRawFd;
    let f = Fixture::new();
    let lock = fs::File::create(f.root.join("data/Multi-Deck/state.lock")).unwrap();
    assert_eq!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let result = f.run(&["restore"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("operation is in progress"));
    assert!(!f.root.join("applied").exists());
}
