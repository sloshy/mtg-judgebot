//! The rating form (D38, D50): the modal *Incorrect* opens, and *Add a
//! comment* opens after a *Correct*, and the comment a submitted one
//! carries.
//!
//! The form holds one optional text, the rater's comment. Discord takes a
//! field in a modal inside a Label component (type 18): [`modal`] writes
//! it, with the comment already on the rating filled in, and [`comment`]
//! reads the submitted value from the interaction's components as Discord
//! sent them, however it was delivered. A submission with no comment field
//! is a form some other build opened (2.x's had a menu and two texts): it
//! is refused whole, never recorded without its words.

use judge_core::{FeedbackText, Locale, feedback::BadText};
use serde_json::{Value, json};

use super::{catalog, ids::FormId};

/// The comment's `custom_id` inside the form.
pub const COMMENT_FIELD: &str = "comment";
/// Interaction response type: open a modal.
pub(super) const MODAL: u8 = 9;
/// Component types (docs.discord.com, component reference).
pub(super) const TEXT_INPUT: u8 = 4;
pub(super) const LABEL: u8 = 18;
/// Text input style: several lines.
pub(super) const PARAGRAPH: u8 = 2;

/// The interaction response that opens the form `form` in `locale`, its
/// field holding `current` (the comment already on the rating, cut to what
/// the field takes) so that sending it changes or removes words the rater
/// can see; with `public` (`JUDGE_PUBLIC_FEEDBACK`) its hint says the
/// comment is shown on the public web page, without the rater's name.
#[must_use]
pub fn modal(locale: Locale, form: FormId, current: Option<&str>, public: bool) -> Value {
    let m = catalog::messages(locale);
    let hint = if public {
        m.form_comment_hint_public
    } else {
        (m.form_comment_hint)(form.score)
    };
    let max = judge_core::feedback::FEEDBACK_TEXT_MAX_CHARS;
    let mut input = json!({
        "type": TEXT_INPUT,
        "custom_id": COMMENT_FIELD,
        "style": PARAGRAPH,
        "required": false,
        "max_length": max,
    });
    // Discord refuses a value longer than the field's `max_length`.
    let current: Option<String> = current
        .map(|c| c.chars().take(max).collect())
        .filter(|c: &String| !c.is_empty());
    if let (Some(current), Some(input)) = (current, input.as_object_mut()) {
        input.insert("value".to_owned(), Value::String(current));
    }
    json!({
        "type": MODAL,
        "data": {
            "custom_id": form.to_custom_id(),
            "title": (m.form_title)(form.score),
            "components": [{
                "type": LABEL,
                "label": (m.form_comment)(form.score),
                "description": hint,
                "component": input,
            }],
        },
    })
}

/// Why a submitted form records nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormProblem {
    /// It has no comment field: not a form this build opens (one from a
    /// 2.x process, submitted across the upgrade).
    NotThisForm,
    /// The comment is over its limit, or holds a control character.
    BadText(BadText),
}

/// The comment field's value in a modal submission's `data.components`,
/// whether the field sits in a Label (`{"type":18,"component":{…}}`), an
/// action row (`{"type":1,"components":[…]}`) or bare; `None` when the
/// submission has no such field. A field that is there with no `value`
/// (or a null one) was left empty: blank, not missing.
fn field(components: &Value) -> Option<&str> {
    fn value(c: &Value) -> Option<&str> {
        (c.get("custom_id").and_then(Value::as_str) == Some(COMMENT_FIELD))
            .then(|| c.get("value").and_then(Value::as_str).unwrap_or_default())
    }
    components.as_array()?.iter().find_map(|c| {
        if let Some(inner) = c.get("component") {
            value(inner)
        } else if let Some(row) = c.get("components").and_then(Value::as_array) {
            row.iter().find_map(value)
        } else {
            value(c)
        }
    })
}

/// The comment a submitted form gives, trimmed; `None` when it is blank.
///
/// # Errors
/// [`FormProblem`].
pub fn comment(components: &Value) -> Result<Option<FeedbackText>, FormProblem> {
    let text = field(components).ok_or(FormProblem::NotThisForm)?;
    FeedbackText::optional(text).map_err(FormProblem::BadText)
}

#[cfg(test)]
mod tests {
    use super::*;
    use judge_core::{CallId, Score, feedback::FEEDBACK_TEXT_MAX_CHARS};
    use uuid::Uuid;

