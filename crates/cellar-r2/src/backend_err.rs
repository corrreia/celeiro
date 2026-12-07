use cellar_blob::BackendError;

use crate::protocol::R2Error;

impl From<BackendError> for R2Error {
    fn from(e: BackendError) -> Self {
        match e {
            BackendError::NotFound => R2Error::no_such_key(),
            BackendError::PreconditionFailed => R2Error::precondition_failed(),
            BackendError::InvalidRange => R2Error::invalid_range(),
            BackendError::NoSuchUpload => R2Error::no_such_upload(),
            BackendError::InvalidPart => R2Error::invalid_part(),
            BackendError::EntityTooSmall => R2Error::entity_too_small(),
            BackendError::BadDigest => R2Error::bad_digest(),
            BackendError::InvalidKey => R2Error::invalid_object_name(),
            BackendError::Other(e) => {
                tracing::error!(error = %format!("{e:#}"), "r2 backend error");
                R2Error::internal()
            }
        }
    }
}
