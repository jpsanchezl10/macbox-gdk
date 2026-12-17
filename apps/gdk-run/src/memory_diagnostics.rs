//! Optional, low-overhead allocator snapshots for unified-memory investigations.
//! Only runs when the macOS launcher explicitly sets MACBOX_MEMORY_TRACE,
//! and only exists in Windows diagnostics builds. Never changes retention
//! policies or Metal resource lifetimes.

use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

unsafe extern "C" {
    // Available in the bundled mimalloc v3 (linked by mimalloc::MiMalloc).
    // Caller supplies the buffer: no pointer is retained or needs freeing.
    fn mi_stats_get_json(buf_size: usize, buf: *mut std::ffi::c_char) -> *mut std::ffi::c_char;
}

/// Convert mimalloc's possibly pretty-printed JSON to one JSONL-safe value.
/// Preserve all whitespace inside JSON strings.
fn compact_json(buf: &[u8]) -> Option<String> {
    let end = buf.iter().position(|&byte| byte == 0)?;
    let source = std::str::from_utf8(&buf[..end]).ok()?.trim();
    if !source.starts_with('{') || !source.ends_with('}') {
        return None;
    }
    let mut out = String::with_capacity(source.len());
    let mut quoted = false;
    let mut escape = false;
    for ch in source.chars() {
        if quoted {
            out.push(ch);
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                quoted = false;
            }
        } else if ch == '"' {
            quoted = true;
            out.push(ch);
        } else if !ch.is_ascii_whitespace() {
            out.push(ch);
        }
    }
    (!quoted).then_some(out)
}

/// Detached telemetry thread; each sample is flushed so an unexpected game
/// exit preserves the earlier evidence. No sampling work is done on game threads.
pub(super) fn start() {
    let Some(path) = std::env::var_os("MACBOX_MEMORY_TRACE") else {
        return;
    };
    if path.is_empty() {
        return;
    }

    let result = std::thread::Builder::new()
        .name("macbox-heap-telemetry".into())
        .spawn(move || {
            let file = match OpenOptions::new().create(true).append(true).open(&path) {
                Ok(file) => file,
                Err(err) => {
                    eprintln!("MacBox heap telemetry: cannot open log: {err}");
                    return;
                }
            };
            let mut file = BufWriter::new(file);
            let pid = std::process::id();
            let since = Instant::now();
            let mut stats_buf = vec![0u8; 256 << 10];
            if writeln!(file, "{{\"event\":\"heap_start\",\"schema\":1,\"pid\":{pid},\"sample_interval_ms\":5000}}")
                .and_then(|_| file.flush())
                .is_err()
            {
                return;
            }
            loop {
                stats_buf.fill(0);
                // SAFETY: stats_buf is writable for the entire call and the
                // C function writes a NUL-terminated string on success.
                let stats_ptr = unsafe {
                    mi_stats_get_json(stats_buf.len(), stats_buf.as_mut_ptr().cast())
                };
                let mimalloc = if stats_ptr == stats_buf.as_mut_ptr().cast() {
                    compact_json(&stats_buf)
                } else {
                    None
                };
                let pid = std::process::id();
                let elapsed_ms = since.elapsed().as_millis();
                let unix_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                let rust_live_bytes = gdk_gpu::diagnostic_rust_heap_bytes();
                // Task-queue threads created, active, idle and retired: the
                // count of mimalloc thread heaps follows thread churn.
                let workers = gdk_hle::modules::xasync::worker_stats().to_json();
                let line = format!(
                    "{{\"event\":\"heap\",\"schema\":1,\"pid\":{pid},\"elapsed_ms\":{elapsed_ms},\"unix_ms\":{unix_ms},\"rust_live_bytes\":{rust_live_bytes},\"xtaskqueue\":{workers},\"mimalloc\":{}}}",
                    mimalloc.as_deref().unwrap_or("null")
                );
                if writeln!(file, "{line}")
                    .and_then(|_| file.flush())
                    .is_err()
                {
                    eprintln!("MacBox heap telemetry: failed to write diagnostic sample");
                    return;
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        });
    if let Err(err) = result {
        eprintln!("MacBox heap telemetry: cannot start sampler: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::compact_json;

    #[test]
    fn compact_preserves_escaped_strings_and_removes_line_breaks() {
        let input = b"{\n  \"message\": \"one \\\"two\\\"\",\n \"reserved\": 1024\n}\0";
        assert_eq!(
            compact_json(input).as_deref(),
            Some(r#"{"message":"one \"two\"","reserved":1024}"#)
        );
    }

    #[test]
    fn compact_rejects_truncated_json() {
        assert!(compact_json(b"{\"value\":1\0").is_none());
    }
}
