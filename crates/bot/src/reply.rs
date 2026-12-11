//! Admitting a reply, as every interface does it: read the chain that ends
//! at the call replied to and ask the setting whether this asker may
//! continue it (`judge_core::reply`, D48).

use judge_core::{CallId, CallStore, JudgeError, Origin, ReplyDepth, ReplyRefused, ReplyTo};

/// Why a reply did not reach the pipeline.
#[derive(Debug, thiserror::Error)]
pub enum NotAdmitted {
    /// The setting, the call or the asker rules it out. An ordinary reply to
    /// the asker, not a failure.
    #[error(transparent)]
    Refused(#[from] ReplyRefused),
    /// The chain could not be read.
    #[error(transparent)]
    Store(Box<JudgeError>),
}

impl From<JudgeError> for NotAdmitted {
    fn from(e: JudgeError) -> Self {
        Self::Store(Box::new(e))
    }
}

/// The chain a reply from `origin`, asked in `thread_id`, to `call` would
/// continue, admitted under `depth`.
///
/// With replies off the store is not read: an instance that has not turned
/// them on answers a reply the same way whatever it names.
///
/// # Errors
/// [`NotAdmitted`].
pub async fn admit(
    store: &dyn CallStore,
    depth: ReplyDepth,
    call: CallId,
    origin: &Origin,
    thread_id: &str,
) -> Result<ReplyTo, NotAdmitted> {
    if !depth.enabled() {
        return Err(ReplyRefused::Off.into());
    }
    let chain = store.chain(call).await?.ok_or(ReplyRefused::NotFound)?;
    Ok(depth.admit(chain, origin, thread_id)?)
}
