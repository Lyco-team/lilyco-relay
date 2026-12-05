//! Strict wire DTO and validation for Google Gemini Decisions API (`POST /v1beta/decisions`).

use std::collections::BTreeMap;

use relay_core::RelayError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_MODEL_LEN: usize = 128;
const MAX_QUESTIONS: usize = 1_000;
const MIN_OPTIONS: usize = 2;
const MAX_OPTIONS: usize = 255;

/// Typed question kind supported by Gemini Decisions API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionQuestionKind {
    Noul,
    Choice,
    Score,
}

/// Single decision question inside `questions` map (<= 4 fields, deny_unknown_fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionQuestion {
    #[serde(rename = "type")]
    pub kind: DecisionQuestionKind,
    pub instructions: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<Value>,
}

/// Native Google Gemini Decisions API request (`POST /v1beta/decisions`, <= 4 fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeminiDecisionsReq {
    pub model: String,
    pub input: Value,
    pub questions: BTreeMap<String, DecisionQuestion>,
}

impl GeminiDecisionsReq {
    pub fn validate(&self) -> Result<(), RelayError> {
        validate_model_id(&self.model)?;
        validate_input(&self.input)?;
        if self.questions.is_empty() || self.questions.len() > MAX_QUESTIONS {
            return Err(RelayError::InvalidInput(
                "questions must contain 1..1000 items".into(),
            ));
        }
        for (key, question) in &self.questions {
            validate_question_key(key)?;
            question.validate(key)?;
        }
        Ok(())
    }

    /// Approximate input-only token count for pre-hold credit estimation.
    pub fn estimate_input_tokens(&self) -> u64 {
        let bytes = serde_json::to_vec(self).map_or(64, |v| v.len());
        ((bytes / 4).max(16)) as u64
    }

    /// Serialize request for upstream `/v1beta/decisions` with mapped upstream model ID.
    pub fn to_upstream_payload(&self, upstream_model: &str) -> Result<Value, RelayError> {
        let mut value = serde_json::to_value(self).map_err(|_| {
            RelayError::InvalidInput("decisions request serialization failed".into())
        })?;
        let Some(object) = value.as_object_mut() else {
            return Err(RelayError::InvalidInput(
                "decisions request must serialize as an object".into(),
            ));
        };
        object.insert("model".into(), Value::String(upstream_model.to_string()));
        Ok(value)
    }
}

impl DecisionQuestion {
    fn validate(&self, key: &str) -> Result<(), RelayError> {
        validate_instructions(key, &self.instructions)?;
        match self.kind {
            DecisionQuestionKind::Noul => validate_noul_criteria(key, self.criteria.as_ref()),
            DecisionQuestionKind::Choice => validate_choice_criteria(key, self.criteria.as_ref()),
            DecisionQuestionKind::Score => validate_score_criteria(key, self.criteria.as_ref()),
        }
    }
}

fn validate_model_id(raw: &str) -> Result<(), RelayError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_MODEL_LEN {
        return Err(RelayError::InvalidInput(
            "model must be 1..128 chars".into(),
        ));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(RelayError::InvalidInput(
            "model contains invalid whitespace or control chars".into(),
        ));
    }
    Ok(())
}

fn validate_input(input: &Value) -> Result<(), RelayError> {
    let valid = match input {
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => false,
    };
    if !valid {
        return Err(RelayError::InvalidInput(
            "input must be a non-empty string, array, or object".into(),
        ));
    }
    Ok(())
}

fn validate_question_key(key: &str) -> Result<(), RelayError> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_MODEL_LEN {
        return Err(RelayError::InvalidInput(
            "question key must be 1..128 chars".into(),
        ));
    }
    Ok(())
}

fn validate_instructions(key: &str, instructions: &Value) -> Result<(), RelayError> {
    let valid = match instructions {
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(items) => {
            !items.is_empty()
                && items
                    .iter()
                    .all(|item| item.is_string() || item.is_object())
        }
        _ => false,
    };
    if !valid {
        return Err(RelayError::InvalidInput(format!(
            "questions.{key}.instructions must be a non-empty string or content block array"
        )));
    }
    Ok(())
}

