use std::fs;
use std::path::Path;

use crate::convert::{convert_buffer, ConvertError};

/// Environment variable names used to invoke `comark-notepad convert-worker`.
pub const ENV_INPUT: &str = "COMARK_CONVERT_INPUT";
pub const ENV_OUTPUT: &str = "COMARK_CONVERT_OUTPUT";
pub const ENV_MIME: &str = "COMARK_CONVERT_MIME";
pub const ENV_ORIG_NAME: &str = "COMARK_CONVERT_ORIG_NAME";
pub const ENV_MAX_BYTES: &str = "COMARK_CONVERT_MAX_BYTES";
pub const ENV_HEAP_MB: &str = "COMARK_CONVERT_HEAP_MB";

pub const EXIT_OK: i32 = 0;
pub const EXIT_UNSUPPORTED: i32 = 10;
pub const EXIT_INPUT_ERROR: i32 = 11;
pub const EXIT_FAILED: i32 = 12;

#[cfg(unix)]
fn apply_memory_limit(heap_mb: usize) {
    if heap_mb == 0 {
        return;
    }
    // Add headroom for the minimal single-threaded binary, stack, allocator arenas,
    // and input/output mapping on top of the configured worker heap budget.
    let target_bytes = (heap_mb.max(64).saturating_add(128) as u64).saturating_mul(1024 * 1024);
    unsafe {
        let mut cur = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_AS, &mut cur) != 0 {
            return;
        }
        let capped = if cur.rlim_max == libc::RLIM_INFINITY {
            target_bytes as libc::rlim_t
        } else {
            (target_bytes as libc::rlim_t).min(cur.rlim_max)
        };
        let next = libc::rlimit {
            rlim_cur: capped,
            rlim_max: cur.rlim_max,
        };
        let _ = libc::setrlimit(libc::RLIMIT_AS, &next);
    }
}

#[cfg(not(unix))]
fn apply_memory_limit(_heap_mb: usize) {}

/// Entrypoint for `comark-notepad convert-worker`.
/// Runs single-threaded before Tokio is initialized so `RLIMIT_AS` stays tight
/// and conversion crashes/timeouts/OOMs never affect the main server process.
pub fn run_convert_worker_cli() -> i32 {
    let input = match std::env::var(ENV_INPUT) {
        Ok(v) if !v.is_empty() => v,
        _ => {
            eprintln!("missing {ENV_INPUT}");
            return EXIT_FAILED;
        }
    };
    let output = match std::env::var(ENV_OUTPUT) {
        Ok(v) if !v.is_empty() => v,
        _ => {
            eprintln!("missing {ENV_OUTPUT}");
            return EXIT_FAILED;
        }
    };
    let mime = std::env::var(ENV_MIME).unwrap_or_default();
    let orig_name = std::env::var(ENV_ORIG_NAME).unwrap_or_default();
    let max_bytes: u64 = std::env::var(ENV_MAX_BYTES)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(100 * 1024 * 1024);
    let heap_mb: usize = std::env::var(ENV_HEAP_MB)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    apply_memory_limit(heap_mb);

    let buffer = match fs::read(Path::new(&input)) {
        Ok(b) => b,
        Err(err) => {
            eprintln!("failed to read input file: {err}");
            return EXIT_FAILED;
        }
    };

    match convert_buffer(&buffer, &mime, &orig_name, max_bytes) {
        Ok(md) => {
            if let Err(err) = fs::write(Path::new(&output), md.as_bytes()) {
                eprintln!("failed to write converted output: {err}");
                return EXIT_FAILED;
            }
            EXIT_OK
        }
        Err(ConvertError::UnsupportedFileType) => {
            eprintln!("UNSUPPORTED_FILE_TYPE");
            EXIT_UNSUPPORTED
        }
        Err(ConvertError::InputError(msg)) => {
            eprintln!("{msg}");
            EXIT_INPUT_ERROR
        }
        Err(ConvertError::Failed(msg)) => {
            eprintln!("{msg}");
            EXIT_FAILED
        }
    }
}
