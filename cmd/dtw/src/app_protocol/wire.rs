//! Versioned agent requests and explicit Core-to-wire conversion.
//!
//! These DTOs carry references, never authorization or native bindings. The
//! coordinator resolves them in its own context and delegates admission to Core.
use crate::{computer, runtime};
use serde_json::{json, Map, Value};

#[cfg(test)]
#[path = "wire_tests.rs"]
mod tests;

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Describe,
    Submit(Submit),
    Result { request_id: String },
    Cancel { request_id: String },
    Close,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Submit {
    pub request_id: String,
    pub target: Target,
    pub command: Command,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub app_ref: String,
    pub window_ref: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ScrollLocation {
    Pixels(computer::PixelPoint),
    Element(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum DiscoveryScope {
    Menu,
    // Only constructed by the trusted locator resolver, never parsed from JS.
    NamedWindow,
    Descendants {
        observation_ref: String,
        element_ref: String,
    },
    Subtree {
        observation_ref: String,
        element_ref: String,
    },
    Region {
        observation_ref: String,
        region: computer::PixelRegion,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectorScope {
    Window,
    Menu,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElementSelector {
    pub scope: SelectorScope,
    pub role: Option<String>,
    pub text: Option<String>,
    pub name: Option<String>,
    pub exact: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementWaitState {
    Present,
    Absent,
    Enabled,
    Disabled,
}
impl ElementWaitState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Absent => "absent",
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// One public app-facade operation, admitted by the MCP adapter as data.
    App {
        method: String,
        args: Value,
        timeout_ms: u64,
    },
    Script {
        source: String,
        timeout_ms: u64,
        max_calls: u32,
    },
    SelectWindow {
        title: Option<String>,
        window_ref: Option<String>,
        timeout_ms: u64,
    },
    Launch,
    Quit {
        window_ref: Option<String>,
    },
    CloseWindow,
    Windows,
    WaitForWindow {
        state: computer::WindowWaitState,
        timeout_ms: u64,
    },
    Observe,
    ObserveQuery(computer::ObserveQuery),
    ObserveScoped {
        query: computer::ObserveQuery,
        scope: DiscoveryScope,
    },
    ReadText {
        observation_ref: String,
        element_ref: String,
        offset: u32,
        limit: u32,
    },
    ContinueObservation {
        cursor: String,
    },
    Capture,
    // Internal only. No script or wire request selects this policy.
    FrameCheck,
    Find {
        selector: ElementSelector,
        timeout_ms: u64,
    },
    Wait {
        selector: ElementSelector,
        state: ElementWaitState,
        value: Option<String>,
        timeout_ms: u64,
    },
    PressSelected {
        selector: ElementSelector,
        timeout_ms: u64,
    },
    SetValueSelected {
        selector: ElementSelector,
        timeout_ms: u64,
        value: String,
    },
    Press {
        observation_ref: String,
        element_ref: String,
    },
    ShowMenu {
        observation_ref: String,
        element_ref: String,
    },
    SelectOption {
        observation_ref: String,
        element_ref: String,
        option: String,
    },
    Click {
        observation_ref: String,
        x: f64,
        y: f64,
    },
    ClickWithOptions {
        observation_ref: String,
        x: f64,
        y: f64,
        options: computer::ClickOptions,
    },
    ClickNormalized {
        observation_ref: String,
        x: f64,
        y: f64,
        options: computer::ClickOptions,
    },
    SetValue {
        observation_ref: String,
        element_ref: String,
        value: String,
    },
    TypeTextAt {
        observation_ref: String,
        element_ref: String,
        text: String,
    },
    Scroll {
        observation_ref: String,
        anchor: ScrollLocation,
        delta_x: i32,
        delta_y: i32,
    },
    Input(computer::WindowInput),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireError {
    pub details: Option<Value>,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for WireError {}

fn invalid(message: impl Into<String>) -> WireError {
    WireError {
        details: None,
        code: "invalid_request".into(),
        message: message.into(),
    }
}

fn object<'a>(value: &'a Value, path: &str) -> Result<&'a Map<String, Value>, WireError> {
    value
        .as_object()
        .ok_or_else(|| invalid(format!("{path} must be an object")))
}

fn fields(object: &Map<String, Value>, allowed: &[&str], path: &str) -> Result<(), WireError> {
    if let Some(key) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(invalid(format!("Unknown field {path}.{key}")));
    }
    Ok(())
}

fn string(object: &Map<String, Value>, key: &str, path: &str) -> Result<String, WireError> {
    let text = object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(format!("{path}.{key} must be a string")))?;
    // JSON Schema measures string length in Unicode code points, not UTF-8 bytes.
    if !(1..=128).contains(&text.chars().count()) {
        return Err(invalid(format!(
            "{path}.{key} must contain 1 to 128 characters"
        )));
    }
    Ok(text.into())
}

fn coordinate(object: &Map<String, Value>, key: &str) -> Result<f64, WireError> {
    object
        .get(key)
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .ok_or_else(|| invalid(format!("command.{key} must be a finite number")))
}

pub(super) fn selection(command: &Map<String, Value>) -> Result<(ElementSelector, u64), WireError> {
    let selector = object(command.get("selector").unwrap_or(&Value::Null), "selector")?;
    fields(
        selector,
        &["role", "text", "name", "exact", "scope"],
        "selector",
    )?;
    let part = |key: &str, maximum: usize| {
        selector
            .get(key)
            .map(|value| {
                value
                    .as_str()
                    .filter(|text| !text.trim().is_empty() && text.chars().count() <= maximum)
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        invalid(format!(
                            "selector.{key} must contain 1 to {maximum} characters"
                        ))
                    })
            })
            .transpose()
    };
    let scope = match selector.get("scope") {
        None => SelectorScope::Window,
        Some(Value::String(scope)) if scope == "window" => SelectorScope::Window,
        Some(Value::String(scope)) if scope == "menu" => SelectorScope::Menu,
        _ => return Err(invalid("selector.scope must be window or menu")),
    };
    let exact = match selector.get("exact") {
        None => false,
        Some(Value::Bool(exact)) => *exact,
        _ => return Err(invalid("selector.exact must be Boolean")),
    };
    let name = selector
        .get("name")
        .map(|name| {
            name.as_str()
                .filter(|name| (1..=256).contains(&name.chars().count()))
                .map(str::to_owned)
                .ok_or_else(|| invalid("selector.name must contain 1 to 256 characters"))
        })
        .transpose()?;
    let selector = ElementSelector {
        scope,
        role: part("role", 64)?,
        text: part("text", 256)?,
        name,
        exact,
    };
    if selector.role.is_none() && selector.text.is_none() && selector.name.is_none() {
        return Err(invalid("selector requires role, text or name"));
    }
    Ok((selector, read_wait_timeout(command)?))
}

// A private bridge shape for the locator methods only. In particular the
// legacy selector shorthand never accepts or strips scope constraints.
#[derive(Debug)]
pub(super) struct LocatorRequest {
    pub command: Command,
    pub within: Option<ElementSelector>,
    pub title: Option<String>,
    pub timeout: Option<u64>,
    pub verify: Option<Appeared>,
}

#[derive(Debug)]
pub(super) struct Appeared {
    pub role: String,
    pub name: String,
    pub timeout: u64,
}

pub(super) fn locator(op: &str, args: &Value) -> Result<LocatorRequest, WireError> {
    let args = object(args, "locator arguments")?;
    let allowed: &[&str] = match op {
        "click" => &["locator", "timeout", "verify"],
        "setValue" => &["locator", "timeout", "value"],
        "waitFor" => &["locator", "timeout", "state", "value"],
        _ => return Err(invalid("Unknown locator method")),
    };
    fields(args, allowed, "locator arguments")?;
    let query = object(args.get("locator").unwrap_or(&Value::Null), "locator")?;
    fields(
        query,
        &["role", "name", "exact", "within", "inWindow"],
        "locator",
    )?;
    let required = |obj: &Map<String, Value>, key: &str, limit: usize| {
        obj.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty() && !s.contains('\0') && s.chars().count() <= limit)
            .map(str::to_owned)
            .ok_or_else(|| invalid(format!("{key} requires 1 to {limit} characters")))
    };
    let timeout = |obj: &Map<String, Value>, limit| {
        obj.get("timeout")
            .map(|v| {
                v.as_u64()
                    .filter(|n| *n <= limit)
                    .ok_or_else(|| invalid(format!("timeout must be an integer from 0 to {limit}")))
            })
            .transpose()
    };
    let within = query
        .get("within")
        .map(|value| {
            let parent = object(value, "within")?;
            fields(parent, &["role", "name"], "within")?;
            Ok(ElementSelector {
                role: Some(required(parent, "role", 64)?),
                name: Some(required(parent, "name", 256)?),
                exact: true,
                text: None,
                scope: SelectorScope::Window,
            })
        })
        .transpose()?;
    let title = query
        .get("inWindow")
        .map(|value| {
            let window = object(value, "inWindow")?;
            fields(window, &["title"], "inWindow")?;
            required(window, "title", 256)
        })
        .transpose()?;
    let verify = args
        .get("verify")
        .map(|value| {
            let v = object(value, "verify")?;
            fields(v, &["role", "name", "transition", "timeout"], "verify")?;
            if v.get("transition").and_then(Value::as_str) != Some("appeared") {
                return Err(invalid("verify requires transition:'appeared'"));
            }
            Ok(Appeared {
                role: required(v, "role", 64)?,
                name: required(v, "name", 256)?,
                timeout: timeout(v, 10_000)?.unwrap_or(2_000),
            })
        })
        .transpose()?;
    let timeout = timeout(args, if op == "waitFor" { 30_000 } else { 10_000 })?;
    let mut selector = json!({"role":required(query, "role", 64)?});
    if query.contains_key("name") {
        selector["name"] = json!(required(query, "name", 256)?);
    }
    if let Some(exact) = query.get("exact") {
        selector["exact"] = exact.clone();
    }
    let mut action = json!({"selector":selector, "kind":match op {
        "click"=>"press", "waitFor"=>"wait", _=>"setValue"
    }});
    if let Some(v) = args.get("value") {
        action["value"] = v.clone();
    }
    if let Some(ms) = timeout {
        action["timeout_ms"] = json!(ms);
    }
    if op == "waitFor" {
        action["state"] = match args.get("state") {
            Some(v) if v == "attached" => json!("present"),
            Some(v) if v == "detached" => json!("absent"),
            Some(v) if v == "enabled" || v == "disabled" => v.clone(),
            None if args.contains_key("value") => json!("present"),
            _ => return Err(invalid("waitFor requires a state or value")),
        };
    }
    Ok(LocatorRequest {
        command: parse_command(&action)?,
        within,
        title,
        timeout,
        verify,
    })
}

fn read_wait_timeout(command: &Map<String, Value>) -> Result<u64, WireError> {
    command.get("timeout_ms").map_or(Ok(2_000), |value| {
        value
            .as_u64()
            .filter(|timeout| *timeout <= 30_000)
            .ok_or_else(|| invalid("timeout_ms must be an integer between 0 and 30000"))
    })
}

/// Shared argument parser for the VM bridge and the bound coordinator. Parsing
/// does not resolve references; each caller retains its own execution admission.
pub(super) fn script_submit(
    app_ref: &str,
    id: &str,
    op: &str,
    args: &Value,
) -> Result<Submit, WireError> {
    let failure = || invalid("Only bound app operations and their declared fields are permitted");
    let method = super::methods::Method::parse(op).ok_or_else(failure)?;
    let mut command = args.as_object().cloned().ok_or_else(failure)?;
    if command.contains_key("kind") {
        return Err(failure());
    }
    let mut target = json!({"app_ref":app_ref});
    if method.window_target()
        && !(matches!(method, super::methods::Method::Observe) && command.contains_key("cursor"))
    {
        target["window_ref"] = command.remove("window_ref").ok_or_else(failure)?;
    }
    command.insert("kind".into(), json!(op));
    match parse_request(
        json!({"version":1,"operation":"submit","request_id":id,"target":target,"command":command}),
    )? {
        Request::Submit(submit) => Ok(submit),
        _ => Err(failure()),
    }
}

pub(super) fn text_value(
    command: &Map<String, Value>,
    key: &str,
    allow_empty: bool,
) -> Result<String, WireError> {
    command
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| {
            (allow_empty || !text.is_empty())
                && text.len() <= 16 * 1024
                && !text.contains('\0')
                // Keep the complete private worker request within 64 KiB,
                // including escaped controls and the exact native target.
                && serde_json::to_string(text).is_ok_and(|encoded| encoded.len() <= 48 * 1024)
        })
        .map(str::to_owned)
        .ok_or_else(|| {
            invalid(format!(
                "command.{key} must be a string of at most 16 KiB UTF-8 without NUL (48 KiB after JSON encoding)"
            ))
        })
}

