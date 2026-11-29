use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixListener;
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

#[test]
fn service_response_timeout_is_not_an_io_failure() {
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("boxctl-socket-{}-{suffix}", std::process::id()));
    fs::create_dir_all(&root).expect("test root");
    let socket = root.join("control.sock");
    let listener = UnixListener::bind(&socket).expect("test listener");
    let (release, wait) = mpsc::channel::<()>();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept CLI");
        let mut request = String::new();
        BufReader::new(&stream)
            .read_line(&mut request)
            .expect("read request");
        let request: Value = serde_json::from_str(&request).expect("request JSON");
        assert_eq!(request["method"], "service.stop");
        // Hold the reply until the real CLI has hit its socket deadline.
        let _ = wait.recv();
    });
    let output = Command::new(env!("CARGO_BIN_EXE_boxctl"))
        .args(["service", "stop", "--json", "--timeout", "50ms", "--socket"])
        .arg(&socket)
        .output()
        .expect("run CLI");
    release.send(()).expect("release server");
    server.join().expect("server thread");
    let response: Value = serde_json::from_slice(&output.stdout).expect("response JSON");
    fs::remove_dir_all(&root).expect("remove test root");

    assert_eq!(output.status.code(), Some(9), "{response}");
    assert_eq!(response["error"]["code"], "E_TIMEOUT");
    assert_eq!(response["error"]["retryable"], false);
    let detail = response["error"]["detail"]
        .as_str()
        .expect("timeout detail");
    assert!(detail.contains("service.stop"), "{response}");
    assert!(detail.contains("50ms"), "{response}");
    assert!(response["error"]["message"]
        .as_str()
        .unwrap()
        .contains("may still be running"));
}
