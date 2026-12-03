use tokio::fs::File;
use tokio::io::{self, AsyncWriteExt, Stderr, Stdout};

use crate::background::log_exporter::config::TargetStream;
use crate::error::PluginError;

pub(super) enum StdLogSink {
    Stdout(Stdout),
    Stderr(Stderr),
    File(File),
}

impl StdLogSink {
    pub(super) async fn init(target: &TargetStream) -> Result<Self, PluginError> {
        match target {
            TargetStream::Stdout => Ok(Self::Stdout(io::stdout())),
            TargetStream::Stderr => Ok(Self::Stderr(io::stderr())),
            TargetStream::File(path) => {
                let file = tokio::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .await?;
                Ok(Self::File(file))
            }
        }
    }

    #[inline(always)]
    pub(super) async fn write_all(&mut self, buf: &[u8]) -> Result<(), std::io::Error> {
        match self {
            Self::Stdout(s) => {
                s.write_all(buf).await?;
                s.flush().await?;
            }
            Self::Stderr(s) => {
                s.write_all(buf).await?;
                s.flush().await?;
            }
            Self::File(f) => {
                f.write_all(buf).await?;
                f.flush().await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn file_sink() {
        let temp_dir = tempfile::tempdir().unwrap();
        let log_file = temp_dir.path().join("test_access.log");
        let target = TargetStream::File(log_file.clone());

        let mut sink = StdLogSink::init(&target).await.expect("Must open sink");

        sink.write_all(b"line 1\n").await.expect("Write 1 ok");
        sink.write_all(b"line 2\n").await.expect("Write 2 ok");

        let content = tokio::fs::read_to_string(&log_file).await.expect("Read ok");
        assert_eq!(content, "line 1\nline 2\n");
    }
}