pub(super) fn menu_title(value: &Value) -> Result<String, WireError> {
    value
        .as_str()
        .filter(|title| !title.is_empty() && title.chars().count() <= 256 && !title.contains('\0'))
        .map(str::to_owned)
        .ok_or_else(|| invalid("Menu titles must contain 1 to 256 characters without NUL"))
}

pub(super) fn menu_path(value: &Value) -> Result<Vec<String>, WireError> {
    value
        .as_array()
        .filter(|path| (2..=16).contains(&path.len()))
        .ok_or_else(|| {
            invalid("Menu path must include 2 to 16 titles from top-level menu to command")
        })?
        .iter()
        .map(menu_title)
        .collect()
}

pub(super) fn click_options(
    command: &Map<String, Value>,
) -> Result<computer::ClickOptions, WireError> {
    let button = match command.get("button") {
        None => computer::MouseButton::Left,
        Some(Value::String(value)) if value == "left" => computer::MouseButton::Left,
        Some(Value::String(value)) if value == "right" => computer::MouseButton::Right,
        Some(Value::String(value)) if value == "middle" => computer::MouseButton::Middle,
        _ => return Err(invalid("command.button must be left, right or middle")),
    };
    let count = match command.get("count") {
        None => 1,
        Some(value) => value
            .as_u64()
            .filter(|n| (1..=2).contains(n))
            .ok_or_else(|| invalid("command.count must be 1 or 2"))? as u8,
    };
    let mut modifiers = computer::ClickModifiers::default();
    if let Some(value) = command.get("modifiers") {
        let error = || {
            invalid("command.modifiers must be an array of unique cmd, shift, option or ctrl names")
        };
        let values = value
            .as_array()
            .filter(|values| values.len() <= computer::ClickModifier::ALL.len())
            .ok_or_else(error)?;
        for value in values {
            let modifier = computer::ClickModifier::ALL
                .into_iter()
                .find(|modifier| value.as_str() == Some(modifier.as_str()))
                .ok_or_else(error)?;
            if !modifiers.insert(modifier) {
                return Err(error());
            }
        }
    }
    Ok(computer::ClickOptions {
        button,
        count,
        modifiers,
    })
}

