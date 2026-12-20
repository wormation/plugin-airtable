use serde_json::{Value, json};
use std::cell::Cell;
use url::Url;
use wormation_plugin_sdk::guest_v3::{self as api, *};

const KIND: &str = "airtable.records";
const BASE: &str = "https://api.airtable.com";
const LIMIT: u32 = 10 * 1024 * 1024;
const MAX_ITEMS: usize = 100_000;
const MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Default)]
struct Budget {
    items: usize,
    bytes: usize,
}

// Protocol 0.3 runs all windows on one fresh instance. Retain only the
// counters, never a previous window's responses or input data.
thread_local! {
    static BUDGET: Cell<Budget> = Cell::default();
}

struct Airtable;

impl api::exports::wormation::node::node::Guest for Airtable {
    fn descriptors() -> Vec<Descriptor> {
        vec![Descriptor{kind:KIND.into(),display_name:"Airtable".into(),category:"Integrations".into(),
            description:"List or create records in an Airtable table.".into(),
            icon:"table-2".into(),inputs:vec!["main".into()],outputs:vec!["main".into()],
            dynamic_outputs:false,automatic_retry:true,requires:vec![Capability::Batch,Capability::Http,Capability::Expressions],
            config_schema:json!({"requiredHttpCredential":true,"httpBodyMiB":10,"fields":[
                {"name":"operation","label":"Operation","type":"select","default":"list","options":[{"value":"list","label":"List records"},{"value":"create","label":"Create records"}],"runtimeExpression":false},
                {"name":"baseUrl","label":"API base URL","type":"string","default":BASE,"runtimeExpression":false},
                {"name":"base","label":"Base ID","type":"string","expression":true,"required":true},
                {"name":"table","label":"Table name or ID","type":"string","expression":true,"required":true},
                {"name":"query","label":"Query parameters","type":"keyValue","templateKeyValues":true,"expression":true},
                {"name":"body","label":"JSON payload","type":"code","expression":true,"default":"{}","showIf":{"operation":["create"]}},
                {"name":"useRawData","label":"Raw data (full response)","type":"boolean","widget":"checkbox","default":false,"runtimeExpression":false}
            ]}).to_string()}]
    }
    fn output_ports(_: String, _: String) -> Vec<String> {
        vec!["main".into()]
    }
    fn execute(kind: String, ctx: Context) -> Result<NodeResult, NodeError> {
        if kind != KIND || ctx.resumed {
            return Err(NodeError::Config(
                "Expected a fresh Airtable invocation".into(),
            ));
        }
        window(
            ctx,
            |field, source| {
                serde_json::from_str(&host::render(field, source)?)
                    .map_err(|_| format!("Invalid {field}"))
            },
            host::http_fetch,
        )
        .map(NodeResult::Output)
    }
}
api::export_v3!(Airtable with_types_in api);

fn window(
    ctx: Context,
    render: impl Fn(&str, &Source) -> Result<Value, String>,
    mut fetch: impl FnMut(&host::HttpRequest) -> Result<host::HttpResponse, String>,
) -> Result<Vec<Outcome>, NodeError> {
    let batch = ctx
        .batch
        .ok_or_else(|| NodeError::Config("Expected a batch window".into()))?;
    let config: Value = serde_json::from_str(&ctx.config)
        .map_err(|_| NodeError::Config("Invalid configuration".into()))?;
    let method = validate(&config).map_err(NodeError::Config)?;
    let raw = match config.get("useRawData") {
        None => false,
        Some(Value::Bool(raw)) => *raw,
        _ => {
            return Err(NodeError::Config(
                "Raw data (full response) must be a boolean".into(),
            ));
        }
    };
    let mut budget = if batch.offset == 0 {
        Budget::default()
    } else {
        BUDGET.get()
    };
    let mut rows = Vec::new();
    for port in ctx.inputs.iter().filter(|p| p.port == "main") {
        let items: Vec<serde::de::IgnoredAny> = serde_json::from_str(&port.items)
            .map_err(|_| NodeError::Config("Invalid input".into()))?;
        for index in 0..items.len() {
            let source = Source {
                port: "main".into(),
                index: batch.offset + index as u32,
            };
            let reply = request(method, &config, |field| render(field, &source))
                .and_then(|req| fetch(&req));
            if let Ok(reply) = &reply
                && !raw
                && (200..300).contains(&reply.status)
            {
                budget.check_array(&reply.body)?;
            }
            let result = reply.and_then(|reply| response(reply, raw));
            match result {
                Ok(body) => budget.emit(body, raw, source, &mut rows)?,
                Err(message) => {
                    rows.push(Outcome::Failure(ItemError {
                        origin: source,
                        message,
                    }));
                    if !ctx.collect_item_errors {
                        break;
                    }
                }
            }
        }
    }
    BUDGET.set(budget);
    Ok(rows)
}

