use serde::Serialize;

#[derive(thiserror::Error, Debug)]
pub enum DawnlandError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Network(#[from] reqwest::Error),
    #[error("{0}")]
    ZipError(String),
    #[error("{0}")]
    ProcessError(String),
    #[error("{0}")]
    JsonError(#[from] serde_json::Error),
    #[error("{0}")]
    InstanceNotFound(String),
    #[error("No compatible Java {required_version} found")]
    NoCompatibleJava { required_version: u32 },
    #[error("Update file is corrupted (MD5 mismatch). Update aborted.")]
    Md5Mismatch,
    #[error("Target update version ({target}) is not newer than current version ({current}). Update aborted.")]
    UpdateVersionNotNewer { current: String, target: String },
    #[error("AUTHLIB_REAUTH_REQUIRED")]
    AuthlibReauthRequired,
    #[error("MICROSOFT_REAUTH_REQUIRED")]
    MicrosoftReauthRequired,
    #[error("{0}")]
    TransientRemoteError(String),
    #[error("{0}")]
    MinecraftProfileRejected(String),
    #[error("{0}")]
    AccountPersistFailed(String),
    #[error("{0}")]
    InvalidImageFormat(String),
    #[error("Image file exceeds maximum allowed size of {max_mb} MB")]
    ImageTooLarge { max_mb: u64 },
    #[error("{0}")]
    ImageDimensionsTooLarge(String),
    #[error("{0}")]
    Unknown(String),
}

impl From<String> for DawnlandError {
    fn from(s: String) -> Self {
        DawnlandError::Unknown(s)
    }
}

#[derive(Debug, Serialize)]
pub struct AppError {
    pub code: String,
    pub message: String,
}

impl From<DawnlandError> for AppError {
    fn from(err: DawnlandError) -> Self {
        let code = match &err {
            DawnlandError::Io(e) => match e.kind() {
                std::io::ErrorKind::NotFound => "FILE_NOT_FOUND",
                std::io::ErrorKind::PermissionDenied => "PERMISSION_DENIED",
                _ => "IO_ERROR",
            },
            DawnlandError::Network(_) => "NETWORK_ERROR",
            DawnlandError::ZipError(_) => "ZIP_EXTRACTION_FAILED",
            DawnlandError::ProcessError(_) => "PROCESS_ERROR",
            DawnlandError::JsonError(_) => "JSON_PARSE_ERROR",
            DawnlandError::InstanceNotFound(_) => "INSTANCE_NOT_FOUND",
            DawnlandError::NoCompatibleJava { .. } => "NO_COMPATIBLE_JAVA",
            DawnlandError::Md5Mismatch => "MD5_MISMATCH",
            DawnlandError::UpdateVersionNotNewer { .. } => "UPDATE_VERSION_NOT_NEWER",
            DawnlandError::AuthlibReauthRequired => "AUTHLIB_REAUTH_REQUIRED",
            DawnlandError::MicrosoftReauthRequired => "MICROSOFT_REAUTH_REQUIRED",
            DawnlandError::TransientRemoteError(_) => "TRANSIENT_REMOTE_ERROR",
            DawnlandError::MinecraftProfileRejected(_) => "MINECRAFT_PROFILE_REJECTED",
            DawnlandError::AccountPersistFailed(_) => "ACCOUNT_PERSIST_FAILED",
            DawnlandError::InvalidImageFormat(_) => "INVALID_IMAGE_FORMAT",
            DawnlandError::ImageTooLarge { .. } => "IMAGE_TOO_LARGE",
            DawnlandError::ImageDimensionsTooLarge(_) => "IMAGE_DIMENSIONS_TOO_LARGE",
            DawnlandError::Unknown(_) => "UNKNOWN_ERROR",
        };

        AppError {
            code: code.to_string(),
            message: err.to_string(),
        }
    }
}

// Convert standard errors directly to AppError to use `?` smoothly
impl From<std::io::Error> for AppError {
    fn from(err: std::io::Error) -> Self {
        DawnlandError::Io(err).into()
    }
}

impl From<reqwest::Error> for AppError {
    fn from(err: reqwest::Error) -> Self {
        DawnlandError::Network(err).into()
    }
}

impl From<serde_json::Error> for AppError {
    fn from(err: serde_json::Error) -> Self {
        DawnlandError::JsonError(err).into()
    }
}

impl From<String> for AppError {
    fn from(err: String) -> Self {
        DawnlandError::Unknown(err).into()
    }
}

pub fn is_transient_remote_error(err: &AppError) -> bool {
    err.code == "NETWORK_ERROR" || err.code == "TRANSIENT_REMOTE_ERROR"
}