pub(super) fn click_modifiers_schema() -> Value {
    json!({
        "type":"array",
        "items":{"enum":computer::ClickModifier::ALL.map(computer::ClickModifier::as_str)},
        "maxItems":computer::ClickModifier::ALL.len(),
        "uniqueItems":true,
        "description":"Reserved image-coordinate click modifiers. Nonempty arrays are currently refused with unsupported_capability."
    })
}

pub(super) fn key_names(command: &Map<String, Value>) -> Result<Vec<String>, WireError> {
    let values = command
        .get("keys")
        .and_then(Value::as_array)
        .filter(|keys| (1..=8).contains(&keys.len()))
        .ok_or_else(|| invalid("command.keys must contain 1 to 8 key names"))?;
    values
        .iter()
        .map(|key| {
            key.as_str()
                .filter(|key| {
                    !key.is_empty()
                        && key.len() <= 32
                        && key.is_ascii()
                        && !key.chars().any(char::is_control)
                })
                .map(str::to_owned)
                .ok_or_else(|| invalid("command.keys must contain ASCII key names"))
        })
        .collect::<Result<Vec<_>, _>>()
}

pub(super) fn scroll_deltas(command: &Map<String, Value>) -> Result<(i32, i32), WireError> {
    let delta = |key: &str| -> Result<i32, WireError> {
        match command.get(key) {
            None => Ok(0),
            Some(value) => value
                .as_i64()
                .filter(|n| (-100..=100).contains(n))
                .map(|n| n as i32)
                .ok_or_else(|| {
                    invalid(format!("command.{key} must be an integer from -100 to 100"))
                }),
        }
    };
    let (delta_x, delta_y) = (delta("delta_x")?, delta("delta_y")?);
    if delta_x == 0 && delta_y == 0 {
        return Err(invalid("scroll requires a nonzero delta"));
    }
    Ok((delta_x, delta_y))
}

