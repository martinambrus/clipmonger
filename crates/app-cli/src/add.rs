use std::io::Read;
use std::path::Path;
use std::process::ExitCode;

use clipmonger_core::i18n::messages;
use clipmonger_ipc::{client::Client, proto::IpcError};
use serde_json::{json, Value};

pub(super) fn parse_mime(mime: &str) -> Result<String, String> {
    if mime.len() <= 128
        && mime.contains('/')
        && mime
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ')
    {
        Ok(mime.to_string())
    } else {
        Err("mime must contain / and at most 128 printable ASCII bytes".into())
    }
}

pub(super) fn run(profile: &Path, mime: &str) -> ExitCode {
    let mut input = std::io::stdin().lock();
    let mut first = [0];
    match input.read(&mut first) {
        Ok(0) => {
            eprintln!("{}", messages::text("cli.empty_stdin"));
            return ExitCode::from(2);
        }
        Err(error) => {
            let error = [("error", &error as &dyn std::fmt::Display)];
            eprintln!("{}", messages::filled("cli.stdin_unreadable", &error));
            return ExitCode::from(1);
        }
        Ok(_) => {}
    }
    let client = super::connect(profile);
    let reply = add(&client, mime, first[0], input);
    if matches!(&reply, Err(error) if error.code == "locked") {
        eprintln!("{}", messages::text("cli.add_locked"));
        return ExitCode::from(1);
    }
    super::print_result(reply, false)
}

fn add(client: &Client, mime: &str, first: u8, input: impl Read) -> Result<Value, IpcError> {
    add_with(
        &mut |method, params| client.call(method, params),
        mime,
        first,
        input,
    )
}

fn monitor_limits(config: &Value, mime: &str) -> Result<(u64, u64), IpcError> {
    let monitor = &config["config"];
    let max_bytes = monitor["max_bytes"].as_u64().ok_or_else(|| {
        IpcError::new(
            "bad_config",
            messages::text("cli.max_bytes_unavailable").into(),
        )
    })?;
    let class_limit = clipmonger_core::config::format_class(mime)
        .and_then(|class| monitor["format_limits"].get(class))
        .and_then(Value::as_u64)
        .filter(|limit| *limit > 0);
    Ok((
        max_bytes,
        class_limit.map_or(max_bytes, |limit| limit.min(max_bytes)),
    ))
}

fn add_with(
    call: &mut impl FnMut(&str, Value) -> Result<Value, IpcError>,
    mime: &str,
    first: u8,
    mut input: impl Read,
) -> Result<Value, IpcError> {
    let config = call("config.get", json!({"key":"monitor"}))?;
    let (_, mut limit) = monitor_limits(&config, mime)?;
    let mut bytes = vec![first];
    extend_bounded(&mut bytes, &mut input, limit)?;
    let reply = send_or_stub(call, mime, &bytes, limit);
    if !matches!(&reply, Err(error) if error.code == "upload_required" && error.retryable) {
        return reply;
    }
    // Keep the refused prefix so a setting change can retry without losing stdin.
    let config = call("config.get", json!({"key":"monitor"}))?;
    (_, limit) = monitor_limits(&config, mime)?;
    extend_bounded(&mut bytes, &mut input, limit)?;
    send_or_stub(call, mime, &bytes, limit)
}

fn send_or_stub(
    call: &mut impl FnMut(&str, Value) -> Result<Value, IpcError>,
    mime: &str,
    bytes: &[u8],
    limit: u64,
) -> Result<Value, IpcError> {
    let mut upload_failed = false;
    let reply = send_add(
        &mut |method, params| {
            let reply = call(method, params);
            upload_failed |= method == "blob.put" && reply.is_err();
            reply
        },
        mime,
        bytes,
        limit,
    );
    if !upload_failed {
        return reply;
    }
    // The limit may have dropped since it was read; a stub needs no upload.
    let config = call("config.get", json!({"key":"monitor"}))?;
    let (_, limit) = monitor_limits(&config, mime)?;
    if bytes.len() as u64 > limit {
        send_add(call, mime, bytes, limit)
    } else {
        reply
    }
}

fn send_add(
    call: &mut impl FnMut(&str, Value) -> Result<Value, IpcError>,
    mime: &str,
    bytes: &[u8],
    limit: u64,
) -> Result<Value, IpcError> {
    let mut params = json!({"mime":mime,"bytes":bytes.len()});
    if bytes.len() as u64 <= limit {
        let upload = format!(
            "cli-{}",
            clipmonger_core::entropy::random_u64()
                .map_err(|error| IpcError::new("unavailable", error.to_string()))?
        );
        for chunk in clipmonger_ipc::framing::chunk_blob(bytes) {
            call(
                "blob.put",
                json!({"clip":upload,"mime":mime,"seq":chunk.seq,"data_b64":chunk.data_b64,"eof":chunk.eof,"sha256":chunk.sha256}),
            )?;
        }
        params["upload"] = Value::from(upload);
    }
    call("history.add", params)
}

