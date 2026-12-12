use std::io::Read;
use std::path::Path;
use std::process::ExitCode;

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
            eprintln!("empty stdin");
            return ExitCode::from(2);
        }
        Err(error) => {
            eprintln!("could not read stdin: {error}");
            return ExitCode::from(1);
        }
        Ok(_) => {}
    }
    let client = super::connect(profile);
    super::print_result(add(&client, mime, first[0], input), false)
}

fn add(client: &Client, mime: &str, first: u8, input: impl Read) -> Result<Value, IpcError> {
    let config = client.call("config.get", json!({"key":"monitor"}))?;
    let monitor = &config["config"];
    let max_bytes = monitor["max_bytes"]
        .as_u64()
        .ok_or_else(|| IpcError::new("bad_config", "monitor.max_bytes is unavailable".into()))?;
    let class_limit = clipmonger_core::config::format_class(mime)
        .and_then(|class| monitor["format_limits"].get(class))
        .and_then(Value::as_u64)
        .filter(|limit| *limit > 0);
    let limit = class_limit.map_or(max_bytes, |limit| limit.min(max_bytes));
    let (bytes, size) = read_bounded(first, input, limit)?;
    let mut params = json!({"mime":mime,"bytes":size});
    if let Some(bytes) = bytes {
        let upload = format!(
            "cli-{}",
            clipmonger_core::entropy::random_u64()
                .map_err(|error| IpcError::new("unavailable", error.to_string()))?
        );
        for chunk in clipmonger_ipc::framing::chunk_blob(&bytes) {
            client.call("blob.put", json!({"clip":upload,"mime":mime,"seq":chunk.seq,"data_b64":chunk.data_b64,"eof":chunk.eof,"sha256":chunk.sha256}))?;
        }
        params["upload"] = Value::from(upload);
    }
    client.call("history.add", params)
}

fn read_bounded(
    first: u8,
    mut input: impl Read,
    limit: u64,
) -> Result<(Option<Vec<u8>>, u64), IpcError> {
    let io_error = |error: std::io::Error| IpcError::new("stdin_failed", format!("stdin: {error}"));
    let mut bytes = vec![first];
    input
        .by_ref()
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    let size = bytes.len() as u64;
    if size > limit {
        Ok((None, size))
    } else {
        Ok((Some(bytes), size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdin_bound_preserves_binary_and_counts_oversize() {
        assert_eq!(
            read_bounded(0, &[255, 1, 2][..], 4).unwrap(),
            (Some(vec![0, 255, 1, 2]), 4)
        );
        assert_eq!(
            read_bounded(0, &[255, 1, 2, 3, 4][..], 4).unwrap(),
            (None, 5)
        );
        assert_eq!(read_bounded(1, &[][..], 0).unwrap(), (None, 1));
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
        assert_eq!(read_bounded(b'x', &mut input, 4).unwrap(), (None, 5));
        assert_eq!(input.0, 4);
    }
}
