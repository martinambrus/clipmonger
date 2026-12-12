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
    let config = client.call("config.get", json!({"key":"monitor.max_bytes"}))?;
    let limit = config["config"]
        .as_u64()
        .ok_or_else(|| IpcError::new("bad_config", "monitor.max_bytes is unavailable".into()))?;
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
    let mut size = bytes.len() as u64;
    if size > limit {
        // Drain without retaining oversized data, keeping the stub's size accurate.
        size =
            size.saturating_add(std::io::copy(&mut input, &mut std::io::sink()).map_err(io_error)?);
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
            (None, 6)
        );
        assert_eq!(read_bounded(1, &[][..], 0).unwrap(), (None, 1));
    }
}
