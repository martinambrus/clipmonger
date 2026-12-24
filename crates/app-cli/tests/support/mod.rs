//! Isolated authenticated IPC peer; never starts a desktop backend.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Output, Stdio};

mod test_dir;
use test_dir::TestDir;

pub fn run(
    args: &[&str],
    input: &[u8],
    replies: Vec<(&'static str, Value)>,
) -> (Output, Vec<Value>) {
    run_with_replies(
        args,
        input,
        replies
            .into_iter()
            .map(|(method, value)| (method, Ok(value)))
            .collect(),
    )
}

pub fn run_with_replies(
    args: &[&str],
    input: &[u8],
    replies: Vec<(&'static str, Result<Value, clipmonger_ipc::proto::IpcError>)>,
) -> (Output, Vec<Value>) {
    let profile = std::env::temp_dir().join(format!(
        "cp-{:x}",
        clipmonger_core::entropy::random_u64().unwrap()
    ));
    std::fs::create_dir_all(&profile).unwrap();
    let profile = TestDir(profile);
    let socket = profile.join("ipc.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();
    std::fs::write(profile.join("token"), "test-token").unwrap();
    std::fs::write(
        profile.join("rendezvous.json"),
        json!({"socket":socket}).to_string(),
    )
    .unwrap();
    let peer = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(std::time::Instant::now() < deadline, "CLI never connected");
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => panic!("accept: {error}"),
            }
        };
        // macOS and the BSDs hand out accepted sockets with the listener's
        // non-blocking flag; Linux does not.
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut requests = Vec::new();
        for (method, result) in std::iter::once(("hello", Ok(json!({})))).chain(replies) {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            let response = match result {
                Ok(result) => json!({"v":"ipc/v1","id":request["id"],"kind":"res","result":result}),
                Err(error) => json!({"v":"ipc/v1","id":request["id"],"kind":"res","error":error}),
            };
            writeln!(reader.get_mut(), "{response}").unwrap();
            requests.push(request);
        }
        // Whatever the CLI sends beyond the planned replies is recorded too,
        // and refused so that it does not wait for an answer.
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let request: Value = serde_json::from_str(&line).unwrap();
            let error = clipmonger_ipc::proto::IpcError::new("unplanned", "unplanned".to_string());
            let response = json!({"v":"ipc/v1","id":request["id"],"kind":"res","error":error});
            writeln!(reader.get_mut(), "{response}").unwrap();
            requests.push(request);
        }
        requests
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_clipmonger-cli"))
        .arg("--profile-dir")
        .arg(&*profile)
        .args(args)
        .env("LC_ALL", "C")
        .env_remove("LANGUAGE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    let requests = peer.join().unwrap();
    (output, requests)
}
