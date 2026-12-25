//! Sessions against a local stand-in for the Messages API that checks thinking the way
//! the vendor documents it for each model:
//! <https://platform.claude.com/docs/en/build-with-claude/preserved-thinking/prefix-checks>
use super::integration_tests::serve;
use super::*;
use json::obj;
use std::hash::{Hash, Hasher};

/// A thinking configuration the documented models refuse with a 400.
fn refused(model: &str, request: &Json) -> Option<String> {
    let kind = request.get("thinking").map(|t| t.text("type")).unwrap_or_default();
    let effort = request.get("output_config").is_some();
    let refused = match model {
        "claude-haiku-4-5" => kind == "adaptive" || effort,
        "claude-opus-4-8" => kind == "enabled",
        _ => ["enabled", "disabled"].contains(&kind),
    };
    refused.then(|| format!("\"thinking.type.{kind}\" is not supported for this model."))
}
/// `messages` as the prefix check compares them: without cache markers and thinking,
/// and with a plain text equal to a text block.
fn compared(messages: &[Json]) -> String {
    let mut out = String::new();
    for message in messages {
        out += message.text("role");
        match message.get("content") {
            Some(Json::Str(text)) => out += &obj([("type", "text".into()), ("text", text.clone().into())]).encode(),
            content => {
                for block in content.map(Json::array).unwrap_or_default() {
                    if let Json::Obj(fields) = block
                        && block.text("type") != "thinking"
                    {
                        let fields = fields.iter().filter(|(key, _)| key != "cache_control").cloned();
                        out += &Json::Obj(fields.collect()).encode();
                    }
                }
            }
        }
    }
    out
}
/// What a thinking block after `messages` is tied to.
fn signature(request: &Json, messages: &[Json]) -> String {
    let part = |key| request.get(key).map(Json::encode).unwrap_or_default();
    let mut hasher = std::hash::DefaultHasher::new();
    format!("{}{}{}", part("system"), part("tools"), compared(messages)).hash(&mut hasher);
    hasher.finish().to_string()
}
/// Whether a block that is sent back stands behind something else than it was made for.
fn is_moved(request: &Json) -> bool {
    let messages = request.get("messages").unwrap().array();
    messages.iter().enumerate().any(|(i, message)| {
        let blocks = message.get("content").map(Json::array).unwrap_or_default();
        blocks.iter().enumerate().any(|(j, block)| {
            let mut before = messages[..i].to_vec();
            if j > 0 {
                let own = obj([("role", "assistant".into()), ("content", Json::Arr(blocks[..j].to_vec()))]);
                before.push(own);
            }
            block.text("type") == "thinking" && block.text("signature") != signature(request, &before)
        })
    })
}
const MOVED: &str = "messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation.";
fn error(message: &str) -> (u16, String) {
    let error = obj([("type", "invalid_request_error".into()), ("message", message.into())]);
    (400, obj([("type", "error".into()), ("error", error)]).encode())
}
/// Answers like the Messages API: one thinking block, then a text that is `answer`.
fn claude(model: &'static str, answer: &'static str) -> impl FnMut(&Json) -> (u16, String) + Send {
    move |request| {
        if let Some(message) = refused(model, request) {
            return error(&message);
        }
        if is_moved(request) {
            return error(MOVED);
        }
        let messages = request.get("messages").unwrap().array();
        let thinking = obj([
            ("type", "thinking".into()),
            ("thinking", "".into()),
            ("signature", signature(request, messages).into()),
        ]);
        let text = obj([("type", "text".into()), ("text", answer.into())]);
        (200, obj([("content", Json::Arr(vec![thinking, text]))]).encode())
    }
}
fn config(model: &str, url: String, thinking: &str) -> config::Config {
    config::Config {
        provider: config::Provider::Anthropic,
        model: model.into(),
        url,
        key: String::new(),
        thinking: thinking.into(),
        web_search: false,
        context_window: 1_000_000,
    }
}
fn ask(c: &config::Config, session: Session, query: &str, cwd: &str) -> Outcome {
    run(
        || Ok(c.clone()),
        session,
        query,
        &("zsh".into(), cwd.into()),
        &Arc::new(Mutex::new(Grid::new(80, 12))),
        &Arc::new(AtomicBool::new(false)),
        &|_| {},
    )
}
fn thinking_blocks(session: &Session) -> usize {
    let blocks = session.history.iter().flat_map(|m| m.get("content").map(Json::array).unwrap_or_default());
    blocks.filter(|b| b.text("type") == "thinking").count()
}

#[test]
fn a_cd_between_questions_keeps_the_session_and_its_thinking() {
    let (url, requests, server) = serve(3, claude("claude-sonnet-5-6", "Done."));
    let c = config("claude-sonnet-5-6", url, "off");
    let mut session = Session::default();
    for cwd in ["/tmp/one", "/tmp/two", "/tmp/three"] {
        let out = ask(&c, session, "where am I", cwd);
        assert!(!out.error, "after cd {cwd}: {} {}", out.text, out.session.last_response);
        session = out.session;
        let requests = requests.lock();
        let request = requests.last().unwrap();
        assert_eq!(request.get("system"), requests[0].get("system"));
        let question = request.get("messages").unwrap().array().last().unwrap().encode();
        assert!(question.contains(cwd), "the question does not name its directory: {question}");
    }
    server.join().unwrap();
    assert_eq!(thinking_blocks(&session), 3, "the reasoning is worth keeping");
}

