#[derive(Debug, thiserror::Error)]
pub enum RecorderError {
    #[error("no input device")]
    NoInputDevice,
    #[error("no connected microphone is allowed for automatic picking; choose one in Settings")]
    NoAutoInputDevice,
    #[error("timed out opening the input device")]
    OpenTimeout,
    #[error("the sound output has a microphone of its own, so its sound cannot be recorded; choose another output")]
    OutputHasMicrophone,
    #[error("unsupported sample format {0}")]
    UnsupportedSampleFormat(String),
    #[error("{0}")]
    Device(String),
    #[error(transparent)]
    Thread(#[from] std::io::Error),
}
