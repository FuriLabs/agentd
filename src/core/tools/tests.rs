use super::Tool;
use serde_json::{Value, json};

fn accepts(tool: Tool, args: Value) -> bool {
    tool.parse_arguments(args.as_object().unwrap()).is_some()
}

#[test]
fn search_value_errors_can_be_corrected_on_the_next_step() {
    for limit in [json!(-1), json!(0), json!(200), json!(u64::MAX)] {
        assert!(accepts(
            Tool::Glob,
            json!({"path":"../","pattern":"/src/*.rs","limit":limit})
        ));
    }
    for pattern in ["", ".*", "-n", "  ", "a\nb"] {
        assert!(accepts(
            Tool::Grep,
            json!({"path":".","pattern":pattern,"include":"**/*.rs"})
        ));
    }
}

#[test]
fn malformed_search_calls_fail_at_decode() {
    for tool in [Tool::Glob, Tool::Grep] {
        for args in [
            json!({"pattern":"x"}),
            json!({"path":"."}),
            json!({"path":".","pattern":null}),
            json!({"path":".","pattern":"x\0"}),
            json!({"path":".","pattern":"x","limit":1.5}),
            json!({"path":".","pattern":"x","extra":true}),
            json!({"path":".","pattern":"x","include":null}),
        ] {
            assert!(!accepts(tool, args));
        }
    }
    assert!(!accepts(
        Tool::Glob,
        json!({"path":".","pattern":"x","include":"*"})
    ));
}

#[test]
fn discovery_rejects_malformed_arrays_but_leaves_spelling_errors_for_the_tool() {
    for args in [
        json!({}),
        json!({"programs":"x"}),
        json!({"programs":[1]}),
        json!({"programs":["x"],"root":"."}),
        json!({"programs":["x\0"]}),
        json!({"programs":["x".repeat(65)]}),
        json!({"programs":vec!["x";9]}),
    ] {
        assert!(!accepts(Tool::Which, args));
    }
    for names in [json!([]), json!(["a", "a"]), json!(["a/b"])] {
        assert!(accepts(Tool::Which, json!({"programs":names})));
    }
}
