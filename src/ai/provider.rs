//! Provider wire formats, preserving complete reasoning and tool-call messages.
use super::config::{Config, Provider};
use super::redact::redact;
use crate::json::{Json as J, obj};
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Command {
        command: String,
        explanation: String,
        pending: bool,
    },
    Chat {
        response: String,
    },
    Scrollback {
        lines: usize,
    },
    Docs,
}
#[derive(Debug)]
pub struct Call {
    pub id: String,
    pub action: Action,
}
pub struct Response {
    pub replay: Vec<J>,
    pub calls: Vec<Call>,
    pub text: String,
}
#[derive(Clone, Copy, PartialEq)]
pub enum Style {
    Anthropic,
    Responses,
    Chat,
}
pub fn style(c: &Config) -> Style {
    if c.provider == Provider::Anthropic {
        Style::Anthropic
    } else if c.url.ends_with("/responses") {
        Style::Responses
    } else {
        Style::Chat
    }
}
pub fn message(role: &str, text: &str) -> J {
    obj([("role", role.into()), ("content", text.into())])
}
fn schemas(s: Style) -> Vec<J> {
    let defs = [
        (
            "command",
            "Suggest one editable shell command",
            obj([
                ("command", obj([("type", "string".into())])),
                ("explanation", obj([("type", "string".into())])),
                ("pending", obj([("type", "boolean".into())])),
            ]),
        ),
        (
            "chat",
            "Answer the user in Markdown",
            obj([("response", obj([("type", "string".into())]))]),
        ),
        (
            "scrollback",
            "Read recent terminal output, up to 1000 lines",
            obj([(
                "lines",
                obj([
                    ("type", "integer".into()),
                    ("minimum", 1usize.into()),
                    ("maximum", 1000usize.into()),
                ]),
            )]),
        ),
        ("docs", "Read Litty yo configuration documentation", obj([])),
    ];
    defs.into_iter()
        .map(|(name, description, props)| {
            let required = if let J::Obj(p) = &props {
                J::Arr(p.iter().map(|(k, _)| k.clone().into()).collect())
            } else {
                J::Arr(vec![])
            };
            let schema = obj([
                ("type", "object".into()),
                ("properties", props),
                ("required", required),
                ("additionalProperties", false.into()),
            ]);
            match s {
                Style::Anthropic => obj([
                    ("name", name.into()),
                    ("description", description.into()),
                    ("input_schema", schema),
                ]),
                Style::Responses => obj([
                    ("type", "function".into()),
                    ("name", name.into()),
                    ("description", description.into()),
                    ("parameters", schema),
                    ("strict", true.into()),
                ]),
                Style::Chat => obj([
                    ("type", "function".into()),
                    (
                        "function",
                        obj([
                            ("name", name.into()),
                            ("description", description.into()),
                            ("parameters", schema),
                        ]),
                    ),
                ]),
            }
        })
        .collect()
}
/// How a model of the Messages API is told how much to think.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Thinking {
    /// A number of tokens (`enabled`), and none unless asked for. Claude before 4.6, and
    /// other models behind a compatible endpoint.
    Budget,
    /// `adaptive` with an effort, and none unless asked for.
    Adaptive,
    /// `adaptive` with an effort, also when nothing is asked for. Most of these models
    /// refuse to turn it off, so that the lowest effort stands for "off".
    Always,
}
/// The form that `model` documents. A Claude name without a version is taken for a current one.
fn thinking_form(model: &str) -> Thinking {
    let Some((_, name)) = model.split_once("claude") else {
        return Thinking::Budget;
    };
    // `claude-sonnet-4-5-20250929`, `claude-3-5-haiku-latest`, `claude-opus-5`. A date is no version.
    let number = |part: &str| part.parse::<u32>().ok().filter(|_| part.len() <= 2);
    let mut parts = name.split(|c: char| !c.is_ascii_alphanumeric()).skip_while(|part| number(part).is_none());
    let Some(major) = parts.next().and_then(number) else {
        return Thinking::Always;
    };
    match (major, parts.next().and_then(number).unwrap_or(0)) {
        (0..=3, _) | (4, 0..=5) => Thinking::Budget,
        (4, _) => Thinking::Adaptive,
        _ => Thinking::Always,
    }
}
/// The Qwen models that think unless told otherwise, also under a dated name such as
/// `qwen3.7-plus-2026-05-26`. Others may only think, or not know `enable_thinking`.
fn qwen_thinks_by_default(model: &str) -> bool {
    ["qwen3.5-plus", "qwen3.6-plus", "qwen3.7-plus"].iter().any(|series| {
        model.strip_prefix(series).is_some_and(|rest| {
            rest.is_empty()
                || rest.len() == "-YYYY-MM-DD".len()
                    && rest.bytes().zip("-0000-00-00".bytes()).all(|(b, form)| {
                        if form == b'0' { b.is_ascii_digit() } else { b == form }
                    })
        })
    })
}
/// The GLM series that think unless told otherwise and can be told so, also under a variant
/// name such as `glm-4.7-flash`. GLM-5.3 and later cannot turn it off, and GLM-4.5 and
/// older do not document `thinking`.
fn glm_can_turn_thinking_off(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    ["glm-4.6", "glm-4.7", "glm-5", "glm-5.1", "glm-5.2"].iter().any(|series| {
        model.strip_prefix(series).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    })
}
fn is_off(thinking: &str) -> bool {
    ["off", "none"].contains(&thinking)
}
fn set_claude_thinking(req: &mut J, c: &Config) {
    let form = thinking_form(&c.model);
    let level = c.thinking.as_str();
    if form == Thinking::Budget {
        if !is_off(level) {
            let budget = match level {
                "minimal" | "low" => 1024usize,
                "medium" => 2048,
                "high" => 4096,
                _ => 6144,
            };
            req.set("thinking", obj([("type", "enabled".into()), ("budget_tokens", budget.into())]));
        }
        return;
    }
    if is_off(level) && form == Thinking::Adaptive {
        return;
    }
    // Thinking counts towards the limit.
    req.set("max_tokens", 16_000usize.into());
    if !is_off(level) {
        req.set("thinking", obj([("type", "adaptive".into())]));
    }
    let effort = match level {
        "off" | "none" | "minimal" => "low",
        other => other,
    };
    req.set("output_config", obj([("effort", effort.into())]));
}
/// A request for a summary of `messages`: no tools, a short answer, and where the model
/// can do without it no thinking, which could use up the limit.
pub fn build_summary(c: &Config, system: &str, messages: &[J]) -> J {
    match style(c) {
        Style::Anthropic => {
            let c = Config { thinking: "off".into(), ..c.clone() };
            let mut req = build(&c, system, messages, false);
            if thinking_form(&c.model) != Thinking::Always {
                req.set("max_tokens", 2048usize.into());
                req.set("thinking", obj([("type", "disabled".into())]));
            }
            req
        }
        Style::Responses => {
            let mut req = build(c, system, messages, false);
            req.set("max_output_tokens", 2048usize.into());
            req
        }
        Style::Chat => build(c, system, messages, false),
    }
}
pub fn build(c: &Config, system: &str, history: &[J], tools: bool) -> J {
    let s = style(c);
    let mut req = obj([("model", c.model.clone().into()), ("stream", false.into())]);
    match s {
        Style::Anthropic => {
            req.set("max_tokens", 8192usize.into());
            req.set(
                "system",
                J::Arr(vec![obj([
                    ("type", "text".into()),
                    ("text", system.into()),
                    ("cache_control", obj([("type", "ephemeral".into())])),
                ])]),
            );
            let mut history = history.to_vec();
            // Cache the end of the stable conversation prefix.
            if let Some(last) = history.last_mut()
                && let Some(J::Str(text)) = last.get("content").cloned()
            {
                last.set(
                    "content",
                    J::Arr(vec![obj([
                        ("type", "text".into()),
                        ("text", text.into()),
                        ("cache_control", obj([("type", "ephemeral".into())])),
                    ])]),
                );
            }
            req.set("messages", J::Arr(history));
            set_claude_thinking(&mut req, c);
        }
        Style::Responses => {
            req.set("instructions", system.into());
            req.set("input", J::Arr(history.to_vec()));
            req.set("store", false.into());
            req.set("max_output_tokens", 8192usize.into());
            req.set("prompt_cache_key", "litty".into());
            req.set(
                "include",
                J::Arr(vec!["reasoning.encrypted_content".into()]),
            );
            if c.provider == Provider::Qwen && is_off(&c.thinking) && qwen_thinks_by_default(&c.model) {
                req.set("enable_thinking", false.into());
            } else if let Some(effort) = reasoning(c) {
                req.set("reasoning", obj([("effort", effort.into())]));
            }
        }
        Style::Chat => {
            let mut messages = vec![message("system", system)];
            messages.extend_from_slice(history);
            if c.provider == Provider::OpenRouter && c.model.starts_with("qwen/") {
                mark_cache(&mut messages[0]);
                if let Some(last) = messages.iter_mut().rev().find(|m| m.text("role") == "user") {
                    mark_cache(last);
                }
            }
            req.set("messages", J::Arr(messages));
            if is_off(&c.thinking)
                && (c.provider == Provider::DeepSeek
                    || c.provider == Provider::Zai && glm_can_turn_thinking_off(&c.model))
            {
                // On unless told otherwise.
                req.set("thinking", obj([("type", "disabled".into())]));
            } else if c.provider == Provider::Qwen && is_off(&c.thinking) && qwen_thinks_by_default(&c.model) {
                req.set("enable_thinking", false.into());
            } else if c.provider == Provider::Kimi && !c.model.contains("k2") {
                req.set("reasoning_effort", kimi_effort(&c.thinking).into());
            } else if let Some(effort) = reasoning(c) {
                match c.provider {
                    Provider::OpenRouter => req.set("reasoning", obj([("effort", effort.into())])),
                    Provider::DeepSeek | Provider::Kimi | Provider::Zai => {
                        req.set("thinking", obj([("type", "enabled".into())]))
                    }
                    Provider::Qwen => req.set("enable_thinking", true.into()),
                    _ => req.set("reasoning_effort", effort.into()),
                }
            }
        }
    }
    if tools {
        let mut list = schemas(s);
        if s == Style::Anthropic
            && let Some(t) = list.last_mut()
        {
            t.set("cache_control", obj([("type", "ephemeral".into())]));
        }
        if c.web_search {
            match s {
                Style::Anthropic => list.push(obj([
                    ("type", "web_search_20250305".into()),
                    ("name", "web_search".into()),
                ])),
                Style::Responses => list.push(obj([("type", "web_search".into())])),
                Style::Chat => {}
            }
        }
        req.set("tools", J::Arr(list));
        if s != Style::Anthropic {
            req.set("parallel_tool_calls", false.into());
        }
        if c.provider == Provider::OpenRouter && c.model.starts_with("anthropic/") {
            req.set("cache_control", obj([("type", "ephemeral".into())]));
        }
    }
    req
}
fn reasoning(c: &Config) -> Option<&str> {
    let off = is_off(&c.thinking);
    if c.provider == Provider::OpenAi && c.model.starts_with("gpt-5.2") {
        return Some(match c.thinking.as_str() {
            "off" | "none" => "none",
            "minimal" => "low",
            "max" => "xhigh",
            other => other,
        });
    }
    if off && c.provider == Provider::OpenRouter && c.model.contains("claude") && thinking_form(&c.model) == Thinking::Always {
        Some("low")
    } else if off {
        None
    } else {
        Some(match c.thinking.as_str() {
            "max" => "high",
            other => other,
        })
    }
}
/// Kimi K3 and later always think, at the highest effort unless told otherwise. They
/// take an effort instead of `thinking`, and not all of them take "medium".
fn kimi_effort(thinking: &str) -> &'static str {
    match thinking {
        "medium" | "high" => "high",
        "max" => "max",
        _ => "low",
    }
}
fn mark_cache(message: &mut J) {
    if let Some(J::Str(text)) = message.get("content").cloned() {
        message.set(
            "content",
            J::Arr(vec![obj([
                ("type", "text".into()),
                ("text", text.into()),
                ("cache_control", obj([("type", "ephemeral".into())])),
            ])]),
        );
    }
}
pub fn headers(c: &Config) -> Vec<String> {
    let mut h = vec!["Content-Type: application/json".into()];
    if c.provider == Provider::Anthropic {
        h.push(format!("x-api-key: {}", c.key));
        h.push("anthropic-version: 2023-06-01".into());
    } else if !c.key.is_empty() {
        h.push(format!("Authorization: Bearer {}", c.key));
    }
    h
}
fn action(name: &str, args: &J) -> Result<Action, String> {
    let required = |key| {
        args.get(key)
            .and_then(J::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("AI {name} tool missing {key}"))
    };
    match name {
        "command" => {
            let command = required("command")?;
            if command.is_empty() || command.len() > 64 * 1024 {
                return Err("AI command is empty or too large".into());
            }
            Ok(Action::Command {
                command,
                explanation: required("explanation")?,
                pending: args
                    .get("pending")
                    .and_then(J::boolean)
                    .ok_or("AI command missing pending")?,
            })
        }
        "chat" => Ok(Action::Chat {
            response: required("response")?,
        }),
        "scrollback" => Ok(Action::Scrollback {
            lines: args
                .get("lines")
                .and_then(J::usize)
                .ok_or("AI scrollback missing lines")?
                .clamp(1, 1000),
        }),
        "docs" => Ok(Action::Docs),
        _ => Err(format!("Unknown AI tool: {name}")),
    }
}
pub fn parse(s: Style, body: &str) -> Result<Response, String> {
    let root = J::parse(body)?;
    if root.get("error").is_some_and(|e| *e != J::Null) {
        return Err("AI provider returned an error; use yo show last response".into());
    }
    let mut response = Response {
        replay: vec![],
        calls: vec![],
        text: String::new(),
    };
    match s {
        Style::Anthropic => {
            let content = root.get("content").ok_or("Missing Anthropic content")?;
            for b in content.array() {
                match b.text("type") {
                    "tool_use" => response.calls.push(Call {
                        id: b.text("id").into(),
                        action: action(
                            b.text("name"),
                            b.get("input").ok_or("Missing tool input")?,
                        )?,
                    }),
                    "text" => response.text.push_str(b.text("text")),
                    _ => {}
                }
            }
            response.replay.push(obj([
                ("role", "assistant".into()),
                ("content", content.clone()),
            ]));
        }
        Style::Responses => {
            for b in root
                .get("output")
                .ok_or("Missing Responses output")?
                .array()
            {
                response.replay.push(b.clone());
                match b.text("type") {
                    "function_call" => response.calls.push(Call {
                        id: b.text("call_id").into(),
                        action: action(b.text("name"), &J::parse(b.text("arguments"))?)?,
                    }),
                    "message" => {
                        for c in b.get("content").map(J::array).unwrap_or_default() {
                            if c.text("type") == "output_text" {
                                response.text.push_str(c.text("text"));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Style::Chat => {
            let m = root
                .get("choices")
                .and_then(|c| c.array().first())
                .and_then(|c| c.get("message"))
                .ok_or("Missing chat completion")?;
            response.text = m.text("content").into();
            response.replay.push(m.clone());
            for c in m.get("tool_calls").map(J::array).unwrap_or_default() {
                let f = c.get("function").ok_or("Missing function")?;
                response.calls.push(Call {
                    id: c.text("id").into(),
                    action: action(f.text("name"), &J::parse(f.text("arguments"))?)?,
                });
            }
        }
    }
    if response.calls.iter().any(|c| c.id.is_empty()) {
        return Err("AI tool call has no ID".into());
    }
    Ok(response)
}
/// Removes secrets from the texts and tool calls of a reply that is sent again with the
/// next request, and returns how many. All else stays as it came: a provider rejects
/// signed or encrypted reasoning that was changed.
pub fn redact_replay(s: Style, replay: &mut [J]) -> usize {
    let mut hits = 0;
    for item in replay {
        match s {
            Style::Anthropic => {
                if let Some(J::Arr(blocks)) = member(item, "content") {
                    let mut is_changed = false;
                    blocks.retain_mut(|block| {
                        // Tied to the text before it: Claude refuses it behind a changed one.
                        if is_changed && is_thinking(block) {
                            return false;
                        }
                        let removed = match block.text("type") {
                            "text" => member(block, "text").map_or(0, redact_strings),
                            "tool_use" => member(block, "input").map_or(0, redact_strings),
                            _ => 0,
                        };
                        is_changed |= removed > 0;
                        hits += removed;
                        true
                    });
                }
            }
            Style::Responses => match item.text("type") {
                "message" => {
                    for part in members(item, "content") {
                        hits += member(part, "text").map_or(0, redact_strings);
                        hits += member(part, "refusal").map_or(0, redact_strings);
                    }
                }
                "function_call" => hits += member(item, "arguments").map_or(0, redact_arguments),
                _ => {}
            },
            Style::Chat => {
                if let Some(content @ J::Str(_)) = member(item, "content") {
                    hits += redact_strings(content);
                }
                hits += member(item, "refusal").map_or(0, redact_strings);
                for part in members(item, "content") {
                    hits += member(part, "text").map_or(0, redact_strings);
                }
                for call in members(item, "tool_calls") {
                    let arguments = member(call, "function").and_then(|f| member(f, "arguments"));
                    hits += arguments.map_or(0, redact_arguments);
                }
            }
        }
    }
    hits
}
fn is_thinking(block: &J) -> bool {
    ["thinking", "redacted_thinking"].contains(&block.text("type"))
}
/// Whether `c`'s model can refuse its earlier thinking behind another system prompt,
/// other tools or other messages. Current Claude models do; some other providers
/// refuse a history that lacks it.
pub fn ties_thinking(c: &Config) -> bool {
    [Provider::Anthropic, Provider::OpenRouter].contains(&c.provider) && c.model.contains("claude")
}
/// The Messages API's answer to a thinking block that no longer fits what is before it.
pub fn refuses_thinking(body: &str) -> bool {
    body.contains("bound to a different conversation")
}
/// Removes the thinking from earlier replies, and returns whether there was any. The
/// vendor allows to leave out all of it, but not some in the middle.
pub fn drop_thinking(history: &mut [J]) -> bool {
    let mut dropped = false;
    for message in history {
        if let Some(J::Arr(blocks)) = member(message, "content") {
            let before = blocks.len();
            blocks.retain(|block| !is_thinking(block));
            dropped |= blocks.len() < before;
        }
        // OpenRouter's form.
        if let J::Obj(fields) = message {
            let before = fields.len();
            fields.retain(|(key, _)| !["reasoning", "reasoning_details"].contains(&key.as_str()));
            dropped |= fields.len() < before;
        }
    }
    dropped
}
fn member<'a>(value: &'a mut J, key: &str) -> Option<&'a mut J> {
    let J::Obj(pairs) = value else { return None };
    pairs.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
}
fn members<'a>(value: &'a mut J, key: &str) -> &'a mut [J] {
    match member(value, key) {
        Some(J::Arr(items)) => items,
        _ => &mut [],
    }
}
fn redact_strings(value: &mut J) -> usize {
    match value {
        J::Str(text) => {
            let (clean, hits) = redact(text);
            if hits > 0 {
                *value = clean.into_owned().into();
            }
            hits
        }
        J::Arr(items) => items.iter_mut().map(redact_strings).sum(),
        J::Obj(pairs) => pairs.iter_mut().map(|(_, v)| redact_strings(v)).sum(),
        _ => 0,
    }
}
/// The arguments of a tool call are JSON in a string: it must stay valid.
fn redact_arguments(value: &mut J) -> usize {
    let Some(Ok(mut arguments)) = value.as_str().map(J::parse) else {
        return redact_strings(value);
    };
    let hits = redact_strings(&mut arguments);
    if hits > 0 {
        *value = arguments.encode().into();
    }
    hits
}
pub fn tool_results(s: Style, results: Vec<(String, String)>) -> Vec<J> {
    match s {
        Style::Anthropic => vec![obj([
            ("role", "user".into()),
            (
                "content",
                J::Arr(
                    results
                        .into_iter()
                        .map(|(id, text)| {
                            obj([
                                ("type", "tool_result".into()),
                                ("tool_use_id", id.into()),
                                ("content", text.into()),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])],
        Style::Responses => results
            .into_iter()
            .map(|(id, text)| {
                obj([
                    ("type", "function_call_output".into()),
                    ("call_id", id.into()),
                    ("output", text.into()),
                ])
            })
            .collect(),
        Style::Chat => results
            .into_iter()
            .map(|(id, text)| {
                obj([
                    ("role", "tool".into()),
                    ("tool_call_id", id.into()),
                    ("content", text.into()),
                ])
            })
            .collect(),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn c(p: Provider) -> Config {
        let (u, m, w) = p.defaults();
        Config {
            provider: p,
            url: u.into(),
            model: m.into(),
            key: "secret".into(),
            thinking: "off".into(),
            web_search: false,
            context_window: w,
        }
    }
    #[test]
    fn builds_three_wire_styles() {
        for p in [Provider::Anthropic, Provider::OpenAi, Provider::Ollama] {
            let c = c(p);
            let r = build(&c, "system", &[message("user", "hi")], true);
            assert_eq!(J::parse(&r.encode()).unwrap(), r);
            assert_eq!(r.get("tools").unwrap().array().len(), 4);
            assert!(!r.encode().contains("secret"));
        }
    }
    #[test]
    fn the_thinking_form_follows_the_model_name() {
        for (form, models) in [
            (Thinking::Budget, &["claude-sonnet-4-5-20250929", "claude-haiku-4-5", "claude-opus-4-20250514", "claude-3-5-haiku-latest", "claude-opus-4-1", "glm-4.7"][..]),
            (Thinking::Adaptive, &["claude-sonnet-4-6", "claude-opus-4-8", "anthropic.claude-opus-4-7"]),
            (Thinking::Always, &["claude-sonnet-5-6", "claude-opus-5", "claude-haiku-5-5", "claude-fable-5-2", "claude-mythos-preview", "claude-next-10"]),
        ] {
            for model in models {
                assert_eq!(thinking_form(model), form, "{model}");
            }
        }
    }
    #[test]
    fn chat_providers_get_the_thinking_form_of_their_model() {
        for (provider, model, thinking, expected) in [
            // On unless told otherwise.
            (Provider::DeepSeek, "deepseek-flash", "off", r#"{"thinking":{"type":"disabled"}}"#),
            (Provider::DeepSeek, "deepseek-flash", "high", r#"{"thinking":{"type":"enabled"}}"#),
            // Always on, at the highest effort unless told otherwise, and without `thinking`.
            (Provider::Kimi, "kimi-k3.1-pro", "off", r#"{"reasoning_effort":"low"}"#),
            (Provider::Kimi, "kimi-k3.1-pro", "medium", r#"{"reasoning_effort":"high"}"#),
            (Provider::Kimi, "kimi-k3.1-pro", "max", r#"{"reasoning_effort":"max"}"#),
            (Provider::Kimi, "kimi-k2.6", "off", "{}"),
            (Provider::Kimi, "kimi-k2.6", "high", r#"{"thinking":{"type":"enabled"}}"#),
            (Provider::OpenRouter, "anthropic/claude-sonnet-5.6", "off", r#"{"reasoning":{"effort":"low"}}"#),
            (Provider::OpenRouter, "anthropic/claude-sonnet-4.5", "off", "{}"),
            (Provider::OpenRouter, "qwen/qwen3", "high", r#"{"reasoning":{"effort":"high"}}"#),
            (Provider::Zai, "glm-4.6", "off", r#"{"thinking":{"type":"disabled"}}"#),
            (Provider::Zai, "glm-4.7", "off", r#"{"thinking":{"type":"disabled"}}"#),
            (Provider::Zai, "glm-4.7-flash", "none", r#"{"thinking":{"type":"disabled"}}"#),
            (Provider::Zai, "glm-5", "off", r#"{"thinking":{"type":"disabled"}}"#),
            (Provider::Zai, "glm-5-turbo", "off", r#"{"thinking":{"type":"disabled"}}"#),
            (Provider::Zai, "glm-5.1", "off", r#"{"thinking":{"type":"disabled"}}"#),
            (Provider::Zai, "glm-5.2", "off", r#"{"thinking":{"type":"disabled"}}"#),
            (Provider::Zai, "GLM-5.2", "off", r#"{"thinking":{"type":"disabled"}}"#),
            (Provider::Zai, "GLM-4.7-Flash", "off", r#"{"thinking":{"type":"disabled"}}"#),
            (Provider::Zai, "glm-4.7", "high", r#"{"thinking":{"type":"enabled"}}"#),
            // These cannot turn it off, or do not document the field.
            (Provider::Zai, "glm-5.3", "off", "{}"),
            (Provider::Zai, "GLM-5.3-Flash", "off", "{}"),
            (Provider::Zai, "glm-5.4", "off", "{}"),
            (Provider::Zai, "glm-4.5", "off", "{}"),
            (Provider::Zai, "glm-4.5-air", "off", "{}"),
            (Provider::Zai, "glm-4.6v", "off", "{}"),
            (Provider::Zai, "glm-4", "off", "{}"),
            (Provider::Zai, "my-model", "off", "{}"),
            // These think unless told otherwise, also under a dated name.
            (Provider::Qwen, "qwen3.5-plus", "off", r#"{"enable_thinking":false}"#),
            (Provider::Qwen, "qwen3.6-plus", "none", r#"{"enable_thinking":false}"#),
            (Provider::Qwen, "qwen3.7-plus", "off", r#"{"enable_thinking":false}"#),
            (Provider::Qwen, "qwen3.5-plus-2026-02-15", "off", r#"{"enable_thinking":false}"#),
            (Provider::Qwen, "qwen3.7-plus-2026-05-26", "off", r#"{"enable_thinking":false}"#),
            (Provider::Qwen, "qwen3.7-plus", "high", r#"{"enable_thinking":true}"#),
            (Provider::Qwen, "qwen3.7-plus-2026-05-26", "low", r#"{"enable_thinking":true}"#),
            // Others may only think, or not know the field.
            (Provider::Qwen, "qwen-plus", "off", "{}"),
            (Provider::Qwen, "qwen3.7-plus-character", "off", "{}"),
            (Provider::Qwen, "qwen3.7-plus-2026-05", "off", "{}"),
            (Provider::Qwen, "qwen3.8-max", "off", "{}"),
            (Provider::Qwen, "my-model", "off", "{}"),
            // The field is Qwen's own.
            (Provider::Ollama, "qwen3.7-plus", "off", "{}"),
            (Provider::Ollama, "glm-4.7", "off", "{}"),
        ] {
            let c = Config { model: model.into(), thinking: thinking.into(), ..c(provider) };
            let J::Obj(fields) = build(&c, "system", &[message("user", "hi")], true) else { panic!("no object") };
            let sent = fields.into_iter().filter(|(key, _)| ["thinking", "reasoning", "reasoning_effort", "enable_thinking"].contains(&key.as_str()));
            assert_eq!(J::Obj(sent.collect()).encode(), expected, "{model}, {thinking}");
        }
    }
    #[test]
    fn every_qwen_and_zai_request_turns_thinking_off() {
        for (config, field, off) in [
            (c(Provider::Qwen), "enable_thinking", J::Bool(false)),
            (responses(Provider::Qwen, "qwen3.7-plus"), "enable_thinking", J::Bool(false)),
            (c(Provider::Zai), "thinking", obj([("type", "disabled".into())])),
        ] {
            let mut history = vec![message("user", "hi")];
            let question = build(&config, "system", &history, true);
            history.extend(tool_results(style(&config), vec![("1".into(), "done".into())]));
            let follow_up = build(&config, "system", &history, true);
            let summary = build_summary(&config, "system", &history);
            for request in [question, follow_up, summary] {
                assert_eq!(request.get(field), Some(&off), "{}", request.encode());
            }
        }
    }
    fn responses(p: Provider, model: &str) -> Config {
        Config { url: "https://host/v1/responses".into(), model: model.into(), ..c(p) }
    }
    #[test]
    fn responses_requests_get_the_thinking_form_of_their_model() {
        for (provider, model, thinking, expected) in [
            (Provider::Qwen, "qwen3.7-plus", "off", r#"{"enable_thinking":false}"#),
            (Provider::Qwen, "qwen3.5-plus-2026-02-15", "none", r#"{"enable_thinking":false}"#),
            (Provider::Qwen, "qwen3.7-plus", "high", r#"{"reasoning":{"effort":"high"}}"#),
            (Provider::Qwen, "qwen3.8-max", "off", "{}"),
            (Provider::OpenAi, "gpt-5.2", "off", r#"{"reasoning":{"effort":"none"}}"#),
            (Provider::OpenAi, "gpt-5.2", "high", r#"{"reasoning":{"effort":"high"}}"#),
            (Provider::OpenAi, "qwen3.7-plus", "off", "{}"),
            (Provider::Zai, "glm-4.7", "off", "{}"),
        ] {
            let c = Config { thinking: thinking.into(), ..responses(provider, model) };
            let J::Obj(fields) = build(&c, "system", &[message("user", "hi")], true) else { panic!("no object") };
            let sent = fields.into_iter().filter(|(key, _)| ["thinking", "reasoning", "reasoning_effort", "enable_thinking"].contains(&key.as_str()));
            assert_eq!(J::Obj(sent.collect()).encode(), expected, "{provider:?} {model}, {thinking}");
        }
    }
    #[test]
    fn thinking_is_dropped_in_both_wire_forms_and_nothing_else() {
        for (message, expected) in [
            (
                r#"{"role":"assistant","content":[{"type":"thinking","signature":"s"},{"type":"redacted_thinking","data":"d"},{"type":"text","text":"a"}]}"#,
                r#"{"role":"assistant","content":[{"type":"text","text":"a"}]}"#,
            ),
            (
                r#"{"role":"assistant","content":"a","reasoning":"r","reasoning_details":[{"signature":"s"}]}"#,
                r#"{"role":"assistant","content":"a"}"#,
            ),
        ] {
            let mut history = [J::parse(message).unwrap()];
            assert!(drop_thinking(&mut history));
            assert_eq!(history[0], J::parse(expected).unwrap());
            assert!(!drop_thinking(&mut history), "nothing is left to drop");
        }
    }
    #[test]
    fn parses_tools_all_styles() {
        for (s, b) in [
            (
                Style::Anthropic,
                r#"{"content":[{"type":"thinking","thinking":"think","signature":"sig"},{"type":"tool_use","id":"1","name":"docs","input":{}}]}"#,
            ),
            (
                Style::Responses,
                r#"{"output":[{"type":"reasoning","encrypted_content":"abc"},{"type":"function_call","call_id":"1","name":"docs","arguments":"{}"}]}"#,
            ),
            (
                Style::Chat,
                r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"1","function":{"name":"docs","arguments":"{}"}}]}}]}"#,
            ),
        ] {
            let r = parse(s, b).unwrap();
            assert_eq!(r.calls[0].action, Action::Docs);
            assert!(!r.replay.is_empty());
            assert!(!tool_results(s, vec![("1".into(), "done".into())]).is_empty());
        }
    }
    #[test]
    fn a_reply_changes_only_where_a_secret_was() {
        for (style, reply, expected, hits) in [
            // Nothing to remove: not even the spaces in the arguments change.
            (
                Style::Chat,
                r#"{"content":null,"reasoning_content":"token=FAKE_0123","tool_calls":[{"id":"1","function":{"name":"x","arguments":"{ \"command\" : \"ls\" }"}}]}"#,
                None,
                0,
            ),
            (Style::Anthropic, r#"{"content":[{"type":"redacted_thinking","data":"token=FAKE_0123"},{"type":"web_search_tool_result","content":[{"encrypted_content":"token=FAKE_0123"}]}]}"#, None, 0),
            (Style::Responses, r#"{"type":"reasoning","encrypted_content":"token=FAKE_0123"}"#, None, 0),
            (
                Style::Chat,
                r#"{"content":[{"type":"text","text":"token=FAKE_0123"}],"tool_calls":[{"function":{"arguments":"{\"command\":\"x token=\\\"FAKE 1\\\" y\"}"}}]}"#,
                Some(r#"{"content":[{"type":"text","text":"token=[REDACTED:secret]"}],"tool_calls":[{"function":{"arguments":"{\"command\":\"x token=[REDACTED:secret] y\"}"}}]}"#),
                2,
            ),
            (
                Style::Chat,
                r#"{"content":null,"refusal":"No: token=FAKE_0123"}"#,
                Some(r#"{"content":null,"refusal":"No: token=[REDACTED:secret]"}"#),
                1,
            ),
            (
                Style::Responses,
                r#"{"type":"message","content":[{"type":"refusal","refusal":"No: token=FAKE_0123"}]}"#,
                Some(r#"{"type":"message","content":[{"type":"refusal","refusal":"No: token=[REDACTED:secret]"}]}"#),
                1,
            ),
            // Not valid JSON.
            (
                Style::Responses,
                r#"{"type":"function_call","arguments":"{token=FAKE_0123 "}"#,
                Some(r#"{"type":"function_call","arguments":"{token=[REDACTED:secret] "}"#),
                1,
            ),
        ] {
            let mut replay = [J::parse(reply).unwrap()];
            assert_eq!(redact_replay(style, &mut replay), hits, "{reply}");
            assert_eq!(replay[0].encode(), J::parse(expected.unwrap_or(reply)).unwrap().encode());
        }
    }
    #[test]
    fn bounded_scrollback_and_command_validation() {
        assert_eq!(
            action("scrollback", &obj([("lines", 99999usize.into())])).unwrap(),
            Action::Scrollback { lines: 1000 }
        );
        assert!(action("command", &obj([])).is_err());
    }
}
