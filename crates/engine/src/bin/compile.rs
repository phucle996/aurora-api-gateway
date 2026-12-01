use aurora_engine::MAX_BUNDLE_BYTES;
use std::io::{self, Read, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    io::stdin()
        .take(MAX_BUNDLE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;

    if bytes.len() > MAX_BUNDLE_BYTES {
        return Err("bundle exceeds MAX_BUNDLE_BYTES".into());
    }
    if !bytes.is_empty() {
        serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|_| "invalid JSON")?;
    }

    io::stdout().write_all(&bytes)?;
    Ok(())
}
