use serde_json::{Value, json};
use url::Url;
use wormation_plugin_sdk::guest_v3::{self as api, *};

const KIND: &str = "airtable.records";
const BASE: &str = "https://api.airtable.com";
const LIMIT: u32 = 10 * 1024 * 1024;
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
                {"name":"body","label":"JSON payload","type":"code","expression":true,"default":"{}","showIf":{"operation":["create"]}}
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
        let batch = ctx
            .batch
            .ok_or_else(|| NodeError::Config("Expected a batch window".into()))?;
        let config: Value = serde_json::from_str(&ctx.config)
            .map_err(|_| NodeError::Config("Invalid configuration".into()))?;
        let method = validate(&config).map_err(NodeError::Config)?;
        let mut rows = Vec::new();
        for port in ctx.inputs.iter().filter(|p| p.port == "main") {
            let items: Vec<serde::de::IgnoredAny> = serde_json::from_str(&port.items)
                .map_err(|_| NodeError::Config("Invalid input".into()))?;
            for index in 0..items.len() {
                let source = Source {
                    port: "main".into(),
                    index: batch.offset + index as u32,
                };
                let result = request(method, &config, |field| {
                    serde_json::from_str(&host::render(field, &source)?)
                        .map_err(|_| format!("Invalid {field}"))
                })
                .and_then(|req| host::http_fetch(&req))
                .and_then(envelope);
                match result {
                    Ok(item) => rows.push(Outcome::Item(OutputItem {
                        port: "main".into(),
                        item,
                        origin: Some(source),
                    })),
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
        Ok(NodeResult::Output(rows))
    }
}
api::export_v3!(Airtable with_types_in api);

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

fn envelope(reply: host::HttpResponse) -> Result<String, String> {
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
    Ok(json!({"status":reply.status,"headers":headers,"body":body}).to_string())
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
    #[test]
    fn preserve_offset_and_repeated_headers() {
        let result = envelope(host::HttpResponse {
            status: 200,
            headers: vec![("x".into(), "a".into()), ("x".into(), "b".into())],
            body: br#"{"records":[{"id":"rec1"}],"offset":"next"}"#.to_vec(),
        })
        .unwrap();
        let item: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(item["headers"]["x"], "a, b");
        assert_eq!(item["body"]["records"][0]["id"], "rec1");
        assert_eq!(item["body"]["offset"], "next");
    }
}
