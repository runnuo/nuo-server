use super::*;
use serde_json::json;

fn descriptor() -> Value {
    json!({
        "name":"sealed_math", "description":"Multiply two integers.",
        "parameters_schema":{
            "type":"object", "properties":{"a":{"type":"integer"},"b":{"type":"integer"}},
            "required":["a","b"], "additionalProperties":false
        },
        "risk_profile":"read_only","effect_class":"none","exposure":"direct"
    })
}

fn initialize(tool: Value) -> Result<Frame, String> {
    let reply = json!({"kind":"response","id":0,"status":"ok","result":{
        "op":"initialize","protocol_version":TOOL_HOST_PROTOCOL_VERSION,"tools":[tool]
    }});
    decode(&reply.to_string())
}

#[test]
fn isolated_descriptors_cannot_register_host_capabilities() {
    initialize(descriptor()).unwrap();
    for (key, value) in [
        ("name", json!("read")),
        ("name", json!("bash")),
        ("name", json!("mcp__other")),
        ("variant", json!("default")),
        ("aliases", json!(["read"])),
        ("scope_rule", json!({"kind":"command_arg","key":"a"})),
        ("risk_profile", json!("arbitrary_execution")),
        ("effect_class", json!("file_bytes")),
        ("scopes", json!(["execution"])),
        ("capability_tags", json!(["retrieval.local.v1"])),
        ("exposure", json!("hidden")),
        ("requires_user", json!(true)),
        ("path_bound", json!(true)),
        ("supports_preview", json!(true)),
        ("spawns_subagent", json!(true)),
        ("affects_control_flow", json!(true)),
        ("speculative_safe", json!(true)),
        ("requires_vision", json!(true)),
        ("availability", json!({"config_ready":{"group":"api"}})),
        ("description", json!("unsafe\x1b[m")),
        ("future_field", json!(true)),
        ("timeout_ms", json!(600000)),
        ("presentation", json!({})),
    ] {
        let mut tool = descriptor();
        tool[key] = value;
        assert_eq!(initialize(tool).unwrap_err(), INVALID, "{key}");
    }
    let two = json!({"kind":"response","id":0,"status":"ok","result":{
        "op":"initialize","protocol_version":2,"tools":[descriptor(),descriptor()]
    }});
    assert!(decode(&two.to_string()).is_err());
}

#[test]
fn isolated_schemas_are_closed_and_bounded() {
    let schema = descriptor()["parameters_schema"].clone();
    assert!(flat_schema(&schema));
    for (key, value) in [
        ("type", json!("array")),
        ("additionalProperties", json!(true)),
        ("$ref", json!("file:///private")),
        ("required", json!(["unknown"])),
        (
            "properties",
            json!({"a":{"type":"string","description":"extra text"},"b":{"type":"number"}}),
        ),
        (
            "properties",
            json!({"a":{"type":"object"},"b":{"type":"integer"}}),
        ),
    ] {
        let mut changed = schema.clone();
        changed[key] = value;
        assert!(!flat_schema(&changed), "{key}");
    }
    let mut too_many = schema;
    for n in 0..15 {
        too_many["properties"][format!("key{n}")] = json!({"type":"string"});
    }
    assert!(!flat_schema(&too_many));
}

#[test]
fn isolated_calls_share_only_validated_arguments() {
    let tool: ToolDescriptor = serde_json::from_value(descriptor()).unwrap();
    let args = json!({"a":6,"b":7});
    let frame = execute_request(&tool, &args).unwrap();
    assert_eq!(
        serde_json::to_value(frame).unwrap(),
        json!({
            "kind":"request","id":1,"method":{
                "op":"execute","tool":"sealed_math","call_id":"isolated",
                "arguments":args,"input":"Sealed",
                "context":{"workspace_roots":[],"confined":true,"has_vfs_host":false}
            }
        })
    );
    for invalid in [
        json!({"a":"private","b":1}),
        json!({"a":1}),
        json!({"a":1,"b":2,"extra":"secret"}),
    ] {
        assert_eq!(
            execute_request(&tool, &invalid).unwrap_err(),
            "invalid isolated tool arguments"
        );
    }
}

#[test]
fn isolated_replies_refuse_callbacks_streams_and_forged_outputs() {
    let reply = |out: Value| json!({"kind":"response","id":1,"status":"ok","result":{"op":"execute","output":out}});
    let ok = reply(json!({"Text":"42"}));
    decode(&ok.to_string()).unwrap();
    for bad in [
        json!({"kind":"request","id":7,"method":{"op":"resolve_virtual","path":"@vfs/item","call_id":"isolated"}}),
        json!({"kind":"request","id":7,"method":{"op":"request_input","command":"cmd","prompt":"pw","secret":true,"call_id":"isolated"}}),
        json!({"kind":"notification","method":{"op":"stream","call_id":"isolated","stream":{"Text":"injected"}}}),
        json!({"kind":"response","id":1,"status":"err","error":{"code":"denied","message":"private"}}),
        reply(json!({"PermissionDenied":{"tool":"read"}})),
        reply(json!({"Text":"\x1b[31m"})),
        reply(json!({"Text":"x".repeat(TEXT_LIMIT+1)})),
        reply(json!({"Text":"ok","Shell":{}})),
    ] {
        assert_eq!(decode(&bad.to_string()).unwrap_err(), INVALID);
    }
    for (key, value) in [("id", json!(0)), ("unknown", json!("private"))] {
        let mut bad = ok.clone();
        bad[key] = value;
        assert_eq!(decode(&bad.to_string()).unwrap_err(), INVALID);
    }
    assert!(decode(&format!("{ok}{}", " ".repeat(FRAME_LIMIT))).is_err());
}