fn validate(config: &Value) -> Result<&'static str, String> {
    if config["baseUrl"]
        .as_str()
        .unwrap_or(BASE)
        .trim_end_matches('/')
        != BASE
    {
        return Err("Use https://api.airtable.com for Airtable".into());
    }
    for key in ["base", "table"] {
        if config[key].as_str().is_none_or(str::is_empty) {
            return Err(format!("fill in `{key}`"));
        }
    }
    match config["operation"].as_str().unwrap_or("list") {
        "list" => Ok("GET"),
        "create" => Ok("POST"),
        _ => Err("select a supported operation".into()),
    }
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn request(
    method: &str,
    config: &Value,
    render: impl Fn(&str) -> Result<Value, String>,
) -> Result<host::HttpRequest, String> {
    let mut url = Url::parse(BASE).unwrap();
    {
        let mut path = url.path_segments_mut().unwrap();
        path.pop_if_empty().push("v0");
        for key in ["base", "table"] {
            let value = text(&render(key)?);
            if matches!(value.as_str(), "" | "." | "..") {
                return Err("API path segments cannot be empty or dot segments".into());
            }
            path.push(&value);
        }
    }
    if let Some(raw) = config["query"].as_array() {
        let rendered = render("query")?;
        let pairs = rendered
            .as_array()
            .filter(|a| a.len() == raw.len())
            .ok_or("Invalid query pairs")?;
        for (original, pair) in raw.iter().zip(pairs) {
            if original["name"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
            {
                url.query_pairs_mut()
                    .append_pair(&text(&pair["name"]), &text(&pair["value"]));
            }
        }
    }
    let mut req = host::HttpRequest {
        url: url.into(),
        method: method.into(),
        headers: vec![],
        body: None,
        timeout_ms: 30000,
        max_response_bytes: LIMIT,
    };
    if method == "POST" {
        let raw = if config["body"].is_string() {
            text(&render("body")?)
        } else {
            "{}".into()
        };
        let value: Value = if raw.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&raw).map_err(|_| "body is not valid JSON")?
        };
        req.body = Some(value.to_string().into_bytes());
        req.headers
            .push(("content-type".into(), "application/json".into()));
    }
    Ok(req)
}

fn response(reply: host::HttpResponse, raw: bool) -> Result<Value, String> {
    let body: Value = if reply.body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&reply.body).map_err(|_| "response is not valid JSON")?
    };
    if !(200..300).contains(&reply.status) {
        return Err(format!(
            "request failed with status {}: {}",
            reply.status,
            String::from_utf8_lossy(&reply.body)
                .chars()
                .take(500)
                .collect::<String>()
        ));
    }
    if !raw {
        return Ok(body);
    }
    let mut headers = std::collections::BTreeMap::<String, String>::new();
    for (name, value) in reply.headers {
        headers
            .entry(name)
            .and_modify(|previous| {
                previous.push_str(", ");
                previous.push_str(&value);
            })
            .or_insert(value);
    }
    let mut envelope = json!({"status":reply.status,"headers":headers});
    envelope["body"] = body;
    Ok(envelope)
}

