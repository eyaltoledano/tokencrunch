use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

use crate::config::{DEFAULT_BASE_URL, DEFAULT_MODEL};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoulQuestion {
    #[serde(rename = "type")]
    pub kind: String,
    pub instructions: String,
}

impl NoulQuestion {
    pub fn new(instructions: impl Into<String>) -> Self {
        Self {
            kind: "noul".to_string(),
            instructions: instructions.into(),
        }
    }
}

pub type JevQuestions = BTreeMap<String, NoulQuestion>;

#[derive(Debug, Clone, Deserialize)]
pub struct JevAnswer {
    pub noul: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct JevUsage {
    pub input_tokens: Option<usize>,
    pub output_tokens: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
#[allow(dead_code)]
pub struct JevResponse {
    pub model: Option<String>,
    pub answers: BTreeMap<String, JevAnswer>,
    pub usage: Option<JevUsage>,
}

pub trait JevAsker: Sync + Send {
    fn ask(&self, state: &Value, questions: &JevQuestions) -> Result<JevResponse, String>;
}

#[derive(Clone)]
pub struct JevClient {
    api_key: String,
    model: String,
    base_url: String,
    agent: ureq::Agent,
}

impl JevClient {
    pub fn new(api_key: String, model: Option<String>, base_url: Option<String>) -> Self {
        Self::with_timeout_val(api_key, model, base_url, Duration::from_secs(15))
    }

    pub fn with_timeout(self, timeout: Duration) -> Self {
        Self::with_timeout_val(self.api_key, Some(self.model), Some(self.base_url), timeout)
    }

    fn with_timeout_val(
        api_key: String,
        model: Option<String>,
        base_url: Option<String>,
        timeout: Duration,
    ) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout(timeout)
            .build();
        Self {
            api_key,
            model: model.unwrap_or_else(|| DEFAULT_MODEL.to_string()),
            base_url: base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_string()),
            agent,
        }
    }
}

impl JevAsker for JevClient {
    fn ask(&self, state: &Value, questions: &JevQuestions) -> Result<JevResponse, String> {
        if self.api_key.is_empty() {
            return Err("TYPESAFE_API_KEY is not configured".to_string());
        }
        let body = serde_json::json!({
            "model": self.model,
            "state": state,
            "questions": questions,
        });
        let body_str =
            serde_json::to_string(&body).map_err(|e| format!("failed to serialize request: {e}"))?;

        let resp = self
            .agent
            .post(&self.base_url)
            .set("authorization", &format!("Bearer {}", self.api_key))
            .set("content-type", "application/json")
            .send_string(&body_str);

        match resp {
            Ok(ok) => {
                let text = ok
                    .into_string()
                    .map_err(|e| format!("failed reading Jev response: {e}"))?;
                parse_jev_response(200, true, &text)
            }
            Err(ureq::Error::Status(code, resp)) => {
                let text = resp.into_string().unwrap_or_default();
                parse_jev_response(code, false, &text)
            }
            Err(ureq::Error::Transport(t)) => Err(format!("Jev network error: {t}")),
        }
    }
}

pub fn parse_jev_response(status: u16, ok: bool, text: &str) -> Result<JevResponse, String> {
    if !ok {
        let preview: String = text.chars().take(200).collect();
        return Err(format!("Jev request failed ({status}): {preview}"));
    }
    let parsed: JevResponse =
        serde_json::from_str(text).map_err(|e| format!("Jev returned malformed JSON: {e}"))?;
    Ok(parsed)
}

pub fn noul_answer(answers: &BTreeMap<String, JevAnswer>, name: &str) -> Result<f64, String> {
    let ans = answers
        .get(name)
        .ok_or_else(|| format!("missing Jev answer for {name}"))?;
    let p = ans
        .noul
        .ok_or_else(|| format!("missing noul value for {name}"))?;
    if !p.is_finite() {
        return Err(format!("non-finite Jev answer for {name}"));
    }
    Ok(p)
}
