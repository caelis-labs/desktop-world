//! Canonical public app operations, schemas and static argument validation.
use super::wire;
use serde_json::{json, Value};

pub(super) const MAX_IMAGE_DIMENSION: u32 = 1600;

pub(super) struct Operation {
    pub name: &'static str,
    pub action: bool,
    schema: fn() -> Value,
    pub required: &'static [&'static str],
}

impl Operation {
    pub(super) fn public_name(&self) -> &'static str {
        match self.name {
            "waitFor" => "getByRole",
            name => name,
        }
    }

    pub(super) fn schema(&self) -> Value {
        let mut schema = (self.schema)();
        schema["type"] = json!("object");
        schema["additionalProperties"] = json!(false);
        schema["required"] = json!(self.required);
        schema
    }
}

pub(super) fn find(name: &str) -> Option<&'static Operation> {
    ALL.iter().find(|operation| operation.name == name)
}

pub(super) fn metadata() -> String {
    serde_json::to_string(
        &ALL.iter()
            .map(|operation| json!({"name": operation.name, "publicName": operation.public_name(), "action": operation.action}))
            .collect::<Vec<_>>(),
    )
    .unwrap()
}

pub(super) const ALL: &[Operation] = &[
    Operation {
        name: "look",
        action: false,
        schema: || {
            json!({"properties":{
            "full":{"type":"boolean"},
            "interactive":{"type":"boolean","description":"Only controls with actions beyond showMenu. No automatic screenshot."},
            "limit":{"type":"integer","minimum":1,"maximum":80,"description":"Maximum rows per page. Continue with semantics.next."},
            "role":{"type":"string","minLength":1,"maxLength":64},
            "text":{"type":"string","minLength":1,"maxLength":256},
            "scope":{"enum":["window","menu"]},
            "target":{"type":"string","minLength":1},
            "cursor":{"type":"string","minLength":1,"maxLength":128}
        },"not":{"required":["target","scope"]},"if":{"required":["cursor"]},"then":{"maxProperties":1}})
        },
        required: &[],
    },
    Operation {
        name: "capture",
        action: false,
        schema: || {
            let fraction = json!({"type":"number","minimum":0,"maximum":1});
            let extent = json!({"type":"number","exclusiveMinimum":0,"maximum":1});
            json!({"properties":{
                "full":{"type":"boolean"},
                "semantics":{"type":"boolean","default":false},
                "boxes":{"type":"boolean","default":false,"description":"With semantics:true, request validated hit regions and a short-lived frame when supported."},
                "region":{
                    "type":"object","required":["x","y","width","height"],"additionalProperties":false,
                    "properties":{"x":fraction,"y":fraction,"width":extent,"height":extent},
                    "description":"Rectangle as fractions of the full app canvas. x + width and y + height must each be at most 1."
                }
            },"if":{"required":["boxes"],"properties":{"boxes":{"const":true}}},
                "then":{"required":["semantics"],"properties":{"semantics":{"const":true}}}})
        },
        required: &[],
    },
    Operation {
        name: "readText",
        action: false,
        schema: || json!({"properties":{"target":{"type":"string","minLength":1},"offset":{"type":"integer","minimum":0,"maximum":4294967295u64},"limit":{"type":"integer","minimum":2,"maximum":16384}}}),
        required: &["target"],
    },
    Operation {
        name: "wait",
        action: false,
        schema: || json!({"properties":{"ms":{"type":"integer","minimum":1,"maximum":10000},"window":{"enum":["stable"]},"title":{"type":"string","minLength":1,"maxLength":256},"role":{"type":"string","minLength":1,"maxLength":256},"text":{"type":"string","minLength":1,"maxLength":256},"timeout_ms":timeout_schema()},"oneOf":[{"required":["ms"],"not":{"anyOf":[{"required":["window"]},{"required":["title"]},{"required":["role"]},{"required":["text"]},{"required":["timeout_ms"]}]}},{"not":{"required":["ms"]},"anyOf":[{"required":["window"]},{"required":["title"]},{"required":["role"]},{"required":["text"]}]}]}),
        required: &[],
    },
    Operation {
        name: "waitForNewWindow",
        action: false,
        schema: || json!({"properties":{"timeout_ms":timeout_schema()}}),
        required: &[],
    },
    Operation {
        name: "click",
        action: true,
        schema: || {
            let mut schema = json!({"properties":{"target":{"type":"string","minLength":1},"selector":selector_schema(),"x":{"type":"number","minimum":0},"y":{"type":"number","minimum":0},"unit":{"enum":["fraction"]},"button":{"enum":["left","right","middle"]},"count":{"type":"integer","enum":[1,2]},"modifiers":wire::click_modifiers_schema()}});
            schema["properties"]["frame"] = json!({"type":"string","minLength":1,"maxLength":128});
            schema["properties"]["guard"] = json!({"const":"unchanged_patch"});
            schema["allOf"] = json!([
                {"if":{"required":["frame"]},"then":{"required":["x","y"]}},
                {"if":{"required":["guard"]},"then":{"required":["frame"],
                    "properties":{"button":{"const":"left"},"count":{"const":1},"modifiers":{"maxItems":0}}}}
            ]);
            schema["oneOf"] = json!([
                {"required":["target"],"not":{"anyOf":[{"required":["selector"]},{"required":["x"]},{"required":["y"]},{"required":["unit"]},{"required":["button"]},{"required":["count"]},{"required":["modifiers"]}]}},
                {"required":["selector"],"not":{"anyOf":[{"required":["target"]},{"required":["x"]},{"required":["y"]},{"required":["unit"]},{"required":["button"]},{"required":["count"]},{"required":["modifiers"]}]}},
                {"required":["x","y"],"not":{"anyOf":[{"required":["target"]},{"required":["selector"]}]}}
            ]);
            schema
        },
        required: &[],
    },
    Operation {
        name: "setValue",
        action: true,
        schema: || json!({"properties":{"target":{"type":"string","minLength":1},"selector":selector_schema(),"value":{"type":"string","maxLength":16384}},"oneOf":[{"required":["target"],"not":{"required":["selector"]}},{"required":["selector"],"not":{"required":["target"]}}]}),
        required: &["value"],
    },
    Operation {
        name: "invokeMenu",
        action: true,
        schema: || json!({"properties":{"path":{"type":"array","minItems":2,"maxItems":16,"items":menu_title_schema()}},"description":"macOS. Invoke one command by exact titles in the exposed app-menu tree. The selected window must be the current document menu context."}),
        required: &["path"],
    },
    Operation {
        name: "showMenu",
        action: true,
        schema: || json!({"properties":{"target":{"type":"string","minLength":1}},"description":"macOS. Invoke AXShowMenu on an observed element in the focused window that declares it."}),
        required: &["target"],
    },
    Operation {
        name: "selectOption",
        action: true,
        schema: || json!({"properties":{"target":{"type":"string","minLength":1},"option":menu_title_schema()},"description":"macOS. Select a unique option by exact title in a supported native pop-up button in the focused window."}),
        required: &["target", "option"],
    },
    Operation {
        name: "move",
        action: true,
        schema: || json!({"properties":{"x":{"type":"number","minimum":0},"y":{"type":"number","minimum":0},"unit":{"enum":["fraction"]}}}),
        required: &["x", "y"],
    },
    Operation {
        name: "drag",
        action: true,
        schema: || json!({"properties":{"path":{"type":"array","minItems":2,"maxItems":64,"items":{"type":"object","properties":{"x":{"type":"number","minimum":0},"y":{"type":"number","minimum":0}},"required":["x","y"],"additionalProperties":false}},"unit":{"enum":["fraction"]}}}),
        required: &["path"],
    },
    Operation {
        name: "typeText",
        action: true,
        schema: || json!({"properties":{"text":{"type":"string","minLength":1,"maxLength":16384},"target":{"type":"string","minLength":1}}}),
        required: &["text"],
    },
    Operation {
        name: "keypress",
        action: true,
        schema: || json!({"properties":{"keys":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"string","minLength":1,"maxLength":32,"pattern":"^[ -~]+$"}}}}),
        required: &["keys"],
    },
    Operation {
        name: "scroll",
        action: true,
        schema: || json!({"properties":{"delta_y":{"type":"integer","minimum":-100,"maximum":100},"delta_x":{"type":"integer","minimum":-100,"maximum":100},"target":{"type":"string","minLength":1},"x":{"type":"number","minimum":0},"y":{"type":"number","minimum":0},"unit":{"enum":["fraction"]}},"dependentRequired":{"x":["y"],"y":["x"],"unit":["x","y"]},"not":{"required":["target","x"]},"anyOf":[{"required":["delta_y"],"properties":{"delta_y":{"not":{"const":0}}}},{"required":["delta_x"],"properties":{"delta_x":{"not":{"const":0}}}}]}),
        required: &["delta_y"],
    },
    Operation {
        name: "focus",
        action: true,
        schema: || json!({"properties":{}}),
        required: &[],
    },
    Operation {
        name: "quit",
        action: true,
        schema: || json!({"properties":{}}),
        required: &[],
    },
    Operation {
        name: "waitFor",
        action: false,
        schema: || json!({"properties":{"selector":selector_schema(),"state":{"enum":["attached","detached","enabled","disabled"]},"value":{"type":"string","maxLength":16384},"timeout":{"type":"integer","minimum":0,"maximum":30000}},"anyOf":[{"required":["state"]},{"required":["value"]}],"not":{"required":["state","value"],"properties":{"state":{"const":"detached"}}}}),
        required: &["selector"],
    },
];

