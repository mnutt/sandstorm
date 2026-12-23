pub(crate) use crate::storage::application_error::Error;
impl From<crate::cleanup::Error> for Error {
    fn from(error: crate::cleanup::Error) -> Self {
        match error {
            crate::cleanup::Error::Storage(e) => e.into(),
            crate::cleanup::Error::Backend(e) => e.into(),
            crate::cleanup::Error::Busy => crate::backend::unavailable().into(),
        }
    }
}
