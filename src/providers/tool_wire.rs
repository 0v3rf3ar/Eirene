//! Translate provider-specific tool messages at the two boundaries. The
//! executor sees named JSON objects and always returns results in call order.
use super::{
    Cancellation, Protocol, ResponseTools, ToolResult, Usage, decode_tool_arguments,
    stream::StreamEnd, tool_image,
};
use crate::agent_loop::ActiveHistory;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io;

#[derive(Clone, Copy)]
pub(super) struct Wire {
    pub(super) protocol: Protocol,
    pub(super) responses: bool,
}

pub(super) struct Call {
    name: String,
    id: Option<String>,
    arguments: Result<Value, String>,
}

impl Call {
    fn inspection(&self) -> bool {
        self.arguments.is_ok() && matches!(self.name.as_str(), "read" | "glob" | "grep")
    }
}

#[derive(Default)]
pub(super) struct Exchange {
    pub(super) results: Vec<Value>,
    images: Vec<Value>,
}

// Restrict native strict mode to schemas whose meaning is unchanged by
// closing the object. Optional properties and arbitrary MCP schemas stay
// optional and are checked locally against their actual contract.
fn strict_compatible(schema: &Value) -> bool {
    let Some(properties) = schema["properties"].as_object() else {
        return false;
    };
    let Some(required) = schema["required"].as_array() else {
        return false;
    };
    schema["type"] == "object"
        && properties.len() == required.len()
        && properties.iter().all(|(name, property)| {
            required.iter().any(|key| key == name)
                && matches!(
                    property["type"].as_str(),
                    Some("string" | "number" | "integer" | "boolean")
                )
                && property.as_object().is_some_and(|fields| {
                    fields
                        .keys()
                        .all(|key| matches!(key.as_str(), "type" | "description" | "enum"))
                })
        })
        && schema.as_object().is_some_and(|fields| {
            fields.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "type" | "properties" | "required" | "additionalProperties"
                )
            })
        })
        && !schema["additionalProperties"].is_object()
        && schema["additionalProperties"] != true
}

