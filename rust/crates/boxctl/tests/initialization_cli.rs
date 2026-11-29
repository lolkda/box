use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Fixture {
    root: PathBuf,
    socket: PathBuf,
    daemon: Child,
}
impl Fixture {
    fn new(passive: bool) -> Self {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("box-init-api-{}-{suffix}", std::process::id()));
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("mihomo")).unwrap();
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        for name in ["settings.default.json", "settings.schema.json"] {
            fs::copy(repo.join("box").join(name), root.join(name)).unwrap();
        }
        let mut settings: Value =
            serde_json::from_slice(&fs::read(root.join("settings.default.json")).unwrap()).unwrap();
        if passive {
            settings["boot_auto_start"] = json!("true");
            settings["run_crontab"] = json!("true");
            settings["update_geo"] = json!("true");
        }
        fs::write(
            root.join("settings.json"),
            serde_json::to_vec(&settings).unwrap(),
        )
        .unwrap();
        fs::set_permissions(
            root.join("settings.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        fs::write(root.join("mihomo/config.yaml"), "rules: []\n").unwrap();
        let socket = root.join("run/boxctl/control.sock");
        let daemon = Command::new(env!("CARGO_BIN_EXE_boxctl"))
            .args(["daemon", "--root"])
            .arg(&root)
            .arg("--socket")
            .arg(&socket)
            .env("BOXCTL_INSTALLING", if passive { "1" } else { "0" })
            .env("BOXCTL_BOOT_AUTOSTART", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let fixture = Self {
            root,
            socket,
            daemon,
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !fixture.socket.exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(fixture.socket.exists(), "daemon socket missing");
        fixture
    }
    fn request(&self, method: &str, params: Value) -> Value {
        let mut stream = UnixStream::connect(&self.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let request = json!({"id": "test", "method": method, "params": params, "client_version": "test", "protocol": 1});
        writeln!(stream, "{request}").unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }
    fn cli(&self, args: &[&str]) -> (i32, Value) {
        let output = Command::new(env!("CARGO_BIN_EXE_boxctl"))
            .args(args)
            .arg("--root")
            .arg(&self.root)
            .arg("--socket")
            .arg(&self.socket)
            .arg("--json")
            .output()
            .unwrap();
        (
            output.status.code().unwrap(),
            serde_json::from_slice(&output.stdout).unwrap(),
        )
    }
    fn installed(&self) {
        script(&self.root.join("bin/mihomo"), "Mihomo Meta alpha-test");
        script(&self.root.join("bin/yq"), "yq version v4-test");
        script(&self.root.join("bin/curl"), "curl 8-test");
        fs::write(
            self.root.join("mihomo/Country.mmdb"),
            b"fixture\xab\xcd\xefMaxMind.com",
        )
        .unwrap();
        fs::write(self.root.join("mihomo/GeoSite.dat"), b"\x0a\x04\x0a\x02CN").unwrap();
    }
    fn fake_task(&self, child: &Child) -> PathBuf {
        let dir = self.root.join("run/tasks/20261128190000-1");
        fs::create_dir_all(&dir).unwrap();
        let stat = fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
        let (_, rest) = stat.rsplit_once(") ").unwrap();
        for (name, value) in [
            ("kind", "initialize".to_string()),
            ("title", "初始化全部组件".to_string()),
            ("state", "running".to_string()),
            ("pid", child.id().to_string()),
            (
                "boot_id",
                fs::read_to_string("/proc/sys/kernel/random/boot_id")
                    .unwrap()
                    .trim()
                    .to_string(),
            ),
            (
                "pid_start",
                rest.split_whitespace().nth(19).unwrap().to_string(),
            ),
            ("cancelable", "true".to_string()),
            ("phase", "downloading".to_string()),
        ] {
            fs::write(dir.join(name), format!("{value}\n")).unwrap();
        }
        let components = ["core", "geox", "yq", "curl"].into_iter().map(|id| json!({"id": id, "label": id, "state": if id == "core" { "success" } else if id == "geox" { "running" } else { "pending" }, "phase": "downloading", "message": null})).collect::<Vec<_>>();
        fs::write(
            dir.join("initialization.json"),
            serde_json::to_vec(&json!({"version": 1, "core": "stable", "components": components}))
                .unwrap(),
        )
        .unwrap();
        dir
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn script(path: &Path, version: &str) {
    fs::write(path, format!("#!/bin/sh\nprintf '%s\\n' '{version}'\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
struct Sleeper(Child);
impl Sleeper {
    fn new() -> Self {
        Self(
            Command::new("sleep")
                .arg("30")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
}
impl Drop for Sleeper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn missing_components_status_is_read_only_and_new_cli_is_available() {
    let fixture = Fixture::new(false);
    fs::write(
        fixture.root.join("githubtoken"),
        "do-not-return-this-secret",
    )
    .unwrap();
    let before = fs::read(fixture.root.join("settings.json")).unwrap();
    let (code, value) = fixture.cli(&["init", "status"]);
    assert_eq!(code, 0, "{value}");
    assert_eq!(value["meta"]["version"], 2);
    assert_eq!(value["data"]["complete"], false);
    assert_eq!(value["data"]["core_choice"], "stable");
    assert_eq!(value["data"]["components"].as_array().unwrap().len(), 4);
    assert_eq!(value["data"]["can_start"], false);
    assert_eq!(value["data"]["start_check"], "prerequisites");
    assert!(!value.to_string().contains("do-not-return-this-secret"));
    assert_eq!(
        fs::read(fixture.root.join("settings.json")).unwrap(),
        before
    );
    assert!(!fixture.root.join("bin/mihomo").exists());
    assert!(!fixture.root.join("run/tasks").exists());
}

#[test]
fn full_task_reuses_existing_alpha_without_settings_or_config_changes() {
    let fixture = Fixture::new(false);
    fixture.installed();
    let files = [
        "settings.json",
        "mihomo/config.yaml",
        "bin/mihomo",
        "mihomo/Country.mmdb",
        "mihomo/GeoSite.dat",
    ];
    let before = files.map(|name| fs::read(fixture.root.join(name)).unwrap());
    let value = fixture.request("init.start", json!({"core": "stable", "wait": true}));
    assert_eq!(value["ok"], true, "{value}");
    assert_eq!(value["data"]["kind"], "initialize");
    assert_eq!(value["data"]["state"], "success");
    assert!(value["data"]["components"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["state"] == "skipped"));
    for (name, expected) in files.into_iter().zip(before) {
        assert_eq!(fs::read(fixture.root.join(name)).unwrap(), expected);
    }
    let status = fixture.request("init.status", json!({}));
    assert_eq!(status["data"]["complete"], true);
    assert_eq!(status["data"]["core_choice"], "alpha");
    assert_eq!(status["data"]["can_start"], true);
    assert!(!fixture.root.join("run/box.pid").exists());
}

#[test]
fn init_rejects_unknown_fields_and_invalid_choices_without_launching() {
    let fixture = Fixture::new(false);
    for params in [
        json!({"core": "both"}),
        json!({"core": "stable", "extra": true}),
        json!({"core": null}),
    ] {
        let result = fixture.request("init.start", params);
        assert_eq!(result["ok"], false);
        assert_eq!(result["error"]["code"], "E_VALIDATION");
    }
    assert!(!fixture.root.join("run/tasks").exists());
    let (code, _) = fixture.cli(&["init", "start", "stable", "smart"]);
    assert_ne!(code, 0);
}

#[test]
fn cooperative_cancel_requests_stop_without_signaling_the_process() {
    let fixture = Fixture::new(false);
    let mut sleeper = Sleeper::new();
    let dir = fixture.fake_task(&sleeper.0);
    let result = fixture.request("task.cancel", json!({"id": "20261128190000-1"}));
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["data"]["state"], "running");
    assert_eq!(result["data"]["cancel_requested"], true);
    assert_eq!(result["data"]["cancelable"], false);
    assert!(sleeper.0.try_wait().unwrap().is_none());
    assert!(dir.join("cancel_requested").exists());
    assert_eq!(result["data"]["components"][0]["state"], "success");
}

#[test]
fn commit_lock_rejects_stale_cancel_without_signaling_or_changing_marker() {
    let fixture = Fixture::new(false);
    let mut sleeper = Sleeper::new();
    let dir = fixture.fake_task(&sleeper.0);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("phase.lock"))
        .unwrap();
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let result = fixture.request("task.cancel", json!({"id": "20261128190000-1"}));
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"]["code"], "E_BUSY");
    assert!(!dir.join("cancel_requested").exists());
    assert!(sleeper.0.try_wait().unwrap().is_none());
    drop(lock);
}

#[test]
fn reused_pid_is_interrupted_without_killing_its_current_owner() {
    let fixture = Fixture::new(false);
    let mut sleeper = Sleeper::new();
    let dir = fixture.fake_task(&sleeper.0);
    fs::write(dir.join("pid_start"), "wrong-identity\n").unwrap();
    let result = fixture.request("task.status", json!({"id": "20261128190000-1"}));
    assert_eq!(result["data"]["state"], "interrupted");
    assert_eq!(result["data"]["components"][0]["state"], "success");
    assert_eq!(result["data"]["components"][1]["state"], "interrupted");
    assert!(sleeper.0.try_wait().unwrap().is_none());
}

#[test]
fn installer_daemon_is_passive_even_with_autostart_and_updates_enabled() {
    let fixture = Fixture::new(true);
    assert_eq!(fixture.request("settings.get", json!({}))["ok"], true);
    for method in ["init.start", "task.start", "service.start", "sub.update"] {
        let result = fixture.request(method, json!({}));
        assert_eq!(result["error"]["code"], "E_BUSY", "{result}");
    }
    assert!(!fixture.root.join("run/tasks").exists());
    assert!(!fixture.root.join("run/box.pid").exists());
}

#[test]
fn installer_preflight_is_local_and_refuses_running_tasks() {
    let fixture = Fixture::new(false);
    let (code, ready) = fixture.cli(&["internal", "install-preflight"]);
    assert_eq!(code, 0, "{ready}");
    let sleeper = Sleeper::new();
    fixture.fake_task(&sleeper.0);
    let (code, busy) = fixture.cli(&["internal", "install-preflight"]);
    assert_ne!(code, 0);
    assert_eq!(busy["error"]["code"], "E_BUSY");
}