impl Budget {
    fn check_array(&self, bytes: &[u8]) -> Result<(), NodeError> {
        // Even a 10 MiB reply can contain millions of elements. Count
        // potentially oversized arrays with zero-sized elements before
        // allocating a Value per entry. Malformed JSON remains an item error.
        let remaining = MAX_ITEMS - self.items;
        if bytes.len() > remaining * 2
            && bytes.trim_ascii_start().starts_with(b"[")
            && let Ok(entries) = serde_json::from_slice::<Vec<serde::de::IgnoredAny>>(bytes)
            && entries.len() > remaining
        {
            return Err(NodeError::Execution(
                "Airtable output exceeds 100,000 items".into(),
            ));
        }
        Ok(())
    }

    fn emit(
        &mut self,
        body: Value,
        raw: bool,
        source: Source,
        rows: &mut Vec<Outcome>,
    ) -> Result<(), NodeError> {
        let entries = match body {
            Value::Array(entries) => entries,
            Value::Null => vec![json!({})],
            other => vec![other],
        };
        if !raw && entries.len() > MAX_ITEMS - self.items {
            return Err(NodeError::Execution(
                "Airtable output exceeds 100,000 items".into(),
            ));
        }
        for value in entries {
            let item = if value.is_object() {
                value.to_string()
            } else {
                format!(r#"{{"value":{value}}}"#)
            };
            // Full responses retain the original host output limit. Count
            // brackets and commas for the direct mode's serialized main array.
            if !raw {
                self.bytes += item.len() + if self.items == 0 { 2 } else { 1 };
                if self.bytes > MAX_BYTES {
                    return Err(NodeError::Execution(
                        "Airtable output exceeds 16 MiB".into(),
                    ));
                }
                self.items += 1;
            }
            rows.push(Outcome::Item(OutputItem {
                port: "main".into(),
                item,
                origin: Some(source.clone()),
            }));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn identifiers_are_single_segments() {
        let config = json!({"base":"app/a","table":"My #1 %2F?"});
        let req = request(validate(&config).unwrap(), &config, |key| {
            Ok(config[key].clone())
        })
        .unwrap();
        assert_eq!(
            req.url,
            "https://api.airtable.com/v0/app%2Fa/My%20%231%20%252F%3F"
        );
        assert!(req.body.is_none());
        for id in ["", ".", ".."] {
            assert!(request("GET", &config, |_| Ok(json!(id))).is_err());
        }
    }
    #[test]
    fn preserve_query_order_and_typed_payload() {
        let config = json!({"base":"app","table":"t","body":"{{ $json.data }}","query":[{"name":"fields[]","value":"a"},{"name":"fields[]","value":"b"}]});
        let req = request("POST", &config, |key| {
            Ok(if key == "body" {
                json!({"records":[]})
            } else {
                config[key].clone()
            })
        })
        .unwrap();
        assert_eq!(
            req.url,
            "https://api.airtable.com/v0/app/t?fields%5B%5D=a&fields%5B%5D=b"
        );
        assert_eq!(req.body.unwrap(), br#"{"records":[]}"#);
    }

    fn run(
        config: Value,
        offset: u32,
        collect: bool,
        replies: &[(u16, &str)],
        expected_calls: usize,
    ) -> Result<Vec<Outcome>, NodeError> {
        let context = Context {
            run_id: "run".into(),
            node_id: "node".into(),
            resumed: false,
            config: config.to_string(),
            collect_item_errors: collect,
            batch: Some(BatchWindow { offset, total: 17 }),
            inputs: vec![PortItems {
                port: "main".into(),
                items: json!(vec![json!({}); replies.len()]).to_string(),
            }],
        };
        let mut calls = 0;
        let result = window(
            context,
            |field, source| {
                assert_eq!(source.port, "main");
                Ok(if field == "body" {
                    json!({"records":[{"fields":{"n":source.index}}]})
                } else {
                    config[field].clone()
                })
            },
            |req| {
                let (status, body) = replies[calls];
                let index = offset + calls as u32;
                calls += 1;
                assert_eq!((req.max_response_bytes, req.timeout_ms), (LIMIT, 30000));
                if config["operation"] == "create" {
                    assert_eq!(req.method, "POST");
                    assert_eq!(
                        serde_json::from_slice::<Value>(req.body.as_ref().unwrap()).unwrap(),
                        json!({"records":[{"fields":{"n":index}}]})
                    );
                } else {
                    assert_eq!(req.method, "GET");
                    assert!(req.body.is_none());
                }
                if status == 0 {
                    return Err("lost acknowledgement".into());
                }
                Ok(host::HttpResponse {
                    status,
                    body: body.as_bytes().to_vec(),
                    headers: vec![("x".into(), "a".into()), ("x".into(), "b".into())],
                })
            },
        );
        assert_eq!(calls, expected_calls);
        result
    }

    fn items(rows: &[Outcome]) -> Vec<(u32, Value)> {
        rows.iter()
            .map(|row| {
                let Outcome::Item(item) = row else {
                    panic!("{row:?}")
                };
                let origin = item.origin.as_ref().unwrap();
                assert_eq!(origin.port, "main");
                assert_eq!(item.port, "main");
                (origin.index, serde_json::from_str(&item.item).unwrap())
            })
            .collect()
    }

    #[test]
    fn static_output_setting_is_validated_before_dispatch() {
        use api::exports::wormation::node::node::Guest;
        let schema: Value =
            serde_json::from_str(&Airtable::descriptors()[0].config_schema).unwrap();
        assert_eq!(
            schema["fields"].as_array().unwrap().last().unwrap(),
            &json!({
                "name":"useRawData","label":"Raw data (full response)","type":"boolean",
                "widget":"checkbox","default":false,"runtimeExpression":false
            })
        );
        for flag in [json!("false"), json!(null), json!(1), json!([]), json!({})] {
            let cfg = json!({"operation":"create","base":"app","table":"t","useRawData":flag});
            assert!(matches!(
                run(cfg, 0, true, &[(200, "{}")], 0),
                Err(NodeError::Config(_))
            ));
        }
    }

    #[test]
    fn direct_and_full_responses_match_the_contract() {
        for (text, expected) in [
            (
                r#"{"records":[{"id":"rec1"}],"offset":"next"}"#,
                json!([{"records":[{"id":"rec1"}],"offset":"next"}]),
            ),
            (r#"{"records":[]}"#, json!([{"records":[]}])),
            (
                r#"{"id":7,"body":"note","headers":[],"status":"open"}"#,
                json!([{"id":7,"body":"note","headers":[],"status":"open"}]),
            ),
            (
                r#"{"items":[1,2],"next":"p"}"#,
                json!([{"items":[1,2],"next":"p"}]),
            ),
            (
                r#"[{"id":1},2,null,[3],2]"#,
                json!([{"id":1},{"value":2},{"value":null},{"value":[3]},{"value":2}]),
            ),
            ("[]", json!([])),
            ("null", json!([{}])),
            ("", json!([{}])),
            ("false", json!([{"value":false}])),
            (r#""ok""#, json!([{"value":"ok"}])),
            (r#""""#, json!([{"value":""}])),
        ] {
            let status = if text.is_empty() { 204 } else { 200 };
            let mut cfg = json!({"base":"app","table":"t"});
            for flag in [None, Some(false), Some(true)] {
                if let Some(flag) = flag {
                    cfg["useRawData"] = json!(flag);
                }
                let rows = run(cfg.clone(), 0, false, &[(status, text)], 1).unwrap();
                let expected = if flag == Some(true) {
                    let body: Value = serde_json::from_str(text).unwrap_or(Value::Null);
                    json!([{"body":body,"status":status,"headers":{"x":"a, b"}}])
                } else {
                    expected.clone()
                };
                assert_eq!(
                    items(&rows),
                    expected
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| (0, v.clone()))
                        .collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn different_result_counts_keep_global_origins() {
        let cfg = json!({"base":"app","table":"t"});
        let mut replies = [(200, "[]"); 15];
        replies[1].1 = "[1,2]";
        replies[14].1 = "[3]";
        assert_eq!(
            items(&run(cfg.clone(), 0, false, &replies, 15).unwrap()),
            [
                (1, json!({"value":1})),
                (1, json!({"value":2})),
                (14, json!({"value":3}))
            ]
        );
        assert_eq!(
            items(&run(cfg, 15, false, &[(200, "[4,4]"), (200, "[]")], 2).unwrap()),
            [(15, json!({"value":4})), (15, json!({"value":4}))]
        );
    }

    #[test]
    fn creates_stop_or_collect_without_resubmitting() {
        let reply = r#"{"records":[{"id":"a"},{"id":"b"}]}"#;
        for raw in [false, true] {
            let cfg = json!({"operation":"create","body":"{{ $json.data }}","base":"app","table":"t","useRawData":raw});
            let replies = [
                (200, reply),
                (422, r#"{"error":"bad"}"#),
                (0, ""),
                (200, "["),
                (200, reply),
            ];
            let stopped = run(cfg.clone(), 0, false, &replies, 2).unwrap();
            assert_eq!(stopped.len(), 2);
            let collected = run(cfg.clone(), 0, true, &replies, 5).unwrap();
            assert_eq!(collected.len(), 5);
            let page: Value = serde_json::from_str(reply).unwrap();
            let expected = if raw {
                json!({"body":page,"status":200,"headers":{"x":"a, b"}})
            } else {
                page
            };
            assert_eq!(items(&collected[..1]), [(0, expected.clone())]);
            assert_eq!(items(&collected[4..]), [(4, expected)]);
            for (row, index, error) in [
                (&stopped[1], 1, "422"),
                (&collected[1], 1, "422"),
                (&collected[2], 2, "lost acknowledgement"),
                (&collected[3], 3, "not valid JSON"),
                (
                    &run(cfg, 15, true, &[(422, "{}")], 1).unwrap()[0],
                    15,
                    "422",
                ),
            ] {
                let Outcome::Failure(failure) = row else {
                    panic!("{row:?}")
                };
                assert_eq!(
                    (&*failure.origin.port, failure.origin.index),
                    ("main", index)
                );
                assert!(failure.message.contains(error));
            }
        }
    }

    #[test]
    fn item_limit_spans_windows_and_resets_at_offset_zero() {
        let cfg = json!({"base":"app","table":"t"});
        let huge = format!("[{}0]", "0,".repeat(MAX_ITEMS));
        assert!(
            matches!(run(cfg.clone(),0,true,&[(200,&huge)],1), Err(NodeError::Execution(e)) if e.contains("100,000"))
        );
        let exact = format!("[{}0]", "0,".repeat(MAX_ITEMS - 1));
        let mut first = [(200, "[]"); 15];
        first[14].1 = &exact;
        assert_eq!(
            run(cfg.clone(), 0, false, &first, 15).unwrap().len(),
            MAX_ITEMS
        );
        assert!(
            matches!(run(cfg.clone(),15,true,&[(200,"[0]"),(200,"[]")],1), Err(NodeError::Execution(e)) if e.contains("100,000"))
        );
        assert_eq!(run(cfg, 0, false, &[(200, "[0]")], 1).unwrap().len(), 1);
    }

    #[test]
    fn serialized_bytes_include_array_delimiters_and_commas_across_windows() {
        let cfg = json!({"base":"app","table":"t"});
        let half = format!(r#"{{"x":"{}"}}"#, "x".repeat(MAX_BYTES / 2 - 8));
        let mut first = [(200, "[]"); 15];
        first[0].1 = &half;
        let last = format!(r#"{{"x":"{}"}}"#, "x".repeat(MAX_BYTES / 2 - 8 - 3));
        for extra in ["", "x"] {
            run(cfg.clone(), 0, false, &first, 15).unwrap();
            let tail = last.replacen("xx", &format!("xx{extra}"), 1);
            let result = run(cfg.clone(), 15, true, &[(200, &tail)], 1);
            if extra.is_empty() {
                assert_eq!(result.unwrap().len(), 1);
            } else {
                assert!(matches!(result,Err(NodeError::Execution(e)) if e.contains("16 MiB")));
            }
        }
    }
}