fn menu_title_schema() -> Value {
    json!({"type":"string","minLength":1,"maxLength":256,"pattern":"^[^\\u0000]+$"})
}

fn timeout_schema() -> Value {
    json!({"type":"integer","minimum":1,"maximum":10000})
}

fn selector_schema() -> Value {
    json!({"type":"object","properties":{"role":{"type":"string","minLength":1,"maxLength":64},"text":{"type":"string","minLength":1,"maxLength":256},"name":{"type":"string","minLength":1,"maxLength":256},"exact":{"type":"boolean"},"scope":{"enum":["window","menu"]}},"anyOf":[{"required":["role"]},{"required":["text"]},{"required":["name"]}],"additionalProperties":false})
}

pub(super) fn validate(op: &str, args: &Value) -> Result<Value, wire::WireError> {
    let operation = find(op).ok_or_else(|| error("invalid_arguments", "Unknown app operation"))?;
    if args.get("locator").is_some() {
        native(wire::locator(op, args))?;
        return Ok(args.clone());
    }
    let schema = operation.schema();
    let mut canonical = args.clone();
    // JSON Schema integers include 1.0/1e0. Match the JS bridge's JSON number
    // representation for declared integer fields before validation and execution.
    if let Some(object) = canonical.as_object_mut() {
        for (key, field) in schema["properties"].as_object().unwrap() {
            if field["type"] != "integer" {
                continue;
            }
            if let Some(value) = object.get_mut(key).filter(|value| value.is_f64()) {
                let number = value.as_f64().unwrap();
                if number.is_finite()
                    && number.fract() == 0.0
                    && number.abs() <= 9_007_199_254_740_991.0
                {
                    *value = json!(number as i64);
                }
            }
        }
    }
    let args = &canonical;
    let object = args
        .as_object()
        .ok_or_else(|| error("invalid_arguments", "Expected one argument object"))?;
    let properties = schema["properties"].as_object().unwrap();
    if object.keys().any(|key| !properties.contains_key(key)) {
        let allowed = properties.keys().cloned().collect::<Vec<_>>().join(", ");
        return Err(error(
            "invalid_arguments",
            &format!("Unknown argument for app.{op}. Allowed fields: {allowed}"),
        ));
    }
    if let Some(key) = operation
        .required
        .iter()
        .find(|key| !object.contains_key(**key))
    {
        return Err(error(
            "invalid_arguments",
            &format!("Missing required app.{op} argument: {key}"),
        ));
    }
    if args.get("unit").is_some_and(|unit| {
        unit != "fraction" || (op != "drag" && !(args["x"].is_number() && args["y"].is_number()))
    }) {
        return Err(error(
            "invalid_arguments",
            "unit:'fraction' requires image coordinates",
        ));
    }
    if op == "setValue" {
        let one_target = usize::from(args.get("target").is_some())
            + usize::from(args.get("selector").is_some())
            == 1;
        if !one_target {
            return Err(error(
                "invalid_arguments",
                "setValue requires one target or selector",
            ));
        }
        native(wire::text_value(object, "value", true))?;
    }

    if matches!(op, "typeText" | "scroll")
        && args
            .get("target")
            .is_some_and(|target| target.as_str().is_none_or(str::is_empty))
    {
        return Err(error(
            "invalid_arguments",
            "target must be an observed element ID",
        ));
    }
    if op == "wait" {
        if let Some(ms) = args.get("ms") {
            if object.len() == 1 && ms.as_u64().is_some_and(|ms| (1..=10_000).contains(&ms)) {
                return Ok(canonical);
            }
            return Err(error(
                "invalid_arguments",
                "wait(ms) requires 1..10000 milliseconds",
            ));
        }
        if args.get("window").is_some_and(|v| v != "stable")
            || !["window", "title", "role", "text"]
                .iter()
                .any(|key| args.get(key).is_some())
            || ["title", "role", "text"].iter().any(|key| {
                args.get(key).is_some_and(|v| {
                    v.as_str()
                        .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 256)
                })
            })
        {
            return Err(error(
                "invalid_arguments",
                "wait requires window:'stable', title, role or text",
            ));
        }
    }
    if op == "waitFor" {
        match args.get("state").and_then(Value::as_str) {
            Some("detached") if args.get("value").is_some() => {
                return Err(error(
                    "invalid_arguments",
                    "detached does not accept a value",
                ));
            }
            Some("attached" | "detached" | "enabled" | "disabled") => {}
            None if args.get("state").is_none() && args.get("value").is_some() => {}
            _ => {
                return Err(error(
                    "invalid_arguments",
                    "waitFor requires an element state or value",
                ))
            }
        }
        if args.get("value").is_some() {
            native(wire::text_value(object, "value", true))?;
        }
        if args
            .get("timeout")
            .is_some_and(|value| value.as_u64().is_none_or(|ms| ms > 30_000))
        {
            return Err(error(
                "invalid_arguments",
                "timeout must be an integer from 0 to 30000",
            ));
        }
    }
    if matches!(op, "wait" | "waitForNewWindow")
        && args
            .get("timeout_ms")
            .is_some_and(|v| v.as_u64().is_none_or(|ms| !(1..=10_000).contains(&ms)))
    {
        return Err(error(
            "invalid_arguments",
            "timeout_ms must be an integer from 1 to 10000",
        ));
    }
    for key in ["full", "interactive"] {
        if args.get(key).is_some_and(|v| !v.is_boolean()) {
            return Err(error(
                "invalid_arguments",
                "Observation flags must be Boolean",
            ));
        }
    }
    if op == "capture" {
        if args.get("boxes").is_some_and(|v| !v.is_boolean())
            || (args["boxes"] == true && args["semantics"] != true)
        {
            return Err(error(
                "invalid_arguments",
                "boxes must be Boolean and boxes:true requires semantics:true",
            ));
        }
        if args
            .get("semantics")
            .is_some_and(|value| !value.is_boolean())
        {
            return Err(error(
                "invalid_arguments",
                "capture semantics must be Boolean",
            ));
        }
        if let Some(region) = args.get("region") {
            capture_region(region).ok_or_else(|| {
                error(
                    "invalid_arguments",
                    "capture region requires x, y, width, height as fractions, with positive size and entirely inside the full app canvas",
                )
            })?;
        }
    }
    if op == "look" {
        if args
            .get("limit")
            .is_some_and(|limit| limit.as_u64().is_none_or(|n| !(1..=80).contains(&n)))
        {
            return Err(error(
                "invalid_arguments",
                "look limit must be an integer from 1 to 80",
            ));
        }
        if let Some(cursor) = args.get("cursor") {
            if object.len() != 1
                || cursor
                    .as_str()
                    .is_none_or(|s| s.is_empty() || s.len() > 128)
            {
                return Err(error(
                    "invalid_arguments",
                    "Use look({cursor}) alone with the previous view's semantics.next",
                ));
            }
        }
        if args
            .get("target")
            .is_some_and(|target| target.as_str().is_none_or(str::is_empty))
            || (args.get("target").is_some() && args.get("scope").is_some())
        {
            return Err(error(
                "invalid_arguments",
                "look target must be an observed ID and cannot be combined with scope",
            ));
        }
        if args
            .get("scope")
            .is_some_and(|scope| !matches!(scope.as_str(), Some("window" | "menu")))
        {
            return Err(error(
                "invalid_arguments",
                "look scope must be window or menu",
            ));
        }
        for (key, maximum) in [("role", 64), ("text", 256)] {
            if args.get(key).is_some_and(|value| {
                value
                    .as_str()
                    .is_none_or(|text| text.is_empty() || text.chars().count() > maximum)
            }) {
                return Err(error(
                    "invalid_arguments",
                    "Observation role/text must be bounded nonempty strings",
                ));
            }
        }
    }
    if op == "readText" {
        if args["target"]
            .as_str()
            .is_none_or(|target| target.is_empty())
        {
            return Err(error(
                "invalid_arguments",
                "readText requires an observed target ID",
            ));
        }
        for (key, minimum, maximum) in [("offset", 0, u32::MAX as u64), ("limit", 2, 16384)] {
            if args.get(key).is_some_and(|value| {
                value
                    .as_u64()
                    .is_none_or(|number| number < minimum || number > maximum)
            }) {
                let end_hint = if key == "offset" && args[key].is_null() {
                    "; next_offset:null means the text has ended"
                } else {
                    ""
                };
                return Err(error(
                    "invalid_arguments",
                    &format!(
                        "readText {key} must be an integer from {minimum} to {maximum}{end_hint}"
                    ),
                ));
            }
        }
    }
    if matches!(op, "click" | "setValue" | "showMenu" | "selectOption")
        && object.contains_key("target")
        && args["target"].as_str().is_none_or(str::is_empty)
    {
        return Err(error(
            "invalid_arguments",
            "target must be a nonempty observed ID",
        ));
    }
    if object.contains_key("selector") {
        native(wire::selection(object))?;
    }
    match op {
        "invokeMenu" => {
            native(wire::menu_path(&args["path"]))?;
        }
        "selectOption" => {
            native(wire::menu_title(&args["option"]))?;
        }
        "typeText" => {
            native(wire::text_value(object, "text", false))?;
        }
        "keypress" => {
            native(wire::key_names(object))?;
        }
        "click" => {
            let target = object.contains_key("target");
            let selector = object.contains_key("selector");
            let coordinates = object.contains_key("x") || object.contains_key("y");
            if usize::from(target) + usize::from(selector) + usize::from(coordinates) != 1 {
                return Err(error(
                    "invalid_arguments",
                    "click requires exactly one target, selector or x/y pair",
                ));
            }
            if coordinates {
                point(args, args.get("unit").is_some())?;
                native(wire::click_options(object))?;
                if args.get("frame").is_some_and(|v| {
                    v.as_str()
                        .is_none_or(|token| token.is_empty() || token.chars().count() > 128)
                }) {
                    return Err(error("invalid_arguments", "Invalid image frame"));
                }
                if args.get("guard").is_some()
                    && (args["guard"] != "unchanged_patch"
                        || !object.contains_key("frame")
                        || args.get("button").is_some_and(|v| v != "left")
                        || args.get("count").is_some_and(|v| v != 1)
                        || args["modifiers"].as_array().is_some_and(|m| !m.is_empty()))
                {
                    return Err(error(
                        "invalid_arguments",
                        "unchanged_patch requires a frame and a single unmodified left click",
                    ));
                }
            } else if ["unit", "button", "count", "modifiers", "frame", "guard"]
                .iter()
                .any(|key| object.contains_key(*key))
            {
                return Err(error(
                    "invalid_arguments",
                    "Mouse options require image coordinates",
                ));
            }
        }
        "move" => {
            point(args, args.get("unit").is_some())?;
        }
        "drag" => {
            let points = args["path"]
                .as_array()
                .filter(|points| (2..=64).contains(&points.len()))
                .ok_or_else(|| error("invalid_arguments", "drag requires 2..64 points"))?;
            let point_schema = &schema["properties"]["path"]["items"];
            let keys = point_schema["properties"].as_object().unwrap();
            let mut first = None;
            let mut moved = false;
            for supplied in points {
                if supplied.as_object().is_none_or(|p| {
                    p.len() != keys.len() || p.keys().any(|key| !keys.contains_key(key))
                }) {
                    return Err(error(
                        "invalid_arguments",
                        "Each path point has exactly x and y",
                    ));
                }
                let position = point(supplied, args.get("unit").is_some())?;
                if let Some(origin) = first {
                    moved |= position != origin;
                } else {
                    first = Some(position);
                }
            }
            if !moved {
                return Err(error("invalid_arguments", "A drag must contain movement"));
            }
        }
        "scroll" => {
            native(wire::scroll_deltas(object))?;
            if object.contains_key("x") || object.contains_key("y") {
                if object.contains_key("target") {
                    return Err(error(
                        "invalid_arguments",
                        "Choose an observed scroll target or x/y, not both",
                    ));
                }
                point(args, args.get("unit").is_some())?;
            }
        }
        _ => {}
    }
    Ok(canonical)
}