fn parse_command(value: &Value) -> Result<Command, WireError> {
    let command = object(value, "command")?;
    let kind = string(command, "kind", "command")?;
    match kind.as_str() {
        "window" => {
            fields(
                command,
                &["kind", "title", "window_ref", "timeout_ms"],
                "command",
            )?;
            let title = command
                .get("title")
                .map(|_| string(command, "title", "command"))
                .transpose()?;
            let window_ref = command
                .get("window_ref")
                .map(|_| string(command, "window_ref", "command"))
                .transpose()?;
            if title.is_some() && window_ref.is_some() {
                return Err(invalid("Choose title or window_ref, not both"));
            }
            Ok(Command::SelectWindow {
                title,
                window_ref,
                timeout_ms: read_wait_timeout(command)?,
            })
        }
        "launch" | "closeWindow" => {
            fields(command, &["kind"], "command")?;
            Ok(if kind == "launch" {
                Command::Launch
            } else {
                Command::CloseWindow
            })
        }
        "quit" => {
            fields(command, &["kind", "window_ref"], "command")?;
            Ok(Command::Quit {
                window_ref: command
                    .get("window_ref")
                    .map(|_| string(command, "window_ref", "command"))
                    .transpose()?,
            })
        }
        "script" => {
            fields(
                command,
                &["kind", "source", "timeout_ms", "max_calls"],
                "command",
            )?;
            let source = command
                .get("source")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("command.source must be a string"))?;
            if source.len() > super::scripts::MAX_SOURCE_BYTES {
                return Err(invalid("command.source exceeds 64 KiB of UTF-8"));
            }
            let (timeout_ms, max_calls) = super::scripts::budgets(command)?;
            Ok(Command::Script {
                source: source.into(),
                timeout_ms,
                max_calls,
            })
        }
        "observe" => {
            if command.contains_key("cursor") {
                fields(command, &["kind", "cursor"], "command")?;
                return Ok(Command::ContinueObservation {
                    cursor: string(command, "cursor", "command")?,
                });
            }
            fields(
                command,
                &[
                    "kind",
                    "role",
                    "text",
                    "limit",
                    "scope",
                    "observation_ref",
                    "element_ref",
                    "region",
                ],
                "command",
            )?;
            if command.len() == 1 {
                return Ok(Command::Observe);
            }
            let filter =
                |key: &str, minimum: usize, maximum: usize| -> Result<Option<String>, WireError> {
                    command
                        .get(key)
                        .map(|value| {
                            value
                                .as_str()
                                .filter(|text| (minimum..=maximum).contains(&text.chars().count()))
                                .map(str::to_owned)
                                .ok_or_else(|| {
                                    invalid(format!(
                                    "command.{key} must contain {minimum} to {maximum} characters"
                                ))
                                })
                        })
                        .transpose()
                };
            let limit = match command.get("limit") {
                None => computer::ObserveQuery::default().limit,
                Some(value) => value
                    .as_u64()
                    .filter(|n| (1..=100).contains(n))
                    .ok_or_else(|| invalid("command.limit must be an integer from 1 to 100"))?
                    as u32,
            };
            let query = computer::ObserveQuery {
                role: filter("role", 1, 64)?,
                text: filter("text", 0, 256)?.filter(|text| !text.is_empty()),
                limit,
            };
            let scoped = command.contains_key("scope");
            let bound = command.contains_key("observation_ref");
            let element = command.contains_key("element_ref");
            let region = command.contains_key("region");
            let scope = match (scoped, bound, element, region) {
                (false, false, false, false) => return Ok(Command::ObserveQuery(query)),
                (true, false, false, false) if command["scope"] == "menu" => DiscoveryScope::Menu,
                (false, true, true, false) => DiscoveryScope::Subtree {
                    observation_ref: string(command, "observation_ref", "command")?,
                    element_ref: string(command, "element_ref", "command")?,
                },
                (false, true, false, true) => {
                    let rect = object(&command["region"], "region")?;
                    fields(rect, &["x", "y", "width", "height"], "region")?;
                    let number = |key| {
                        rect.get(key)
                            .and_then(Value::as_f64)
                            .filter(|v| v.is_finite())
                            .ok_or_else(|| invalid("region needs four finite pixel coordinates"))
                    };
                    let region = computer::PixelRegion {
                        x: number("x")?,
                        y: number("y")?,
                        width: number("width")?,
                        height: number("height")?,
                    };
                    if region.x < 0.0
                        || region.y < 0.0
                        || region.width <= 0.0
                        || region.height <= 0.0
                    {
                        return Err(invalid(
                            "region must have nonnegative origin and positive size",
                        ));
                    }
                    DiscoveryScope::Region {
                        observation_ref: string(command, "observation_ref", "command")?,
                        region,
                    }
                }
                _ => {
                    return Err(invalid(
                        "observe accepts one menu, element or capture-region scope",
                    ))
                }
            };
            Ok(Command::ObserveScoped { query, scope })
        }
        "readText" => {
            fields(
                command,
                &["kind", "observation_ref", "element_ref", "offset", "limit"],
                "command",
            )?;
            let number = |key: &str, default, minimum, maximum| {
                command.get(key).map_or(Ok(default), |v| {
                    v.as_u64()
                        .filter(|n| *n >= minimum && *n <= maximum)
                        .map(|n| n as u32)
                        .ok_or_else(|| invalid(format!("Invalid readText {key}")))
                })
            };
            Ok(Command::ReadText {
                observation_ref: string(command, "observation_ref", "command")?,
                element_ref: string(command, "element_ref", "command")?,
                offset: number("offset", 0, 0, u32::MAX as u64)?,
                limit: number("limit", 4096, 2, 16384)?,
            })
        }
        "windows" | "capture" => {
            fields(command, &["kind"], "command")?;
            Ok(match kind.as_str() {
                "windows" => Command::Windows,
                _ => Command::Capture,
            })
        }
        "waitForWindow" => {
            fields(command, &["kind", "state", "timeout_ms"], "command")?;
            let state = match command.get("state").and_then(Value::as_str) {
                Some("dialog") => computer::WindowWaitState::Dialog,
                Some("unblocked") => computer::WindowWaitState::Unblocked,
                Some("closed") => computer::WindowWaitState::Closed,
                _ => {
                    return Err(invalid(
                        "waitForWindow state must be dialog, unblocked or closed",
                    ))
                }
            };
            Ok(Command::WaitForWindow {
                state,
                timeout_ms: read_wait_timeout(command)?,
            })
        }
        "find" => {
            fields(command, &["kind", "selector", "timeout_ms"], "command")?;
            let (selector, timeout_ms) = selection(command)?;
            Ok(Command::Find {
                selector,
                timeout_ms,
            })
        }
        "wait" => {
            fields(
                command,
                &["kind", "selector", "state", "value", "timeout_ms"],
                "command",
            )?;
            let (selector, timeout_ms) = selection(command)?;
            // General async page transitions get a longer default than target
            // resolution. This is still bounded by the enclosing exec deadline.
            let timeout_ms = if command.contains_key("timeout_ms") {
                timeout_ms
            } else {
                10_000
            };
            let state = match command.get("state").and_then(Value::as_str) {
                Some("present") => ElementWaitState::Present,
                Some("absent") => ElementWaitState::Absent,
                Some("enabled") => ElementWaitState::Enabled,
                Some("disabled") => ElementWaitState::Disabled,
                _ => {
                    return Err(invalid(
                        "wait state must be present, absent, enabled or disabled",
                    ))
                }
            };
            let value = command
                .get("value")
                .map(|_| text_value(command, "value", true))
                .transpose()?;
            if state == ElementWaitState::Absent && value.is_some() {
                return Err(invalid("The absent state does not accept a value"));
            }
            Ok(Command::Wait {
                selector,
                state,
                value,
                timeout_ms,
            })
        }
        "press" if command.contains_key("selector") => {
            fields(command, &["kind", "selector", "timeout_ms"], "command")?;
            let (selector, timeout_ms) = selection(command)?;
            Ok(Command::PressSelected {
                selector,
                timeout_ms,
            })
        }
        "setValue" if command.contains_key("selector") => {
            fields(
                command,
                &["kind", "selector", "timeout_ms", "value"],
                "command",
            )?;
            let (selector, timeout_ms) = selection(command)?;
            Ok(Command::SetValueSelected {
                selector,
                timeout_ms,
                value: text_value(command, "value", true)?,
            })
        }
        "press" => {
            fields(
                command,
                &["kind", "observation_ref", "element_ref"],
                "command",
            )?;
            Ok(Command::Press {
                observation_ref: string(command, "observation_ref", "command")?,
                element_ref: string(command, "element_ref", "command")?,
            })
        }
        "invokeMenu" => {
            fields(command, &["kind", "path"], "command")?;
            Ok(Command::Input(computer::WindowInput::InvokeMenu {
                path: menu_path(command.get("path").unwrap_or(&Value::Null))?,
            }))
        }
        "showMenu" => {
            fields(
                command,
                &["kind", "observation_ref", "element_ref"],
                "command",
            )?;
            Ok(Command::ShowMenu {
                observation_ref: string(command, "observation_ref", "command")?,
                element_ref: string(command, "element_ref", "command")?,
            })
        }
        "selectOption" => {
            fields(
                command,
                &["kind", "observation_ref", "element_ref", "option"],
                "command",
            )?;
            Ok(Command::SelectOption {
                observation_ref: string(command, "observation_ref", "command")?,
                element_ref: string(command, "element_ref", "command")?,
                option: menu_title(command.get("option").unwrap_or(&Value::Null))?,
            })
        }
        "click" => {
            fields(
                command,
                &[
                    "kind",
                    "observation_ref",
                    "x",
                    "y",
                    "button",
                    "count",
                    "modifiers",
                    "coordinate_space",
                ],
                "command",
            )?;
            let observation_ref = string(command, "observation_ref", "command")?;
            let x = coordinate(command, "x")?;
            let y = coordinate(command, "y")?;
            let options = click_options(command)?;
            match command.get("coordinate_space").and_then(Value::as_str) {
                Some("normalized_1000") => {
                    if !(0.0..1000.0).contains(&x) || !(0.0..1000.0).contains(&y) {
                        return Err(invalid(
                            "normalized_1000 coordinates must satisfy 0 <= x,y < 1000",
                        ));
                    }
                    return Ok(Command::ClickNormalized {
                        observation_ref,
                        x,
                        y,
                        options,
                    });
                }
                Some("image_pixels") => {}
                None if !command.contains_key("coordinate_space") => {}
                _ => {
                    return Err(invalid(
                        "coordinate_space must be image_pixels or normalized_1000",
                    ))
                }
            }
            if options == computer::ClickOptions::default() {
                Ok(Command::Click {
                    observation_ref,
                    x,
                    y,
                })
            } else {
                Ok(Command::ClickWithOptions {
                    observation_ref,
                    x,
                    y,
                    options,
                })
            }
        }
        "setValue" => {
            fields(
                command,
                &["kind", "observation_ref", "element_ref", "value"],
                "command",
            )?;
            Ok(Command::SetValue {
                observation_ref: string(command, "observation_ref", "command")?,
                element_ref: string(command, "element_ref", "command")?,
                value: text_value(command, "value", true)?,
            })
        }
        "focus" => {
            fields(command, &["kind"], "command")?;
            Ok(Command::Input(computer::WindowInput::Focus))
        }
        "typeText" => {
            fields(
                command,
                &["kind", "text", "observation_ref", "element_ref"],
                "command",
            )?;
            let text = text_value(command, "text", false)?;
            if command.contains_key("observation_ref") || command.contains_key("element_ref") {
                Ok(Command::TypeTextAt {
                    observation_ref: string(command, "observation_ref", "command")?,
                    element_ref: string(command, "element_ref", "command")?,
                    text,
                })
            } else {
                Ok(Command::Input(computer::WindowInput::TypeText { text }))
            }
        }
        "keypress" => {
            fields(command, &["kind", "keys"], "command")?;
            let keys = key_names(command)?;
            Ok(Command::Input(computer::WindowInput::Keypress { keys }))
        }
        "scroll" => {
            fields(
                command,
                &[
                    "kind",
                    "delta_x",
                    "delta_y",
                    "observation_ref",
                    "x",
                    "y",
                    "element_ref",
                ],
                "command",
            )?;
            let (delta_x, delta_y) = scroll_deltas(command)?;
            let shape = (
                command.contains_key("observation_ref"),
                command.contains_key("x"),
                command.contains_key("y"),
                command.contains_key("element_ref"),
            );
            let anchor = match shape {
                (false, false, false, false) => return Ok(Command::Input(computer::WindowInput::Scroll { delta_x, delta_y })),
                (true, true, true, false) => {
                    let point = computer::PixelPoint { x: coordinate(command, "x")?, y: coordinate(command, "y")? };
                    if point.x < 0.0 || point.y < 0.0 { return Err(invalid("scroll image coordinates must be nonnegative")); }
                    ScrollLocation::Pixels(point)
                },
                (true, false, false, true) => ScrollLocation::Element(string(command, "element_ref", "command")?),
                _ => return Err(invalid("scroll accepts a window center, observation_ref with x/y, or observation_ref with element_ref")),
            };
            Ok(Command::Scroll {
                observation_ref: string(command, "observation_ref", "command")?,
                anchor,
                delta_x,
                delta_y,
            })
        }
        _ => Err(invalid("Unknown command.kind")),
    }
}