fn validate_noul_criteria(key: &str, criteria: Option<&Value>) -> Result<(), RelayError> {
    let Some(value) = criteria else {
        return Ok(());
    };
    let Some(map) = value.as_object() else {
        return Err(RelayError::InvalidInput(format!(
            "questions.{key}.criteria for noul must be an object"
        )));
    };
    for (field, desc) in map {
        if !matches!(field.as_str(), "true_description" | "false_description") {
            return Err(RelayError::InvalidInput(format!(
                "questions.{key}.criteria contains unsupported noul field {field}"
            )));
        }
        if !desc.is_string() {
            return Err(RelayError::InvalidInput(format!(
                "questions.{key}.criteria.{field} must be a string"
            )));
        }
    }
    Ok(())
}

fn validate_choice_criteria(key: &str, criteria: Option<&Value>) -> Result<(), RelayError> {
    let Some(map) = criteria.and_then(Value::as_object) else {
        return Err(RelayError::InvalidInput(format!(
            "questions.{key}.criteria for choice must be an object"
        )));
    };
    if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&map.len()) {
        return Err(RelayError::InvalidInput(format!(
            "questions.{key}.criteria for choice must have {MIN_OPTIONS}..{MAX_OPTIONS} options"
        )));
    }
    for (option, desc) in map {
        if option.trim().is_empty() || !desc.is_string() {
            return Err(RelayError::InvalidInput(format!(
                "questions.{key}.criteria choice options must map non-empty keys to strings"
            )));
        }
    }
    Ok(())
}

fn validate_score_criteria(key: &str, criteria: Option<&Value>) -> Result<(), RelayError> {
    let Some(levels) = criteria.and_then(Value::as_array) else {
        return Err(RelayError::InvalidInput(format!(
            "questions.{key}.criteria for score must be a string array"
        )));
    };
    if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&levels.len()) {
        return Err(RelayError::InvalidInput(format!(
            "questions.{key}.criteria for score must have {MIN_OPTIONS}..{MAX_OPTIONS} levels"
        )));
    }
    if levels
        .iter()
        .any(|level| level.as_str().is_none_or(|s| s.trim().is_empty()))
    {
        return Err(RelayError::InvalidInput(format!(
            "questions.{key}.criteria for score must contain non-empty strings"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_noul_choice_and_score_and_rewrites_model() {
        let raw = json!({
            "model": "free:gemini-decision-1",
            "input": "My card was charged twice.",
            "questions": {
                "angry": {
                    "type": "noul",
                    "instructions": "Is the customer upset?",
                    "criteria": {
                        "true_description": "Customer shows frustration",
                        "false_description": "Neutral tone"
                    }
                },
                "dept": {
                    "type": "choice",
                    "instructions": "Which team handles this?",
                    "criteria": { "billing": "Payments", "other": "" }
                },
                "urgency": {
                    "type": "score",
                    "instructions": "Rate urgency",
                    "criteria": ["low", "medium", "high"]
                }
            }
        });
        let req: GeminiDecisionsReq = serde_json::from_value(raw).unwrap();
        req.validate().unwrap();
        let payload = req.to_upstream_payload("gemini-decision-1").unwrap();
        assert_eq!(payload["model"], "gemini-decision-1");
        assert!(req.estimate_input_tokens() >= 16);
    }

    #[test]
    fn rejects_unknown_fields_and_invalid_criteria_shapes() {
        let unknown = json!({
            "model": "gemini-decision-1",
            "input": "hello",
            "questions": { "ok": { "type": "noul", "instructions": "Valid?" } },
            "injected": true
        });
        assert!(serde_json::from_value::<GeminiDecisionsReq>(unknown).is_err());

        let score_object = json!({
            "model": "gemini-decision-1",
            "input": "hello",
            "questions": {
                "urgency": {
                    "type": "score",
                    "instructions": "How urgent?",
                    "criteria": { "0": "low", "1": "high" }
                }
            }
        });
        let req: GeminiDecisionsReq = serde_json::from_value(score_object).unwrap();
        assert!(req.validate().is_err());

        let single_choice = json!({
            "model": "gemini-decision-1",
            "input": "hello",
            "questions": {
                "dept": {
                    "type": "choice",
                    "instructions": "Pick one",
                    "criteria": { "only": "one" }
                }
            }
        });
        let req: GeminiDecisionsReq = serde_json::from_value(single_choice).unwrap();
        assert!(req.validate().is_err());
    }
}