#[test]
fn a_changed_setting_does_not_break_the_session() {
    let (url, _, server) = serve(2, claude("claude-sonnet-5-6", "Done."));
    let mut c = config("claude-sonnet-5-6", url, "off");
    let out = ask(&c, Session::default(), "first", "/tmp");
    assert!(!out.error, "{}", out.text);
    c.web_search = true; // Other `tools`.
    let out = ask(&c, out.session, "second", "/tmp");
    assert!(!out.error, "{} {}", out.text, out.session.last_response);
    server.join().unwrap();
}

#[test]
fn thinking_takes_the_form_the_model_accepts() {
    for model in ["claude-sonnet-5-6", "claude-opus-5-5", "claude-fable-5-2", "claude-haiku-5-5", "claude-opus-4-8", "claude-haiku-4-5"] {
        for thinking in ["off", "low", "max"] {
            let (url, requests, server) = serve(1, claude(model, "Done."));
            let out = ask(&config(model, url, thinking), Session::default(), "hi", "/tmp");
            server.join().unwrap();
            assert!(!out.error, "{model}, {thinking}: {}", out.session.last_response);
            let requests = requests.lock();
            let kind = requests[0].get("thinking").map(|t| t.text("type").to_owned());
            let expected = match (model, thinking) {
                (_, "off") => None,
                ("claude-haiku-4-5", _) => Some("enabled"),
                _ => Some("adaptive"),
            };
            assert_eq!(kind.as_deref(), expected, "{model}, {thinking}");
            let effort = requests[0].get("output_config").map(|o| o.text("effort").to_owned());
            let expected = match (model, thinking) {
                ("claude-haiku-4-5", _) | ("claude-opus-4-8", "off") => None,
                // These always think, or do unless told: little is the closest to off.
                (_, "off") => Some("low"),
                (_, effort) => Some(effort),
            };
            assert_eq!(effort.as_deref(), expected, "{model}, {thinking}");
        }
    }
}

#[test]
fn compaction_works_and_leaves_no_stale_thinking() {
    for model in ["claude-sonnet-5-6", "claude-opus-4-8", "claude-haiku-4-5"] {
        for thinking in ["off", "high"] {
            // Four questions, the summary, and two questions behind it.
            let (url, requests, server) = serve(7, claude(model, "Summary or answer."));
            let mut c = config(model, url, thinking);
            // Reached at the fifth question, and not again.
            c.context_window = 8000;
            let mut session = Session::default();
            for turn in 0..6 {
                let query = format!("question {turn} {}", "padding ".repeat(400));
                let out = ask(&c, session, &query, "/tmp");
                assert!(!out.error, "{model}, {thinking}, {turn}: {}", out.session.last_response);
                session = out.session;
            }
            server.join().unwrap();
            assert!(session.history[0].text("content").starts_with("[context compacted]"), "{model}, {thinking}");
            // Seven requests: none was refused and sent again.
            let requests = requests.lock();
            let kept = requests[5].get("messages").unwrap().array();
            assert!(kept.len() > 2, "nothing was kept behind the summary: {}", kept.len());
        }
    }
}

#[test]
fn a_session_with_invalid_thinking_is_rescued_once() {
    // The refused question, its repeat, and the next question.
    let (url, requests, server) = serve(4, claude("claude-sonnet-5-6", "Done."));
    let c = config("claude-sonnet-5-6", url, "off");
    let mut out = ask(&c, Session::default(), "first", "/tmp");
    out.session.history[0] = provider::message("user", "something else");
    for query in ["second", "third"] {
        out = ask(&c, out.session, query, "/tmp");
        assert!(!out.error, "{query}: {}", out.session.last_response);
    }
    server.join().unwrap();
    assert_eq!(thinking_blocks(&out.session), 2, "only the blocks that no longer fit are gone");
    assert_eq!(requests.lock().len(), 4);
}

#[test]
fn another_refusal_is_not_repeated() {
    let (url, requests, server) = serve(2, {
        let mut answers = claude("claude-sonnet-5-6", "Done.");
        let mut count = 0;
        move |request| {
            count += 1;
            if count == 1 { answers(request) } else { error("max_tokens: too large") }
        }
    });
    let c = config("claude-sonnet-5-6", url, "off");
    let out = ask(&c, Session::default(), "first", "/tmp");
    let out = ask(&c, out.session, "second", "/tmp");
    server.join().unwrap();
    assert!(out.error);
    assert_eq!(requests.lock().len(), 2);
    assert_eq!(thinking_blocks(&out.session), 1);
}

#[test]
fn thinking_behind_a_removed_secret_is_not_sent_back() {
    let reply = |request: &Json, i: usize| {
        let block = |kind: &str, text: &str| obj([("type", kind.into()), ("text", text.into())]);
        let messages = request.get("messages").unwrap().array();
        let mut content = vec![];
        for text in ["password=FAKE_PROBE_0123", "then this"] {
            let mut before = messages.to_vec();
            if !content.is_empty() {
                before.push(obj([("role", "assistant".into()), ("content", Json::Arr(content.clone()))]));
            }
            let mut thinking = block("thinking", "");
            thinking.set("signature", signature(request, &before).into());
            content.push(thinking);
            content.push(block("text", if i == 0 { text } else { "Done." }));
        }
        obj([("content", Json::Arr(content))]).encode()
    };
    let mut count = 0;
    let (url, _, server) = serve(2, move |request| {
        if is_moved(request) {
            return error(MOVED);
        }
        count += 1;
        (200, reply(request, count - 1))
    });
    let c = config("claude-sonnet-5-6", url, "off");
    let out = ask(&c, Session::default(), "first", "/tmp");
    assert_eq!(thinking_blocks(&out.session), 1, "the block before the secret still fits");
    let out = ask(&c, out.session, "second", "/tmp");
    assert!(!out.error, "{}", out.session.last_response);
    server.join().unwrap();
}