/// Decode one internal Core command. Parsing never resolves a native target
/// or invokes an operation.
pub fn parse_request(value: Value) -> Result<Request, WireError> {
    let request = object(&value, "request")?;
    let version = request
        .get("version")
        .and_then(Value::as_number)
        .ok_or_else(|| invalid("request.version must be the number 1"))?;
    // JSON numbers 1 and 1.0 denote the same schema version.
    if version.as_f64() != Some(1.0) {
        return Err(WireError {
            details: None,
            code: "unsupported_version".into(),
            message: "Only protocol version 1 is supported".into(),
        });
    }
    let operation = string(request, "operation", "request")?;
    match operation.as_str() {
        "describe" | "close" => {
            fields(request, &["version", "operation"], "request")?;
            Ok(if operation == "describe" {
                Request::Describe
            } else {
                Request::Close
            })
        }
        "result" | "cancel" => {
            fields(request, &["version", "operation", "request_id"], "request")?;
            let request_id = string(request, "request_id", "request")?;
            Ok(if operation == "result" {
                Request::Result { request_id }
            } else {
                Request::Cancel { request_id }
            })
        }
        "submit" => {
            fields(
                request,
                &["version", "operation", "request_id", "target", "command"],
                "request",
            )?;
            let command = parse_command(request.get("command").unwrap_or(&Value::Null))?;
            let target = object(request.get("target").unwrap_or(&Value::Null), "target")?;
            let window_ref = if matches!(
                command,
                Command::SelectWindow { .. }
                    | Command::Launch
                    | Command::Quit { .. }
                    | Command::Windows
                    | Command::Script { .. }
                    | Command::ContinueObservation { .. }
            ) {
                fields(target, &["app_ref"], "target")?;
                None
            } else {
                fields(target, &["app_ref", "window_ref"], "target")?;
                Some(string(target, "window_ref", "target")?)
            };
            Ok(Request::Submit(Submit {
                request_id: string(request, "request_id", "request")?,
                target: Target {
                    app_ref: string(target, "app_ref", "target")?,
                    window_ref,
                },
                command,
            }))
        }
        _ => Err(invalid("Unknown request.operation")),
    }
}

