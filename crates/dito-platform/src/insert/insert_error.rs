#[derive(Debug, thiserror::Error)]
pub enum InsertError {
    #[error("the clipboard did not accept the text")]
    Clipboard,
    #[error("the clipboard changed while it was read for the paste")]
    ClipboardChanged,
    #[error("could not send Cmd+V")]
    PasteKeystroke,
}
