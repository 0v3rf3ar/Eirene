#[test]
fn chatgpt_honors_proxy_environment_while_local_ollama_bypasses_it() {
    let chatgpt = super::http::provider_curl(
        super::Protocol::ChatGptPlan,
        "https://api.openai.com/v1/models",
        None,
    );
    let ollama = super::http::provider_curl(
        super::Protocol::Ollama,
        "http://localhost:11434/api/tags",
        None,
    );
    assert!(!chatgpt.get_args().any(|arg| arg == "--noproxy"));
    assert!(ollama.get_args().any(|arg| arg == "--noproxy"));
}

use super::{TranscriptMessage, chat_messages, http::parse_response, read_provider_stream};

#[test]
fn reconnects_without_repeating_completed_tools_or_visible_text() {
    use super::{PromptOptions, Protocol, ResponseTools, ToolResult, prompt};
    use std::{
        cell::Cell,
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        time::Duration,
    };

    let listener = match TcpListener::bind("127.0.0.1:0") {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return,
        result => result.unwrap(),
    };
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let replies = [
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"check","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#,
        "data: {\"choices\":[{\"delta\":{\"content\":\"Vér\"}}]}\n\ndata: {\"choices\":[",
        r#"data: {"choices":[{"delta":{"content":"Vérified"},"finish_reason":"stop"}]}"#,
    ];
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            requests.push(body);
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{reply}").unwrap();
        }
        requests
    });
    let calls = Cell::new(0);
    let tools = ResponseTools {
        specs: &[serde_json::json!({"name":"check","parameters":{"type":"object"}})],
        call: &|_, _| {
            calls.set(calls.get() + 1);
            Ok(ToolResult {
                output: "verified tool result".into(),
                error: false,
                image: None,
            })
        },
        batch: None,
        background: &|_| Ok(None),
    };
    let mut visible = String::new();
    prompt(
        Some(&endpoint),
        "deepseek-flash",
        None,
        &[TranscriptMessage {
            role: "user",
            content: "Check".into(),
        }],
        PromptOptions {
            protocol: Protocol::DeepSeek,
            timeout: Some(5),
            response_tools: Some(&tools),
            ..Default::default()
        },
        None,
        |chunk| {
            visible.push_str(chunk);
            Ok(())
        },
    )
    .unwrap();
    let requests = server.join().unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(requests[1], requests[2]);
    assert!(String::from_utf8_lossy(&requests[2]).contains("verified tool result"));
    assert_eq!(visible, "Vérified");
}

fn message(role: &'static str, content: &str) -> TranscriptMessage {
    TranscriptMessage {
        role,
        content: content.to_owned(),
    }
}

#[test]
fn reuses_metadata_for_the_same_model_endpoint_and_credential() {
    let cache = std::sync::Mutex::new(Vec::new());
    let load = |endpoint, model, key, value| {
        super::metadata::cached_metadata(&cache, endpoint, model, key, || Ok(value)).unwrap()
    };
    assert_eq!(load("one", "model", Some("token"), 32), 32);
    assert_eq!(load("one", "model", Some("token"), 64), 32);
    assert_eq!(load("two", "model", Some("token"), 64), 64);
    assert_eq!(load("one", "other", Some("token"), 128), 128);
    assert_eq!(load("one", "model", Some("other"), 256), 256);
}

#[test]
fn reads_provider_specific_cached_token_counts() {
    for (protocol, field) in [
        (super::Protocol::DeepSeek, "prompt_cache_hit_tokens"),
        (super::Protocol::Kimi, "cached_tokens"),
    ] {
        let input = format!(
            r#"data: {{"choices":[{{"finish_reason":"stop"}}],"usage":{{"prompt_tokens":100,"{field}":80}}}}
HTTP_STATUS=200"#
        );
        let stream = read_provider_stream(input.as_bytes(), protocol, |_| Ok(())).unwrap();
        assert_eq!(stream.usage.input_tokens, 100);
        assert_eq!(stream.usage.cached_input_tokens, 80);
    }
}