/// Stable protocol codes. Backend diagnostics stay data, not schema names.
pub fn core_error(error: &computer::Error) -> WireError {
    use computer::Error;
    let (code, message) = match error {
        Error::Closed => ("closed", "The execution context is closed"),
        Error::Cancelled => ("cancelled", "The execution context was cancelled"),
        Error::Busy => (
            "busy",
            "The execution context already has an active operation",
        ),
        Error::WrongApp => (
            "wrong_app",
            "The target does not match the bound application instance",
        ),
        Error::UnsupportedCapability => (
            "unsupported_capability",
            "This backend does not support the capability",
        ),
        Error::StaleObservation => (
            "stale_observation",
            "The observation is expired, consumed or no longer current",
        ),
        Error::WrongProvider => (
            "wrong_provider",
            "The observation belongs to a different provider generation",
        ),
        Error::TargetChanged => (
            "target_changed",
            "The target no longer matches the observed window",
        ),
        Error::InvalidObservation => (
            "invalid_observation",
            "The observation is invalid for this operation",
        ),
        Error::InvalidPoint => (
            "invalid_point",
            "The point is outside the observation's image coordinates",
        ),
        Error::ElementNotFound => (
            "element_not_found",
            "The element is absent from this observation",
        ),
        Error::ElementNotPressable => (
            "element_not_pressable",
            "The observed element cannot be pressed",
        ),
        Error::TimedOut => ("timed_out", "The operation deadline elapsed"),
        Error::InventoryUnproven(_) => (
            "window_inventory_unproven",
            "The supported window inventory could not be proven; no absence or replay is implied",
        ),
        Error::AppInventoryUnproven(_) => (
            "window_inventory_unproven",
            "No application instance provided a proven window inventory; no absence or replay is implied",
        ),
        Error::PermissionRequired { message, .. } => ("permission_required", message.as_str()),
        Error::NativeFailure { code, message } => (code.as_str(), message.as_str()),
        Error::BackendFailed(message) => ("backend_failed", message.as_str()),
    };
    WireError {
        details: match error {
            Error::InventoryUnproven(report) => Some(inventory_report(report, false)),
            Error::AppInventoryUnproven(errors) => Some(super::unavailable_app_inventory(errors)),
            Error::PermissionRequired {
                capability,
                host_name,
                host_bundle_id,
                restart_may_be_required,
                ..
            } => Some(json!({
                "capability":capability, "retryable":true, "restart_may_be_required":restart_may_be_required,
                "host":host_name.as_ref().map(|name| json!({"name":name,"bundle_id":host_bundle_id,"source":"process_ancestry_hint"}))
            })),
            Error::NativeFailure { code, .. } => Some(json!({"provider_code":code})),
            _ => None,
        },
        code: code.into(),
        message: message.into(),
    }
}