impl Wire {
    pub(super) fn history_key(self) -> &'static str {
        if self.responses {
            "input"
        } else if self.protocol == Protocol::Gemini {
            "contents"
        } else {
            "messages"
        }
    }

    fn declaration(self, spec: &Value, native_strict: bool) -> Value {
        let mut parameters = spec["parameters"].clone();
        let strict = native_strict
            && strict_compatible(&parameters)
            && !spec["name"].as_str().is_some_and(|s| s.starts_with("mcp_"));
        if strict {
            parameters["additionalProperties"] = json!(false);
        }
        let name = &spec["name"];
        let description = &spec["description"];
        if self.responses {
            json!({"type":"function","name":name,"description":description,
                "parameters":parameters,"strict":strict})
        } else if self.protocol.uses_anthropic() {
            json!({"name":name,"description":description,"input_schema":parameters})
        } else if self.protocol == Protocol::Gemini {
            json!({"name":name,"description":description,"parametersJsonSchema":parameters})
        } else {
            let mut function = spec.clone();
            if strict {
                function["strict"] = json!(true);
                function["parameters"] = parameters;
            }
            json!({"type":"function","function":function})
        }
    }

    pub(super) fn declare(self, body: &mut Value, specs: &[Value], native_strict: bool) {
        let mut specs: Vec<_> = specs.iter().collect();
        // Sort by the public name before converting into any wire dialect.
        specs.sort_by_key(|spec| spec["name"].as_str().unwrap_or_default());
        let declarations = specs
            .into_iter()
            .map(|spec| self.declaration(spec, native_strict))
            .collect::<Vec<_>>();
        if matches!(self.protocol, Protocol::HuggingFace | Protocol::OpenRouter) {
            body["tool_choice"] = json!("auto");
        }
        body["tools"] = if self.protocol == Protocol::Gemini {
            json!([{"functionDeclarations":declarations}])
        } else {
            Value::Array(declarations)
        };
    }

    /// Reject ambiguous batches before executing any side effects. Shape
    /// errors cannot be echoed back as malformed signed blocks. An individual
    /// argument error can be paired with its original call and repaired.
    pub(super) fn calls(
        self,
        stream: &mut StreamEnd,
        specs: &[Value],
        round: u64,
    ) -> Option<Vec<Call>> {
        if stream.malformed_calls {
            return None;
        }
        let mut seen = HashSet::new();
        let mut calls = Vec::new();
        for (index, item) in stream.response_items.iter_mut().enumerate() {
            if self.protocol.uses_ollama()
                && let Some(encoded) = item["function"]["arguments"].as_str()
            {
                let value = serde_json::from_str::<Value>(encoded).ok()?;
                if !value.is_object() {
                    return None;
                }
                item["function"]["arguments"] = value;
            }
            let (field, id) = if self.responses {
                if item["type"] != "function_call" {
                    continue;
                }
                if item["status"] == "incomplete" {
                    return None;
                }
                (&*item, item["call_id"].as_str())
            } else if self.protocol.uses_anthropic() {
                if item["type"] != "tool_use" {
                    continue;
                }
                if !item["input"].is_object() {
                    return None;
                }
                (&*item, item["id"].as_str())
            } else if self.protocol == Protocol::Gemini {
                if !item["functionCall"].is_object() {
                    continue;
                }
                (&item["functionCall"], item["functionCall"]["id"].as_str())
            } else {
                if !item["function"].is_object() {
                    return None;
                }
                if !self.protocol.uses_ollama() && item["id"].as_str().is_none_or(str::is_empty) {
                    // Compatible gateways sometimes omit the ID. Both sides
                    // must use the same synthetic ID, unique within this turn.
                    item["id"] = json!(format!("eirene_{round}_{index}"));
                }
                (&item["function"], item["id"].as_str())
            };
            let name = field["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())?
                .to_owned();
            let id = id.filter(|s| !s.is_empty()).map(str::to_owned);
            if id.as_ref().is_some_and(|id| !seen.insert(id.clone()))
                || (id.is_none() && (self.responses || self.protocol.uses_anthropic()))
            {
                return None;
            }
            let raw = ["arguments", "input", "args"]
                .iter()
                .find_map(|key| field.get(key));
            let arguments = specs
                .iter()
                .find(|spec| spec["name"] == name)
                .ok_or_else(|| "Tool unavailable. Choose a tool from the current catalog.".into())
                .and_then(|spec| decode_tool_arguments(raw, &spec["parameters"]));
            calls.push(Call {
                name,
                id,
                arguments,
            });
        }
        Some(calls)
    }

    pub(super) fn dispatch(
        self,
        calls: &[Call],
        tools: &ResponseTools<'_>,
        cancellation: Option<&Cancellation>,
        active: &mut ActiveHistory,
        usage: &mut Usage,
        vision: Option<bool>,
    ) -> io::Result<Exchange> {
        let mut exchange = Exchange::default();
        let mut pending = calls;
        while let Some(call) = pending.first() {
            if let Some(cancel) = cancellation {
                cancel.check()?;
            }
            let deferred = cancellation.is_some_and(Cancellation::has_steering);
            let outputs = if deferred {
                vec![ToolResult::invalid(
                    "User correction pending. Action deferred.",
                )]
            } else if let Err(error) = &call.arguments {
                usage.invalid_tool_calls = usage.invalid_tool_calls.saturating_add(1);
                vec![ToolResult::invalid(error)]
            } else if let Some(batch) = tools.batch
                && call.inspection()
                && pending.get(1).is_some_and(Call::inspection)
            {
                let group = pending
                    .iter()
                    .take_while(|call| call.inspection())
                    .map(|call| (call.name.clone(), call.arguments.as_ref().unwrap().clone()))
                    .collect::<Vec<_>>();
                let outputs = batch(&group)?;
                if outputs.len() != group.len() {
                    return Err(io::Error::other(
                        "Tool batch returned the wrong number of results",
                    ));
                }
                outputs
            } else {
                vec![(tools.call)(&call.name, call.arguments.as_ref().unwrap())?]
            };
            let (handled, rest) = pending.split_at(outputs.len());
            pending = rest;
            for (call, mut output) in handled.iter().zip(outputs) {
                if !deferred && let Ok(arguments) = &call.arguments {
                    usage.tool_calls = usage.tool_calls.saturating_add(1);
                    if output.image.is_some() && vision == Some(false) {
                        output = ToolResult::invalid(
                            "The current model cannot inspect images. Use a text-based check or report that visual verification is unavailable.",
                        );
                    }
                    active.record(&call.name, arguments, &mut output);
                }
                if !self.protocol.uses_anthropic()
                    && let Some(image) = output.image.take()
                {
                    exchange
                        .images
                        .push(tool_image(self.protocol, self.responses, &image));
                }
                exchange.results.push(self.encode_result(call, output));
            }
        }
        Ok(exchange)
    }

    fn encode_result(self, call: &Call, result: ToolResult) -> Value {
        let name = &call.name;
        let id = call.id.as_deref();
        let mut output = result.output;
        if result.error
            && !self.protocol.uses_anthropic()
            && self.protocol != Protocol::Gemini
            && !output.starts_with("Error:")
        {
            output.insert_str(0, "Error: ");
        }
        if self.responses {
            json!({"type":"function_call_output","call_id":id,"output":output})
        } else if self.protocol.uses_anthropic() {
            let content = if let Some(image) = result.image {
                // Associate the image with the right call even when several
                // results appear in a single Anthropic user message.
                json!([{"type":"text","text":output},{"type":"image","source":{
                    "type":"base64","media_type":image["mime_type"],"data":image["data"]
                }}])
            } else {
                Value::String(output)
            };
            json!({"type":"tool_result","tool_use_id":id,"content":content,"is_error":result.error})
        } else if self.protocol == Protocol::Gemini {
            let mut reply = json!({"name":name,"response":{"output":output}});
            if result.error {
                reply["response"]["is_error"] = json!(true);
            }
            if let Some(id) = id {
                reply["id"] = json!(id);
            }
            json!({"functionResponse":reply})
        } else if self.protocol.uses_ollama() {
            // Older native /api/chat implementations only return tool_name.
            let mut row = json!({"role":"tool","tool_name":name,"content":output});
            if let Some(id) = id {
                row["tool_call_id"] = json!(id);
            }
            row
        } else {
            json!({"role":"tool","tool_call_id":id,"content":output})
        }
    }

    fn assistant(self, stream: StreamEnd, with_calls: bool) -> Value {
        let mut message = json!({"role":"assistant","content":stream.text});
        if with_calls {
            message["tool_calls"] = Value::Array(stream.response_items);
        }
        if self.protocol.uses_ollama() {
            if !stream.reasoning.is_empty() {
                message["thinking"] = json!(stream.reasoning);
            }
            return message;
        }
        if self.protocol == Protocol::DeepSeek
            || (self.protocol == Protocol::Kimi && !stream.reasoning_details.is_empty())
        {
            message["reasoning_content"] = json!(stream.reasoning);
        } else if !stream.reasoning.is_empty()
            && matches!(
                self.protocol,
                Protocol::MiniMax
                    | Protocol::Alibaba
                    | Protocol::Zai
                    | Protocol::ZaiCoding
                    | Protocol::Kimi
                    | Protocol::HuggingFace
                    | Protocol::OpenRouter
                    | Protocol::CustomOpenAi
                    | Protocol::OmniRoute
            )
        {
            message[stream.reasoning_field.unwrap_or("reasoning_content")] =
                json!(stream.reasoning);
        }
        if !stream.reasoning_details.is_empty()
            && matches!(
                self.protocol,
                Protocol::MiniMax
                    | Protocol::OpenRouter
                    | Protocol::Kimi
                    | Protocol::CustomOpenAi
                    | Protocol::OmniRoute
                    | Protocol::HuggingFace
            )
        {
            let mut details = stream.reasoning_details;
            for detail in &mut details {
                if matches!(detail["type"].as_str(), Some("summary" | "encrypted"))
                    && let Some(map) = detail.as_object_mut()
                {
                    map.remove("index");
                }
            }
            message["reasoning_details"] = Value::Array(details);
        }
        message
    }

    /// Keep each assistant block and its results adjacent. Continuations for
    /// incomplete exchanges must not carry a dangling call or partial signature.
    pub(super) fn append(
        self,
        body: &mut Value,
        stream: StreamEnd,
        exchange: Exchange,
        continuation: Option<String>,
        interrupted: bool,
    ) {
        let rows = body[self.history_key()]
            .as_array_mut()
            .expect("provider history");
        let has_calls = !exchange.results.is_empty();
        let has_parts = !interrupted && !stream.response_items.is_empty();
        let has_text = !stream.text.trim().is_empty();
        if self.responses {
            if has_parts {
                rows.extend(stream.response_items);
            } else if has_text {
                rows.push(json!({"role":"assistant","content":stream.text}));
            }
            rows.extend(exchange.results);
            rows.extend(exchange.images);
        } else if self.protocol == Protocol::Gemini {
            if has_parts {
                rows.push(json!({"role":"model","parts":stream.response_items}));
            } else if has_text {
                rows.push(json!({"role":"model","parts":[{"text":stream.text}]}));
            }
            if has_calls {
                let mut parts = exchange.results;
                parts.extend(exchange.images);
                rows.push(json!({"role":"user","parts":parts}));
            }
        } else if self.protocol.uses_anthropic() {
            if has_parts {
                rows.push(json!({"role":"assistant","content":stream.response_items}));
            } else if has_text {
                rows.push(json!({"role":"assistant","content":stream.text}));
            }
            if has_calls {
                rows.push(json!({"role":"user","content":exchange.results}));
            }
        } else if has_calls || has_text {
            rows.push(self.assistant(stream, has_calls));
            rows.extend(exchange.results);
            rows.extend(exchange.images);
        }
        if let Some(text) = continuation {
            rows.push(if self.protocol == Protocol::Gemini {
                json!({"role":"user","parts":[{"text":text}]})
            } else {
                json!({"role":"user","content":text})
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(text: &str) -> ToolResult {
        ToolResult {
            output: text.to_owned(),
            error: false,
            image: None,
        }
    }
    fn named(name: &str) -> Call {
        Call {
            name: name.to_owned(),
            id: Some(name.to_owned()),
            arguments: Ok(json!({})),
        }
    }

    #[test]
    fn undeclared_tools_and_local_aliases_never_reach_the_executor() {
        let wire = Wire {
            protocol: Protocol::CustomOpenAi,
            responses: false,
        };
        let specs = [json!({"name":"read","parameters":{"type":"object"}})];
        let names = [
            "read_file",
            "grep",
            "glob",
            "shell",
            "ask_user",
            "write",
            "read ",
        ];
        let mut stream = StreamEnd {
            response_items: names.iter().enumerate().map(|(i,name)| {
                json!({"id":i.to_string(),"function":{"name":name,"arguments":"{}"}})
            }).collect(),
            ..Default::default()
        };
        let calls = wire.calls(&mut stream, &specs, 0).unwrap();
        let tools = ResponseTools {
            specs: &specs,
            call: &|_, _| panic!("should reject unavailable tools"),
            batch: Some(&|_| panic!("undeclared reads should not be batched")),
            background: &|_| Ok(None),
        };
        let mut usage = Usage::default();
        let mut active = ActiveHistory::new(&json!({"messages":[]}), "messages");
        let exchange = wire
            .dispatch(&calls, &tools, None, &mut active, &mut usage, None)
            .unwrap();
        assert_eq!(usage.invalid_tool_calls, names.len() as u64);
        assert_eq!(usage.tool_calls, 0);
        assert_eq!(exchange.results.len(), names.len());
        for (i, result) in exchange.results.iter().enumerate() {
            assert_eq!(result["tool_call_id"], i.to_string());
            assert!(
                result["content"]
                    .as_str()
                    .unwrap()
                    .starts_with("Error: Tool unavailable")
            );
        }
    }

    #[test]
    fn mixed_batches_are_ordered_and_writes_are_barriers() {
        let order = std::cell::RefCell::new(Vec::new());
        let wire = Wire {
            protocol: Protocol::OpenAi,
            responses: false,
        };
        let tools = ResponseTools {
            specs: &[],
            call: &|name, _| {
                order.borrow_mut().push(name.to_owned());
                Ok(reply(name))
            },
            batch: Some(&|group| {
                order.borrow_mut().push(
                    group
                        .iter()
                        .map(|(name, _)| name.as_str())
                        .collect::<Vec<_>>()
                        .join("+"),
                );
                Ok(group.iter().map(|(name, _)| reply(name)).collect())
            }),
            background: &|_| Ok(None),
        };
        let mut usage = Usage::default();
        let mut active = ActiveHistory::new(&json!({"messages":[]}), "messages");
        let names = ["read", "grep", "write", "read", "glob", "edit", "read"];
        let exchange = wire
            .dispatch(
                &names.map(named),
                &tools,
                None,
                &mut active,
                &mut usage,
                None,
            )
            .unwrap();
        assert_eq!(
            *order.borrow(),
            ["read+grep", "write", "read+glob", "edit", "read"]
        );
        assert_eq!(
            exchange
                .results
                .iter()
                .map(|row| row["content"].as_str().unwrap())
                .collect::<Vec<_>>(),
            names
        );
        assert_eq!(usage.tool_calls, 7);
    }

    #[test]
    fn anthropic_batches_keep_images_inside_the_matching_tool_result() {
        let wire = Wire {
            protocol: Protocol::Anthropic,
            responses: false,
        };
        let mut picture = reply("checked");
        picture.image = Some(json!({"mime_type":"image/png","data":"aGVsbG8="}));
        let results = vec![
            wire.encode_result(&named("read_image"), picture),
            wire.encode_result(&named("read"), reply("file")),
        ];
        let mut body = json!({"messages":[]});
        wire.append(
            &mut body,
            StreamEnd {
                response_items: vec![
                    json!({"type":"tool_use","id":"read_image","name":"read_image","input":{}}),
                    json!({"type":"tool_use","id":"read","name":"read","input":{}}),
                ],
                ..Default::default()
            },
            Exchange {
                results,
                ..Default::default()
            },
            None,
            false,
        );
        let rows = body["messages"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["content"][0]["tool_use_id"], "read_image");
        assert_eq!(
            rows[1]["content"][0]["content"][1]["source"]["data"],
            "aGVsbG8="
        );
        assert_eq!(rows[1]["content"][1]["tool_use_id"], "read");
        assert_eq!(rows[1]["content"][1]["content"], "file");
    }

    #[cfg(unix)]
    #[test]
    fn steering_defers_remaining_actions_without_breaking_pairing() {
        let cancel = Cancellation::default();
        let wire = Wire {
            protocol: Protocol::OpenAi,
            responses: false,
        };
        let tools = ResponseTools {
            specs: &[],
            call: &|name, _| {
                assert_eq!(name, "read");
                cancel.steer("Stop writing".into());
                Ok(reply("ok"))
            },
            batch: Some(&|_| panic!("steering should defer the batch")),
            background: &|_| Ok(None),
        };
        let mut usage = Usage::default();
        let mut active = ActiveHistory::new(&json!({"messages":[]}), "messages");
        let exchange = wire
            .dispatch(
                &["read", "write", "glob", "grep"].map(named),
                &tools,
                Some(&cancel),
                &mut active,
                &mut usage,
                None,
            )
            .unwrap();
        assert_eq!(exchange.results.len(), 4);
        for (row, name) in exchange.results[1..].iter().zip(["write", "glob", "grep"]) {
            assert_eq!(row["tool_call_id"], name);
            assert!(row["content"].as_str().unwrap().contains("deferred"));
        }
        assert_eq!(usage.tool_calls, 1);
        assert_eq!(usage.invalid_tool_calls, 0);
    }

    #[test]
    fn generated_ids_are_echoed_and_unique_across_rounds() {
        let wire = Wire {
            protocol: Protocol::CustomOpenAi,
            responses: false,
        };
        let mut stream = StreamEnd {
            response_items: vec![json!({"function":{"name":"read","arguments":"{}"}})],
            ..Default::default()
        };
        let calls = wire
            .calls(&mut stream, &[json!({"name":"read"})], 5)
            .unwrap();
        let result = wire.encode_result(&calls[0], reply("text"));
        assert_eq!(result["tool_call_id"], stream.response_items[0]["id"]);
        assert_eq!(result["tool_call_id"], "eirene_5_0");
        stream.response_items.push(stream.response_items[0].clone());
        assert!(wire.calls(&mut stream, &[], 5).is_none());
    }

    #[test]
    fn provider_schemas_are_sorted_without_changing_optional_arguments() {
        let specs = [
            json!({"name":"write","parameters":{"type":"object","properties":{"content":{"type":"string"}},"required":["content"]}}),
            json!({"name":"read","parameters":{"type":"object","properties":{"limit":{"type":"integer"},"path":{"type":"string"}},"required":["path"]}}),
        ];
        for protocol in Protocol::SUPPORTED {
            let wire = Wire {
                protocol,
                responses: matches!(protocol, Protocol::Xai | Protocol::ChatGptPlan),
            };
            let mut first = json!({});
            let mut second = json!({});
            wire.declare(&mut first, &specs, protocol == Protocol::ChatGptPlan);
            wire.declare(
                &mut second,
                &[specs[1].clone(), specs[0].clone()],
                protocol == Protocol::ChatGptPlan,
            );
            assert_eq!(first, second, "{}", protocol.key());
            if protocol == Protocol::ChatGptPlan {
                assert_eq!(first["tools"][0]["strict"], false);
                assert_eq!(first["tools"][1]["strict"], true);
                assert_eq!(
                    first["tools"][1]["parameters"]["additionalProperties"],
                    false
                );
            }
        }
    }

    #[test]
    fn private_fields_are_preserved_on_the_matching_protocol() {
        let wire = Wire {
            protocol: Protocol::Kimi,
            responses: false,
        };
        let message = wire.assistant(
            StreamEnd {
                reasoning: "hidden".into(),
                reasoning_details: vec![
                    json!({"type":"encrypted","index":0,"encrypted":"signature"}),
                ],
                ..Default::default()
            },
            true,
        );
        assert_eq!(message["reasoning_content"], "hidden");
        assert!(message["reasoning_details"][0].get("index").is_none());
        let wire = Wire {
            protocol: Protocol::Ollama,
            responses: false,
        };
        let message = wire.assistant(
            StreamEnd {
                reasoning: "hidden".into(),
                ..Default::default()
            },
            true,
        );
        assert_eq!(message["thinking"], "hidden");
        assert_eq!(message["content"], "");
    }
}