fn extend_bounded(bytes: &mut Vec<u8>, input: impl Read, limit: u64) -> Result<(), IpcError> {
    input
        .take(limit.saturating_add(1).saturating_sub(bytes.len() as u64))
        .read_to_end(bytes)
        .map_err(|error| {
            let error = [("error", &error as &dyn std::fmt::Display)];
            IpcError::new("stdin_failed", messages::filled("cli.stdin_failed", &error))
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_retries_raised_class_limit_with_complete_stdin_once() {
        let mut methods = Vec::new();
        let mut adds = 0;
        let result = add_with(&mut |method, params| {
            methods.push(method.to_string());
            match method {
                "config.get" => Ok(json!({"config":{"max_bytes":64,"format_limits":{"text": if adds == 0 {4} else {32}}}})),
                "history.add" => {
                    adds += 1;
                    if adds == 1 {
                        assert_eq!(params["bytes"], 5);
                        assert!(params.get("upload").is_none());
                        let mut error = IpcError::new("upload_required", "limits changed".into());
                        error.retryable = true;
                        Err(error)
                    } else {
                        assert_eq!(params["bytes"], 9);
                        assert!(params.get("upload").is_some());
                        Ok(json!({"id":"stored"}))
                    }
                }
                "blob.put" => {
                    assert_eq!(params["data_b64"], "MTIzNDU2Nzg5");
                    Ok(json!({"ok":true}))
                }
                _ => panic!("unexpected method"),
            }
        }, "text/plain", b'1', &b"23456789"[..]).unwrap();
        assert_eq!(result["id"], "stored");
        assert_eq!(
            methods,
            [
                "config.get",
                "history.add",
                "config.get",
                "blob.put",
                "history.add"
            ]
        );
    }

    #[test]
    fn add_does_not_repeat_a_second_upload_request() {
        let mut adds = 0;
        let error = add_with(
            &mut |method, _| {
                if method == "config.get" {
                    return Ok(json!({"config":{"max_bytes":4}}));
                }
                assert_eq!(method, "history.add");
                adds += 1;
                let mut error = IpcError::new("upload_required", "limits changed again".into());
                error.retryable = true;
                Err(error)
            },
            "text/plain",
            b'1',
            &b"23456"[..],
        )
        .unwrap_err();
        assert_eq!(adds, 2);
        assert_eq!(error.code, "upload_required");
    }

    #[test]
    fn add_sends_a_stub_when_the_size_limit_drops_during_upload() {
        for (lowered, stored) in [(4, true), (64, false), (5, false)] {
            let mut configs = 0;
            let mut methods = Vec::new();
            let result = add_with(
                &mut |method, params| {
                    methods.push(method.to_string());
                    match method {
                        "config.get" => {
                            configs += 1;
                            let max = if configs == 1 { 64 } else { lowered };
                            Ok(json!({"config":{"max_bytes":max}}))
                        }
                        "blob.put" => Err(IpcError::new("bad_params", "too big".into())),
                        "history.add" => {
                            assert_eq!(params["bytes"], 5);
                            assert!(params.get("upload").is_none());
                            Ok(json!({"id":"stub"}))
                        }
                        _ => panic!("unexpected method"),
                    }
                },
                "text/plain",
                b'1',
                &b"2345"[..],
            );
            if stored {
                assert_eq!(result.unwrap()["id"], "stub");
                assert_eq!(
                    methods,
                    ["config.get", "blob.put", "config.get", "history.add"]
                );
            } else {
                assert_eq!(result.unwrap_err().message, "too big");
                assert_eq!(methods, ["config.get", "blob.put", "config.get"]);
            }
        }
    }

    #[test]
    fn add_limit_metadata_and_config_errors_without_sockets() {
        for config in [
            json!({"config":{"max_bytes":4,"format_limits":{"text":100}}}),
            json!({"config":{"max_bytes":4}}),
        ] {
            let mut methods = Vec::new();
            let result = add_with(
                &mut |method, params| {
                    methods.push(method.to_string());
                    if method == "config.get" {
                        return Ok(config.clone());
                    }
                    assert_eq!(method, "history.add");
                    assert_eq!(params["bytes"], 5);
                    assert!(params.get("upload").is_none());
                    Ok(json!({"id":"stub"}))
                },
                "text/plain",
                b'1',
                &b"23456"[..],
            )
            .unwrap();
            assert_eq!(result["id"], "stub");
            assert_eq!(methods, ["config.get", "history.add"]);
        }
        let mut calls = 0;
        assert!(add_with(
            &mut |method, _| {
                calls += 1;
                assert_eq!(method, "config.get");
                Err(IpcError::new("unavailable", "config failed".into()))
            },
            "text/plain",
            b'1',
            &b"23"[..]
        )
        .is_err());
        assert_eq!(calls, 1);
    }

    fn extended(first: u8, input: impl Read, limit: u64) -> Vec<u8> {
        let mut bytes = vec![first];
        extend_bounded(&mut bytes, input, limit).unwrap();
        bytes
    }

    #[test]
    fn stdin_bound_preserves_binary_and_counts_oversize() {
        assert_eq!(extended(0, &[255, 1, 2][..], 4), [0, 255, 1, 2]);
        assert_eq!(extended(0, &[255, 1, 2, 3, 4][..], 4).len(), 5);
        assert_eq!(extended(1, &[2][..], 0), [1]);
    }
    #[test]
    fn oversize_stdin_stops_on_an_endless_reader() {
        struct Endless(usize);
        impl Read for Endless {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                assert!(self.0 < 4, "read beyond limit + 1 bytes");
                let size = buf.len().min(4 - self.0);
                buf[..size].fill(b'x');
                self.0 += size;
                Ok(size)
            }
        }
        let mut input = Endless(0);
        assert_eq!(extended(b'x', &mut input, 4).len(), 5);
        assert_eq!(input.0, 4);
    }
}