fn error_value(error: &computer::Error) -> Value {
    let error = core_error(error);
    super::error_json(&error)
}

pub(crate) fn inventory_report(report: &computer::InventoryReport, proven: bool) -> Value {
    let (scope, excludes) = match report.scope {
        computer::InventoryScope::SameProcessStandardWindows => (
            "same_process_standard_windows",
            json!([
                "helper_processes",
                "non_standard_windows",
                "non_default_layers"
            ]),
        ),
        computer::InventoryScope::SameProcessApplicationSurfaces => (
            "same_process_application_surfaces",
            json!([
                "helper_processes",
                "unproven_associations",
                "unavailable_surfaces",
                "zero_area_surfaces"
            ]),
        ),
        computer::InventoryScope::ApplicationAndProvenAssociatedSurfaces { .. } => (
            "application_and_proven_associated_surfaces",
            json!([
                "unproven_associations",
                "unavailable_surfaces",
                "zero_area_surfaces"
            ]),
        ),
    };
    let counters: serde_json::Map<String, Value> = report
        .diagnostics
        .counters
        .iter()
        .map(|(name, count)| (name.clone(), json!(count)))
        .collect();
    let mut value = json!({"coverage": {
        "scope":scope,"complete_within_scope":proven,
        "status":if !proven {"unproven"} else if report.supported_count == 0 {"empty_within_scope"} else {"available"},
        "candidate_count":report.candidate_count,"supported_count":report.supported_count,"excluded_count":report.excluded_count,
        "excludes":excludes
    }, "diagnostics":{"provider":report.diagnostics.provider,"counters":counters,"error_codes":report.diagnostics.error_codes}});
    if let Some(count) = report.scope.associated_count() {
        value["coverage"]["associated_count"] = json!(count);
        value["coverage"]["association_complete"] = json!(false);
    }
    value
}

