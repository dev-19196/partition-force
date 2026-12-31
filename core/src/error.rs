#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Lỗi I/O: {0}")]
    Io(#[from] std::io::Error),

    #[error("Lỗi JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Bảng phân vùng không hợp lệ: {0}")]
    BadTable(String),

    #[error("Chưa hỗ trợ: {0}")]
    Unsupported(String),

    #[error("Thao tác không hợp lệ: {0}")]
    Invalid(String),

    #[error("Đã dừng theo yêu cầu (có thể resume từ journal)")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn invalid<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Invalid(msg.into()))
}