#[test]
fn coalesces_gemini_text_without_combining_signed_parts() {
    let input = br#"data: {"candidates":[{"content":{"parts":[{"text":"first"},{"text":" second"}]}}]}
data: {"candidates":[{"content":{"parts":[{"text":"signed","thoughtSignature":"fixture"},{"text":" third"},{"text":" fourth"}]},"finishReason":"STOP"}]}
HTTP_STATUS=200"#;
    let mut visible = String::new();
    let reply = read_provider_stream(&input[..], super::Protocol::Gemini, |chunk| {
        visible.push_str(chunk);
        Ok(())
    })
    .unwrap();
    assert_eq!(visible, "first secondsigned third fourth");
    assert_eq!(
        reply.response_items,
        vec![
            super::json!({"text":"first second"}),
            super::json!({"text":"signed", "thoughtSignature":"fixture"}),
            super::json!({"text":" third fourth"}),
        ]
    );
}

#[test]
fn reads_anthropic_events_without_exposing_thinking() {
    let input = br#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":5,"cache_read_input_tokens":10,"cache_creation_input_tokens":2,"output_tokens":1}}}

event: content_block_delta
data: {"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hidden"}}

event: content_block_delta
data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"hello"}}

event: message_delta
data: {"type":"message_delta","usage":{"input_tokens":5,"output_tokens":4}}

event: message_stop
data: {"type":"message_stop"}

HTTP_STATUS=200"#;
    let protocol = super::Protocol::Anthropic;
    let mut text = String::new();
    let stream = read_provider_stream(&input[..], protocol, |piece| {
        text.push_str(piece);
        Ok(())
    })
    .unwrap();
    stream.check_for(protocol, "http://localhost").unwrap();
    assert_eq!(text, "hello");
    assert_eq!(stream.usage.input_tokens, 17);
    assert_eq!(stream.usage.cached_input_tokens, 10);
    assert_eq!(stream.usage.output_tokens, 4);
}

#[test]
fn reads_openai_sse_with_final_usage() {
    let input = br#"data: {"choices":[{"delta":{"content":"hello"}}]}

data: {"choices":[],"usage":{"prompt_tokens":21,"completion_tokens":4}}

data: [DONE]
HTTP_STATUS=200"#;
    let mut answer = String::new();
    let protocol = super::Protocol::OpenAi;
    let stream = read_provider_stream(&input[..], protocol, |piece| {
        answer.push_str(piece);
        Ok(())
    })
    .unwrap();
    stream.check_for(protocol, "http://localhost").unwrap();
    assert_eq!(answer, "hello");
    assert_eq!(stream.usage.input_tokens, 21);
    assert_eq!(stream.usage.output_tokens, 4);
}

#[test]
fn uses_the_smallest_positive_advertised_context() {
    let response = serde_json::json!({"model_info": {
        "encoder.context_length": 32768,
        "decoder.context_length": 8192,
        "invalid.context_length": 0,
        "unrelated": 1024,
    }});
    assert_eq!(super::ollama::context_limit(&response), Some(8192));
    assert_eq!(super::ollama::context_limit(&serde_json::json!({})), None);
}

#[test]
fn leaves_unanswered_legacy_requests_out_of_chat_history() {
    let messages = [
        message("user", "older interrupted request"),
        message("user", "older tool-only request"),
        message("user", "hello"),
    ];
    let chat = chat_messages(&messages);
    assert_eq!(chat.len(), 1);
    assert_eq!(chat[0].content, "hello");
}

#[test]
fn keeps_user_shell_results_across_unanswered_requests() {
    let result = crate::user_shell::Result {
        output: "a result".into(),
        status: "0".into(),
        seconds: 0.0,
    }
    .record("printf result");
    let messages = [
        message("user", "original question"),
        message("assistant", "original answer"),
        message("user", &result),
        message("user", "interrupted request"),
        message("user", "follow-up"),
    ];
    let chat = chat_messages(&messages);
    assert_eq!(chat.len(), 4);
    assert_eq!(chat[3].content, format!("{result}\n\nfollow-up"));
}

#[test]
fn keeps_completed_turns_and_ends_with_the_current_prompt() {
    let messages = [
        message("user", "original question"),
        message("assistant", "original answer"),
        message("user", "interrupted request"),
        message("user", "follow-up"),
    ];
    let chat = chat_messages(&messages);
    assert_eq!(
        chat.iter().map(|message| message.role).collect::<Vec<_>>(),
        ["system", "user", "assistant", "user"]
    );
    assert_eq!(chat[1].content, "original question");
    assert_eq!(chat[3].content, "follow-up");
}