fn outcome(outcome: &computer::ActionOutcome) -> Value {
    use computer::{DispatchState, EffectEvidence};
    let dispatch = match outcome.dispatch {
        DispatchState::NotDispatched => "not_dispatched",
        DispatchState::Dispatched => "dispatched",
        DispatchState::Unknown => "unknown",
    };
    let evidence = match &outcome.evidence {
        EffectEvidence::Unverified => json!({"kind": "unverified"}),
        EffectEvidence::Confirmed(postcondition) => {
            json!({"kind": "confirmed", "postcondition": postcondition})
        }
        EffectEvidence::Mismatch { expected, observed } => {
            json!({"kind": "mismatch", "expected": expected, "observed": observed})
        }
    };
    let mut value = json!({
        "dispatch": dispatch,
        "evidence": evidence,
        "error": outcome.error.as_ref().map(error_value)
    });
    if let Some(delivery) = &outcome.delivery {
        value["delivery"] = json!({
            "route": delivery.route.map(computer::InputRoute::as_str),
            "reason": delivery.reason
        });
    }
    value
}

pub(super) fn hide_delivery(receipt: &mut Value) {
    for field in ["outcome", "provider_outcome"] {
        if let Some(outcome) = receipt[field].as_object_mut() {
            outcome.remove("delivery");
        }
    }
}

/// Encode all evidence without reclassifying success, cancellation or dispatch.
pub fn receipt(receipt: &runtime::ActionReceipt) -> Value {
    json!({
        "outcome": outcome(&receipt.outcome),
        "provider_outcome": receipt.provider_outcome.as_ref().map(outcome),
        "interruption": receipt.interruption.as_ref().map(error_value)
    })
}

fn object_schema(properties: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": properties,
        "required": required, "additionalProperties": false})
}

fn identifier_schema() -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": 128})
}

fn request_schema(operation: &str) -> Value {
    object_schema(
        json!({"version": {"type": "integer", "const": 1},
            "operation": {"type": "string", "const": operation}}),
        &["version", "operation"],
    )
}

fn control_schema(operation: &str) -> Value {
    let mut schema = request_schema(operation);
    schema["properties"]["request_id"] = identifier_schema();
    schema["required"] = json!(["version", "operation", "request_id"]);
    schema
}

fn submit_schema(kind: &str) -> Value {
    let mut command = object_schema(json!({"kind": {"const": kind}}), &["kind"]);
    if kind == "press" || kind == "click" {
        command["properties"]["observation_ref"] = identifier_schema();
        command["required"] = json!(["kind", "observation_ref"]);
    }
    if kind == "press" {
        command["properties"]["element_ref"] = identifier_schema();
        command["required"] = json!(["kind", "observation_ref", "element_ref"]);
    } else if kind == "click" {
        command["properties"]["x"] = json!({"type": "number"});
        command["properties"]["y"] = json!({"type": "number"});
        command["properties"]["coordinate_space"] =
            json!({"enum":["image_pixels","normalized_1000"]});
        command["properties"]["button"] = json!({"enum":["left","right","middle"]});
        command["properties"]["count"] = json!({"type":"integer","enum":[1,2]});
        command["properties"]["modifiers"] = click_modifiers_schema();
        command["required"] = json!(["kind", "observation_ref", "x", "y"]);
    }
    if kind == "script" {
        command["properties"]["source"] = json!({"type":"string","maxLength":super::scripts::MAX_SOURCE_BYTES,"description":"JavaScript function body; also limited to 64 KiB UTF-8 and the complete transport input bound"});
        command["properties"]["timeout_ms"] =
            json!({"type":"integer","minimum":1,"maximum":super::scripts::MAX_TIMEOUT_MS});
        command["properties"]["max_calls"] =
            json!({"type":"integer","minimum":1,"maximum":super::scripts::MAX_CALLS});
        command["required"] = json!(["kind", "source"]);
    }
    let mut target = object_schema(json!({"app_ref": identifier_schema()}), &["app_ref"]);
    if kind != "windows" && kind != "script" {
        target["properties"]["window_ref"] = identifier_schema();
        target["required"] = json!(["app_ref", "window_ref"]);
    }
    let mut schema = request_schema("submit");
    schema["properties"]["request_id"] = identifier_schema();
    schema["properties"]["target"] = target;
    schema["properties"]["command"] = command;
    schema["required"] = json!(["version", "operation", "request_id", "target", "command"]);
    schema
}

/// MCP input schema for the same strict request union accepted by parse_request.
/// JSON numbers are finite; point bounds remain the Core's responsibility.
pub fn input_schema() -> Value {
    let mut variants = vec![
        request_schema("describe"),
        control_schema("result"),
        control_schema("cancel"),
        request_schema("close"),
    ];
    for kind in ["windows", "observe", "capture", "press", "click", "script"] {
        variants.push(submit_schema(kind));
    }
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "oneOf": variants
    })
}
