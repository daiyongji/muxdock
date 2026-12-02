//! Parse only native outer event framing, never JSON-looking model/tool text.
use muxdock_core::manager::Agent;
use serde_json::Value;

#[derive(Debug)]
pub(super) enum Observation {
    Session(String),
    Started,
    Result { report: String, failed: bool },
    Error(String),
}
pub(super) struct Parser {
    agent: Agent,
    session: Option<String>,
    started: bool,
    result: bool,
    last_text: String,
}
impl Parser {
    pub(super) fn new(agent: Agent) -> Self {
        Self {
            agent,
            session: None,
            started: false,
            result: false,
            last_text: String::new(),
        }
    }
    pub(super) fn line(&mut self, bytes: &[u8]) -> Vec<Observation> {
        let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        if self.agent == Agent::ClaudeCode {
            self.claude(&value, &mut events);
        } else if self.agent == Agent::Codex {
            self.codex(&value, &mut events);
        }
        events
    }
    fn bind(&mut self, id: &str, events: &mut Vec<Observation>) {
        if id.is_empty() || id.len() > 256 {
            events.push(Observation::Error("invalid native session ID".into()));
        } else if let Some(original) = &self.session {
            if original != id {
                events.push(Observation::Error(
                    "native session changed within one Run".into(),
                ));
            }
        } else {
            self.session = Some(id.into());
            events.push(Observation::Session(id.into()));
        }
    }
    fn start(&mut self, events: &mut Vec<Observation>) {
        if !self.started && self.session.is_some() {
            self.started = true;
            events.push(Observation::Started);
        }
    }
    fn result(&mut self, report: &str, failed: bool, events: &mut Vec<Observation>) {
        if self.result {
            return;
        }
        self.result = true;
        if !self.started {
            events.push(Observation::Error(clip(
                if report.is_empty() {
                    "native task ended before an observed start"
                } else {
                    report
                },
                4096,
            )));
            return;
        }
        let report = if report.trim().is_empty() {
            "Native task returned no textual result."
        } else {
            report
        };
        events.push(Observation::Result {
            report: clip(report, 24 * 1024),
            failed,
        });
    }
    fn claude(&mut self, v: &Value, events: &mut Vec<Observation>) {
        if v.get("parent_tool_use_id")
            .is_some_and(|parent| !parent.is_null())
        {
            return;
        }
        if v["type"] == "system"
            && v["subtype"] == "init"
            && let Some(id) = v["session_id"].as_str()
        {
            self.bind(id, events);
        }
        if let (Some(expected), Some(actual)) = (&self.session, v["session_id"].as_str())
            && expected != actual
        {
            events.push(Observation::Error("foreign native session event".into()));
            return;
        }
        if v["type"] == "assistant" {
            self.start(events);
        }
        if v["type"] == "result" {
            let denied = v["permission_denials"]
                .as_array()
                .is_some_and(|items| !items.is_empty());
            let failed = v["is_error"].as_bool().unwrap_or(false) || denied;
            let report = v["result"].as_str().unwrap_or("");
            let report = if denied {
                format!("Native tool permission was denied.\n{report}")
            } else if report.is_empty() && failed {
                format!("Native task failed: {}", v["subtype"])
            } else {
                report.into()
            };
            self.result(&report, failed, events);
        }
    }
    fn codex(&mut self, v: &Value, events: &mut Vec<Observation>) {
        match v["type"].as_str() {
            Some("thread.started") => {
                if let Some(id) = v["thread_id"].as_str() {
                    self.bind(id, events);
                }
            }
            Some("turn.started") => self.start(events),
            Some("item.completed") if v["item"]["type"] == "agent_message" => {
                if let Some(message) = v["item"]["text"].as_str() {
                    self.last_text = clip(message, 24 * 1024);
                }
            }
            Some("turn.completed") => {
                let report = self.last_text.clone();
                self.result(&report, false, events);
            }
            Some("turn.failed") => {
                let report = v["error"]["message"]
                    .as_str()
                    .unwrap_or("native turn failed");
                self.result(report, true, events);
            }
            _ => {}
        }
    }
}
pub(super) fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.into();
    }
    let mut end = max.saturating_sub(100);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[Excerpt: original output {} bytes; remaining output not included.]",
        &text[..end],
        text.len()
    )
}