#[test]
fn streams_visible_text_and_checks_completion() {
    let records = br#"{"message":{"thinking":"hidden","content":""},"done":false}
{"message":{"content":"hello "},"done":false}
{"message":{"content":"world"},"done":true}
HTTP_STATUS=200"#;
    let mut chunks = Vec::new();
    read_provider_stream(&records[..], super::Protocol::Ollama, |text| {
        chunks.push(text.to_owned());
        Ok(())
    })
    .unwrap()
    .check_for(super::Protocol::Ollama, "http://localhost")
    .unwrap();
    assert_eq!(chunks, ["hello ", "world"]);
    assert!(
        read_provider_stream(
            &b"{\"done\":false}\nHTTP_STATUS=200"[..],
            super::Protocol::Ollama,
            |_| Ok(())
        )
        .unwrap()
        .check_for(super::Protocol::Ollama, "http://localhost")
        .is_err()
    );
}

#[test]
fn normalizes_provider_tool_arguments_and_reports_missing_fields() {
    use serde_json::json;
    let read = json!({"type":"object","required":["path"]});
    let object = json!({"path":"README.md"});
    let string = json!(object.to_string());
    assert_eq!(
        super::decode_tool_arguments(Some(&string), &read).unwrap(),
        object
    );
    assert_eq!(
        super::decode_tool_arguments(Some(&object), &read).unwrap(),
        object
    );
    assert_eq!(
        super::decode_tool_arguments(None, &read).unwrap_err(),
        "Missing required tool arguments: path"
    );
    assert_eq!(
        super::decode_tool_arguments(None, &json!({})).unwrap(),
        json!({})
    );
    assert!(super::decode_tool_arguments(Some(&json!("[1]")), &read).is_err());
}

#[test]
fn assembles_streamed_tool_calls_by_index() {
    let records = br#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"id":"second","function":{"name":"list_dir","arguments":"{}"}},{"index":0,"id":"first","function":{"name":"read_file","arguments":"{\"path\":"}}]}}]}
data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"README.md\"}"}}]},"finish_reason":"tool_calls"}]}
HTTP_STATUS=200"#;
    let stream = read_provider_stream(&records[..], super::Protocol::OpenAi, |_| Ok(())).unwrap();
    stream
        .check_for(super::Protocol::OpenAi, "http://localhost")
        .unwrap();
    let calls = stream.response_items;
    assert_eq!(calls[0]["id"], "first");
    assert_eq!(calls[0]["function"]["name"], "read_file");
    assert_eq!(calls[0]["function"]["arguments"], r#"{"path":"README.md"}"#);
    assert_eq!(calls[1]["id"], "second");
}

#[test]
fn explains_generic_ollama_rejections_without_url_credentials() {
    let stream = read_provider_stream(
        &b"{\"error\":\"bad prompt\"}\nHTTP_STATUS=400"[..],
        super::Protocol::Ollama,
        |_| Ok(()),
    )
    .unwrap();
    let error = stream
        .check_for(
            super::Protocol::Ollama,
            "http://user:secret@localhost:1234/api/chat",
        )
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "localhost:1234 rejected the request (400): bad prompt"
    );
}

#[test]
fn decodes_response_and_preserves_provider_errors() {
    let value = parse_response(b"{\"models\":[]}\nHTTP_STATUS=200").unwrap();
    assert_eq!(value["models"], serde_json::json!([]));
    let error = parse_response(b"{\"error\":\"model not found\"}\nHTTP_STATUS=404").unwrap_err();
    assert_eq!(error.to_string(), "Ollama HTTP 404: model not found");
    assert!(parse_response(b"bad json\nHTTP_STATUS=200").is_err());
}

#[cfg(unix)]
#[test]
fn curl_connect_failure_is_reported_before_http_validation() {
    use std::process::{Command, Stdio};
    for input in [None, Some(String::new())] {
        let mut command = Command::new("sh");
        command
            .args(["-c", "exit 7"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let error = super::http::buffered(command, input, None).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionAborted);
        assert!(error.to_string().contains("curl 7"));
        assert!(error.to_string().contains("host and port"));
    }
}
