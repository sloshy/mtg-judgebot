//! The reply form (D48): the modal the Reply button under an answer opens,
//! and the reply a submitted one carries.
//!
//! One required text, in a Label component as the rating form's fields are
//! ([`super::feedback`]). A reply through the form is an interaction, so it
//! needs none of what a reply sent as a message does: no gateway connection
//! for messages, and no permission for the bot in the channel.

use judge_core::{CallId, Locale};
use serde_json::{Value, json};

use super::{
    catalog,
    feedback::{LABEL, MODAL, PARAGRAPH, TEXT_INPUT},
    ids::Form,
};

/// The reply's `custom_id` inside the form.
pub const TEXT_FIELD: &str = "reply";

/// The interaction response that opens the form replying to `call`, in
/// `locale`. The reply is at most `max` characters, as a question is.
#[must_use]
pub fn modal(locale: Locale, call: CallId, max: u16) -> Value {
    let m = catalog::messages(locale);
    json!({
        "type": MODAL,
        "data": {
            "custom_id": Form::reply_id(call),
            "title": m.reply_form_title,
            "components": [{
                "type": LABEL,
                "label": m.reply_form_label,
                "description": m.reply_form_hint,
                "component": {
                    "type": TEXT_INPUT,
                    "custom_id": TEXT_FIELD,
                    "style": PARAGRAPH,
                    "required": true,
                    "min_length": 1,
                    "max_length": max,
                },
            }],
        },
    })
}

/// The reply in a submitted form's `data.components`, trimmed: the text
/// input's `value`, whether it sits in a Label or an action row. Empty when
/// the form held none.
#[must_use]
pub fn text(components: &Value) -> String {
    let value = |c: &Value| {
        (c.get("custom_id").and_then(Value::as_str) == Some(TEXT_FIELD))
            .then(|| c.get("value").and_then(Value::as_str))
            .flatten()
            .map(str::to_owned)
    };
    components
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|c| {
            if let Some(inner) = c.get("component") {
                value(inner)
            } else if let Some(row) = c.get("components").and_then(Value::as_array) {
                row.iter().find_map(value)
            } else {
                value(c)
            }
        })
        .map_or_else(String::new, |t| t.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The form names the call it replies to and bounds the reply as a
    /// question is bounded, in every locale.
    #[test]
    fn the_form_names_its_call_and_bounds_the_reply() {
        let call = CallId::new(uuid::Uuid::from_u128(7));
        for locale in Locale::ALL {
            let form = modal(locale, call, 1300);
            assert_eq!(form.get("type"), Some(&json!(9)));
            assert_eq!(
                form.pointer("/data/custom_id")
                    .and_then(Value::as_str)
                    .map(Form::parse),
                Some(Ok(Form::Reply { call }))
            );
            let input = form.pointer("/data/components/0/component");
            assert_eq!(
                input.and_then(|i| i.get("max_length")),
                Some(&json!(1300)),
                "{locale:?}"
            );
            assert_eq!(input.and_then(|i| i.get("required")), Some(&json!(true)));
            assert_eq!(
                input.and_then(|i| i.get("custom_id")),
                Some(&json!(TEXT_FIELD))
            );
        }
    }

    /// The reply is read from a Label or an action row, trimmed, and is
    /// empty when the form came back without it.
    #[test]
    fn a_submitted_reply_is_read_and_trimmed() {
        let label = json!([{
            "type": 18,
            "component": { "type": 4, "custom_id": "reply", "value": "  but why?\n" },
        }]);
        assert_eq!(text(&label), "but why?");
        let row = json!([{
            "type": 1,
            "components": [{ "type": 4, "custom_id": "reply", "value": "and then?" }],
        }]);
        assert_eq!(text(&row), "and then?");
        for none in [
            json!([]),
            json!(null),
            json!([{ "type": 18, "component": { "type": 4, "custom_id": "wrong", "value": "x" } }]),
            json!([{ "type": 18, "component": { "type": 4, "custom_id": "reply", "value": "   " } }]),
        ] {
            assert_eq!(text(&none), "", "{none}");
        }
    }
}