    fn fixture(name: &str) -> Result<Value, Box<dyn std::error::Error>> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/discord")
            .join(name);
        Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
    }

    fn form(score: Score) -> FormId {
        FormId {
            call: CallId::new(Uuid::nil()),
            score,
            replace: false,
        }
    }

    /// The form, byte for byte: one optional text in a Label, as Discord's
    /// component reference has it, titled for its verdict.
    #[test]
    fn the_form_is_pinned() -> Result<(), Box<dyn std::error::Error>> {
        let got = modal(Locale::En, form(Score::Incorrect), None, false);
        assert_eq!(got, fixture("rating_form.json")?);
        let correct = modal(Locale::En, form(Score::Correct), None, false).to_string();
        assert!(correct.contains("Correct: add a comment"), "{correct}");
        assert!(correct.contains(":3\""), "the Correct form's id: {correct}");
        // With comments public, the hint says so, for either verdict.
        for score in [Score::Incorrect, Score::Correct] {
            let public = modal(Locale::En, form(score), None, true).to_string();
            assert!(public.contains("shown on the public web page"), "{public}");
        }
        // The comment on record is in the field, cut to what the field
        // takes (one merged from a 2.x rating may be two characters past
        // it, and Discord refuses a value longer than `max_length`).
        let value = |current: Option<&str>| {
            modal(Locale::En, form(Score::Correct), current, false)
                .pointer("/data/components/0/component/value")
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        assert_eq!(value(None), None);
        assert_eq!(value(Some("")), None);
        assert_eq!(value(Some("also 702.19b")).as_deref(), Some("also 702.19b"));
        let merged = "é".repeat(FEEDBACK_TEXT_MAX_CHARS + 2);
        assert_eq!(
            value(Some(&merged)).map(|v| v.chars().count()),
            Some(FEEDBACK_TEXT_MAX_CHARS)
        );
        Ok(())
    }

    /// A submitted modal, read as the bot reads any interaction.
    fn submission(
        name: &str,
    ) -> Result<super::super::wire::ModalInteraction, Box<dyn std::error::Error>> {
        match super::super::wire::Interaction::from_value(fixture(name)?)? {
            super::super::wire::Interaction::Modal(m) => Ok(m),
            _ => Err("not a modal submit".into()),
        }
    }

    /// The form's submission: the comment arrives whole and is trimmed.
    #[test]
    fn a_submitted_comment_is_read() -> Result<(), Box<dyn std::error::Error>> {
        let m = submission("rating_form_comment_submit.json")?;
        assert_eq!(
            field(&m.data.components),
            Some("  It read Bob as the wrong card.  ")
        );
        assert_eq!(FormId::parse(&m.data.custom_id)?, form(Score::Incorrect));
        assert_eq!(
            comment(&m.data.components).map(|c| c.map(|t| t.to_string())),
            Ok(Some("It read Bob as the wrong card.".to_owned()))
        );
        Ok(())
    }

    #[test]
    fn a_blank_form_has_no_comment_and_a_bad_one_is_refused() {
        let submitted = |value: &str| {
            json!([{ "type": LABEL, "component": {
                "type": TEXT_INPUT, "custom_id": COMMENT_FIELD, "value": value } }])
        };
        assert_eq!(comment(&submitted("  \n ")), Ok(None));
        // The field left empty, however Discord sends that: blank, and a
        // rating with no comment, never a form to refuse.
        for empty in [
            json!({ "type": TEXT_INPUT, "custom_id": COMMENT_FIELD }),
            json!({ "type": TEXT_INPUT, "custom_id": COMMENT_FIELD, "value": null }),
            json!({ "type": TEXT_INPUT, "custom_id": COMMENT_FIELD, "value": "" }),
        ] {
            let components = json!([{ "type": LABEL, "component": empty }]);
            assert_eq!(comment(&components), Ok(None), "{components}");
        }
        // In an action row, or bare, the field reads the same.
        let row = json!([{ "type": 1, "components": [
            { "type": TEXT_INPUT, "custom_id": COMMENT_FIELD, "value": "in a row" } ] }]);
        let bare = json!([{ "type": TEXT_INPUT, "custom_id": COMMENT_FIELD, "value": "bare" }]);
        for (components, want) in [(row, "in a row"), (bare, "bare")] {
            assert_eq!(
                comment(&components).map(|c| c.map(|t| t.to_string())),
                Ok(Some(want.to_owned()))
            );
        }
        // A form with no comment field is not this build's (2.x's had a
        // menu and "wrong" / "right"): refused, never recorded as a rating
        // with nothing said.
        let older = json!([
            { "type": LABEL, "component": { "type": 3, "custom_id": "category", "values": ["other"] } },
            { "type": LABEL, "component": {
                "type": TEXT_INPUT, "custom_id": "wrong", "value": "typed in 2.x" } },
        ]);
        for not_ours in [older, json!([]), json!(null)] {
            assert_eq!(comment(&not_ours), Err(FormProblem::NotThisForm));
        }
        let long = "x".repeat(FEEDBACK_TEXT_MAX_CHARS + 1);
        assert!(matches!(
            comment(&submitted(&long)),
            Err(FormProblem::BadText(BadText::TooLong { .. }))
        ));
        assert_eq!(
            comment(&submitted("bad\u{0}byte")),
            Err(FormProblem::BadText(BadText::Control))
        );
    }
}
