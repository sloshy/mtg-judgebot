//! One more send for a response whose schema enforcement failed.

use judge_core::Bill;

use crate::{ChatModel, ChatRequest, ChatResponse, LlmError, Stop};

/// Send `req`, and send it once more, unchanged, when the backend could not
/// make the output match its schema ([`Stop::SchemaUnmet`]). The first
/// response is dropped unread. Each send is billed to `bill` and held to the
/// spend cap; a second failure is returned as it came, for the caller to
/// reject.
///
/// # Errors
/// What [`ChatModel::complete`] returns for either send.
pub async fn complete_or_resend(
    model: &dyn ChatModel,
    req: &ChatRequest,
    bill: &Bill,
) -> Result<ChatResponse, LlmError> {
    let resp = model.complete(req, bill).await?;
    if resp.stop != Stop::SchemaUnmet {
        return Ok(resp);
    }
    tracing::warn!(
        provider = model.provider(),
        model = model.model(),
        stage = bill.stage().id(),
        "the output could not be made to match the schema; sending the request once more"
    );
    model.complete(req, bill).await
}