pub(super) fn capture_region(value: &Value) -> Option<[f64; 4]> {
    if value.as_object()?.len() != 4 {
        return None;
    }
    let x = value["x"].as_f64()?;
    let y = value["y"].as_f64()?;
    let width = value["width"].as_f64()?;
    let height = value["height"].as_f64()?;
    (x >= 0.0
        && y >= 0.0
        && width > 0.0
        && height > 0.0
        && x + width <= 1.0
        && y + height <= 1.0
        && x + width > x
        && y + height > y)
        .then_some([x, y, width, height])
}

fn error(code: &str, message: &str) -> wire::WireError {
    wire::WireError {
        code: code.into(),
        message: message.into(),
        details: None,
    }
}

fn native<T>(result: Result<T, wire::WireError>) -> Result<T, wire::WireError> {
    result.map_err(|mut error| {
        error.code = "invalid_arguments".into();
        error
    })
}

fn point(args: &Value, fraction: bool) -> Result<(f64, f64), wire::WireError> {
    let coordinate = |key: &str| {
        args[key].as_f64().filter(|value| value.is_finite() && *value >= 0.0 && (!fraction || *value < 1.0))
        .ok_or_else(|| error("invalid_arguments", "Image coordinates must be finite and nonnegative; fractions must be less than 1"))
    };
    Ok((coordinate("x")?, coordinate("y")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_closes_objects_and_enforces_required_fields() {
        let metadata: Value = serde_json::from_str(&metadata()).unwrap();
        assert_eq!(metadata.as_array().unwrap().len(), ALL.len());
        for operation in ALL {
            let schema = operation.schema();
            assert_eq!(schema["type"], "object");
            assert_eq!(schema["additionalProperties"], false);
            assert_eq!(schema["required"], json!(operation.required));
            assert!(schema["properties"].get("app").is_none());
            assert_eq!(find(operation.name).unwrap().name, operation.name);
            assert_eq!(
                validate(operation.name, &json!({"unknown":true}))
                    .unwrap_err()
                    .code,
                "invalid_arguments"
            );
            for required in operation.required {
                let mut args = schema["properties"].as_object().unwrap().clone();
                args.remove(*required);
                assert_eq!(
                    validate(operation.name, &Value::Object(args))
                        .unwrap_err()
                        .message,
                    format!(
                        "Missing required app.{} argument: {required}",
                        operation.name
                    )
                );
            }
        }
        assert!(find("after").is_none());
        assert!(find("read_text").is_none());
    }

    #[test]
    fn rejects_invalid_canonical_shapes_before_routing() {
        for (name, args) in [
            ("look", json!({"interactive":1})),
            ("look", json!({"limit":0})),
            ("look", json!({"limit":81})),
            ("look", json!({"limit":1.2})),
            ("look", json!({"cursor":"p","interactive":true})),
            ("capture", json!({"region":null})),
            ("capture", json!({"semantics":"false"})),
            ("capture", json!({"boxes":true})),
            ("capture", json!({"boxes":true,"semantics":false})),
            ("capture", json!({"boxes":"true","semantics":true})),
            ("capture", json!({"max_dimension":255})),
            (
                "capture",
                json!({"region":{"x":0,"y":0,"width":0,"height":1}}),
            ),
            (
                "capture",
                json!({"region":{"x":0.75,"y":0,"width":0.5,"height":1}}),
            ),
            (
                "capture",
                json!({"region":{"x":0,"y":0,"width":1,"height":1,"unit":"fraction"}}),
            ),
            ("click", json!({})),
            ("click", json!({"target":"e1","x":0,"y":0})),
            ("click", json!({"target":"e1","count":2})),
            ("click", json!({"x":0})),
            ("click", json!({"target":"w1.e1","frame":"f17"})),
            ("click", json!({"selector":{"name":"Open"},"frame":"f17"})),
            ("click", json!({"x":0,"y":0,"frame":null})),
            ("click", json!({"x":0,"y":0,"frame":""})),
            ("click", json!({"x":0,"y":0,"guard":"unchanged_patch"})),
            ("click", json!({"x":0,"y":0,"frame":"f17","guard":"other"})),
            (
                "click",
                json!({"x":0,"y":0,"frame":"f17","guard":"unchanged_patch","button":"right"}),
            ),
            (
                "click",
                json!({"x":0,"y":0,"frame":"f17","guard":"unchanged_patch","count":2}),
            ),
            (
                "click",
                json!({"x":0,"y":0,"frame":"f17","guard":"unchanged_patch","modifiers":["cmd"]}),
            ),
            ("click", json!({"x":0,"y":0,"button":"aux"})),
            ("click", json!({"target":"e1","modifiers":[]})),
            (
                "click",
                json!({"selector":{"text":"Save"},"modifiers":["cmd"]}),
            ),
            ("click", json!({"x":0,"y":0,"modifiers":["cmd","cmd"]})),
            ("click", json!({"x":0,"y":0,"modifiers":["fn"]})),
            ("click", json!({"x":0,"y":0,"modifiers":[1]})),
            ("click", json!({"x":0,"y":0,"modifiers":null})),
            (
                "click",
                json!({"selector":{"role":"button","unknown":true}}),
            ),
            ("setValue", json!({"selector":{},"value":""})),
            ("move", json!({"x":-1,"y":0})),
            ("move", json!({"x":1,"y":0,"unit":"fraction"})),
            ("drag", json!({"path":[{"x":0,"y":0},{"x":0,"y":0}]})),
            (
                "drag",
                json!({"path":[{"x":0,"y":0},{"x":1,"y":1,"extra":0}]}),
            ),
            ("keypress", json!({"keys":["é"]})),
            ("typeText", json!({"text":"\u{0}"})),
            ("scroll", json!({"delta_x":1})),
            ("scroll", json!({"delta_y":0})),
            ("scroll", json!({"delta_y":101})),
            ("scroll", json!({"delta_y":1.5})),
            ("scroll", json!({"delta_y":1,"x":0})),
            ("scroll", json!({"delta_y":1,"target":""})),
            ("scroll", json!({"delta_y":1,"target":"w1.e1","x":0,"y":0})),
            (
                "scroll",
                json!({"delta_y":1,"target":"w1.e1","unit":"fraction"}),
            ),
            ("scroll", json!({"delta_y":1,"unit":"fraction"})),
            ("wait", json!({"ms":1,"timeout_ms":2})),
        ] {
            assert_eq!(
                validate(name, &args).unwrap_err().code,
                "invalid_arguments",
                "{name}: {args}"
            );
        }
    }

    #[test]
    fn accepts_canonical_boundaries_and_applies_native_text_limits() {
        for (name, args) in [
            ("capture", json!({"semantics":false})),
            ("capture", json!({"boxes":true,"semantics":true})),
            (
                "click",
                json!({"x":0.5,"y":0.5,"unit":"fraction","frame":"f17","guard":"unchanged_patch"}),
            ),
            (
                "capture",
                json!({"region":{"x":0.6,"y":0.75,"width":0.4,"height":0.25}}),
            ),
            (
                "click",
                json!({"selector":{"role":"button","scope":"menu"}}),
            ),
            ("click", json!({"x":0,"y":0,"button":"right","count":2})),
            (
                "click",
                json!({"x":0,"y":0,"button":"middle","modifiers":["cmd","shift","option","ctrl"]}),
            ),
            (
                "drag",
                json!({"path":[{"x":0,"y":0},{"x":0.9,"y":0.9}],"unit":"fraction"}),
            ),
            ("scroll", json!({"delta_y":0,"delta_x":-100})),
            ("scroll", json!({"delta_y":100,"x":0,"y":0})),
            ("scroll", json!({"delta_y":1,"target":"w1.e1"})),
            ("setValue", json!({"target":"e1","value":""})),
            ("typeText", json!({"text":"x".repeat(16_384)})),
            ("wait", json!({"text":"é".repeat(256)})),
        ] {
            validate(name, &args).unwrap_or_else(|error| panic!("{name}: {error}"));
        }
        // Schema maxLength counts characters; native transport additionally bounds UTF-8 bytes.
        assert!(validate("typeText", &json!({"text":"é".repeat(8193)})).is_err());
        assert!(validate("typeText", &json!({"text":"\u{1}".repeat(8192)})).is_err());
    }
}
