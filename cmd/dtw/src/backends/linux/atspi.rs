//! Single-window AT-SPI actions and optional, read-only paired X11 discovery.
use super::*;
#[path = "window_pair.rs"]
mod window_pair;
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};
use window_pair::{AccessibleWindow, Binding};
pub(super) use window_pair::{Client, Inventory};
use zbus::{
    address::Transport,
    blocking::{connection::Builder, Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue},
    Address,
};

const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const ACTION: &str = "org.a11y.atspi.Action";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
const MAX_NODES: usize = 256;
const MAX_TEXT_CHARS: i32 = 64 * 1024;
const CALL_TIMEOUT: Duration = Duration::from_millis(250);

// Stable numeric values from the AT-SPI D-Bus protocol. Role names and Action
// descriptions may be localized by the toolkit.
const FRAME: u32 = 23;
const DIALOG: u32 = 16;
const WINDOW: u32 = 69;
const BUTTON: u32 = 43;
const CHECK_BOX: u32 = 7;
const RADIO_BUTTON: u32 = 44;
const TOGGLE_BUTTON: u32 = 62;
const LABEL: u32 = 29;
const TEXT_ROLE: u32 = 61;
const ENTRY: u32 = 79;
const PARAGRAPH: u32 = 73;
const DOCUMENT_TEXT: u32 = 94;
const PASSWORD_TEXT: u32 = 40;
const DEFUNCT: u32 = 6;
const EDITABLE: u32 = 7;
const ENABLED: u32 = 8;
const FOCUSED: u32 = 12;
const SENSITIVE: u32 = 24;
const SHOWING: u32 = 25;
const STALE: u32 = 27;
const VISIBLE: u32 = 30;

type Node = (String, OwnedObjectPath);

#[derive(PartialEq, Eq)]
struct Metadata {
    role: u32,
    name: String,
    enabled: bool,
    editable: bool,
    text: bool,
    focused: bool,
    press: bool,
}

impl Metadata {
    fn role_name(&self) -> &'static str {
        match self.role {
            BUTTON | TOGGLE_BUTTON => "button",
            CHECK_BOX => "checkbox",
            RADIO_BUTTON => "radio_button",
            LABEL | PARAGRAPH => "static_text",
            TEXT_ROLE | ENTRY if self.editable => "text_field",
            TEXT_ROLE | ENTRY | DOCUMENT_TEXT => "text",
            PASSWORD_TEXT => "password_field",
            _ => "unknown",
        }
    }

    fn actions(&self) -> Vec<&'static str> {
        [(self.press, "press"), (self.editable, "setValue")]
            .into_iter()
            .filter_map(|(allowed, action)| (self.enabled && allowed).then_some(action))
            .collect()
    }
}

struct Observed {
    node: Node,
    metadata: Metadata,
    revision: Option<[u8; 32]>,
}

pub(super) struct Query {
    target: WindowTarget,
    connection: Connection,
    root: Binding<Node>,
    expires: Instant,
    elements: Vec<Observed>,
}

fn connect(address: &str) -> Result<Connection, Error> {
    let address: Address = address.parse().map_err(failed)?;
    if !matches!(address.transport(), Transport::Unix(_)) {
        return Err(Error::UnsupportedCapability);
    }
    Builder::address(address)
        .map_err(failed)?
        .method_timeout(CALL_TIMEOUT)
        .build()
        .map_err(failed)
}

fn unavailable() -> Error {
    diagnostic(
        "atspi_bus_unavailable",
        "Local accessibility bus or registry unavailable",
    )
}
fn unproven() -> Error {
    diagnostic(
        "atspi_window_unproven",
        "Cannot uniquely match the accessible window",
    )
}
fn missing_interface() -> Error {
    diagnostic(
        "atspi_interface_unavailable",
        "Required accessible interface or action unavailable",
    )
}

fn bus() -> Result<Connection, Error> {
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").map_err(|_| unavailable())?;
    let session = connect(&address).map_err(|_| unavailable())?;
    let address: String = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
        .and_then(|proxy| proxy.call("GetAddress", &()))
        .map_err(|_| unavailable())?;
    connect(&address).map_err(|_| unavailable())
}

fn proxy<'a>(
    connection: &'a Connection,
    node: &'a Node,
    interface: &'static str,
) -> Result<Proxy<'a>, Error> {
    Proxy::new(connection, node.0.as_str(), node.1.as_str(), interface)
        .map_err(|_| missing_interface())
}

fn property(
    connection: &Connection,
    node: &Node,
    interface: &str,
    key: &str,
) -> Result<OwnedValue, Error> {
    proxy(connection, node, "org.freedesktop.DBus.Properties")?
        .call("Get", &(interface, key))
        .map_err(failed)
}

fn children(connection: &Connection, node: &Node) -> Result<Vec<Node>, Error> {
    proxy(connection, node, ACCESSIBLE)?
        .call("GetChildren", &())
        .map_err(failed)
}

fn parent(connection: &Connection, node: &Node) -> Result<Node, Error> {
    Node::try_from(property(connection, node, ACCESSIBLE, "Parent")?).map_err(failed)
}

fn name(connection: &Connection, node: &Node) -> Result<String, Error> {
    let value =
        String::try_from(property(connection, node, ACCESSIBLE, "Name")?).map_err(failed)?;
    if value.len() > 4096 {
        return Err(failed("AT-SPI name exceeds inspection budget"));
    }
    Ok(value)
}

fn state(connection: &Connection, node: &Node) -> Result<u32, Error> {
    let states: Vec<u32> = proxy(connection, node, ACCESSIBLE)?
        .call("GetState", &())
        .map_err(failed)?;
    match states.as_slice() {
        [flags, _] if !has(*flags, DEFUNCT) && !has(*flags, STALE) => Ok(*flags),
        _ => Err(Error::StaleObservation),
    }
}

fn has(flags: u32, bit: u32) -> bool {
    flags & (1 << bit) != 0
}

fn single_press(connection: &Connection, node: &Node) -> Result<bool, Error> {
    let count = i32::try_from(property(connection, node, ACTION, "NActions")?).map_err(failed)?;
    if count != 1 {
        return Ok(false);
    }
    let action: String = proxy(connection, node, ACTION)?
        .call("GetName", &(0i32,))
        .map_err(failed)?;
    Ok(matches!(action.as_str(), "click" | "press"))
}

fn metadata(connection: &Connection, node: &Node) -> Result<Option<Metadata>, Error> {
    let flags = state(connection, node)?;
    if !has(flags, SHOWING) || !has(flags, VISIBLE) {
        return Ok(None);
    }
    let object = proxy(connection, node, ACCESSIBLE)?;
    let role: u32 = object.call("GetRole", &()).map_err(failed)?;
    let interfaces: Vec<String> = object.call("GetInterfaces", &()).map_err(failed)?;
    let has_interface = |interface: &str| interfaces.iter().any(|candidate| candidate == interface);
    let text = matches!(role, LABEL | TEXT_ROLE | ENTRY | PARAGRAPH | DOCUMENT_TEXT)
        && has_interface(TEXT);
    let enabled = has(flags, ENABLED) && has(flags, SENSITIVE);
    let editable = text
        && matches!(role, TEXT_ROLE | ENTRY)
        && has(flags, EDITABLE)
        && has_interface(EDITABLE_TEXT);
    let press = enabled
        && matches!(role, BUTTON | CHECK_BOX | RADIO_BUTTON | TOGGLE_BUTTON)
        && has_interface(ACTION)
        && single_press(connection, node)?;
    Ok(Some(Metadata {
        role,
        name: name(connection, node)?,
        enabled,
        editable,
        text,
        focused: has(flags, FOCUSED),
        press,
    }))
}

fn text(connection: &Connection, node: &Node) -> Result<String, Error> {
    let count =
        i32::try_from(property(connection, node, TEXT, "CharacterCount")?).map_err(failed)?;
    if !(0..=MAX_TEXT_CHARS).contains(&count) {
        return Err(Error::UnsupportedCapability);
    }
    let text: String = proxy(connection, node, TEXT)?
        .call("GetText", &(0i32, count))
        .map_err(failed)?;
    if text.chars().count() != count as usize {
        return Err(Error::StaleObservation);
    }
    Ok(text)
}

fn is_descendant(
    connection: &Connection,
    node: &Node,
    root: &Node,
    until: Instant,
) -> Result<(), Error> {
    let mut cursor = node.clone();
    for _ in 0..32 {
        check(until)?;
        if cursor == *root {
            return Ok(());
        }
        if cursor.0 != root.0 {
            break;
        }
        cursor = parent(connection, &cursor)?;
    }
    Err(Error::StaleObservation)
}

impl Store {
    // On the inventory path, consume the exact title, client bounds and frame
    // used for the public row. Re-reading those fields here could already see
    // a different document. Neither a title preview nor WM_NAME is a proof.
    pub(super) fn pair_snapshot(
        &mut self,
        target: &WindowTarget,
        attrs: &GetWindowAttributesReply,
        title: &GetPropertyReply,
        bounds: Bounds,
        frame: u32,
    ) -> Result<Client, Error> {
        let id = u32::try_from(target.native_id).map_err(failed)?;
        if attrs.map_state != MapState::VIEWABLE
            || attrs.class != WindowClass::INPUT_OUTPUT
            || attrs.override_redirect
            || self.property(id, "WM_TRANSIENT_FOR")?.type_ != 0
            || title.type_ != self.atom("UTF8_STRING")?
            || title.format != 8
            || title.bytes_after != 0
        {
            return Err(unproven());
        }
        let rect = |b: Bounds| {
            [
                i32::from(b.x),
                i32::from(b.y),
                i32::from(b.w),
                i32::from(b.h),
            ]
        };
        Ok(Client {
            owner: (target.app.pid, target.app.generation),
            window: (id, target.generation),
            frame,
            title: std::str::from_utf8(&title.value)
                .map_err(|_| unproven())?
                .to_owned(),
            bounds: rect(bounds),
            frame_bounds: rect(self.bounds(frame)?),
        })
    }

    // Both windows must have been registered in a complete X11 inventory.
    // This read never creates a window marker or selects a new incarnation.
    fn paired_client(&mut self, app: &AppInstance, id: u32) -> Result<Client, Error> {
        let target = self
            .windows
            .get(&u64::from(id))
            .cloned()
            .ok_or_else(unproven)?;
        if &target.app != app || self.validate(&target)? != id {
            return Err(Error::TargetChanged);
        }
        let attrs = self
            .conn
            .get_window_attributes(id)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        let title = self.property(id, "_NET_WM_NAME")?;
        let frame = self.frame(id)?;
        let bounds = self.bounds(id)?;
        let current = self.pair_snapshot(&target, &attrs, &title, bounds, frame)?;
        if !self
            .atspi_inventory
            .get(&app.pid)
            .is_some_and(|listed| listed.contains_client(&current))
        {
            self.atspi_inventory.remove(&app.pid);
            return Err(unproven());
        }
        Ok(current)
    }

    fn paired_roots(
        &mut self,
        connection: &Connection,
        target: &WindowTarget,
        application: Node,
        owned: Vec<u32>,
        roots: Vec<Node>,
        until: Instant,
    ) -> Result<Binding<Node>, Error> {
        if roots.len() != 2 || owned.len() != 2 {
            return Err(unproven());
        }
        let mut clients = Vec::new();
        for id in owned {
            check(until)?;
            clients.push(self.paired_client(&target.app, id)?);
        }
        let mut accessible = Vec::new();
        for node in roots {
            check(until)?;
            if node.0 != application.0
                || parent(connection, &node).map_err(|_| unproven())? != application
            {
                return Err(unproven());
            }
            let object = proxy(connection, &node, ACCESSIBLE)?;
            let role: u32 = object.call("GetRole", &()).map_err(|_| unproven())?;
            let flags = state(connection, &node).map_err(|_| unproven())?;
            let interfaces: Vec<String> =
                object.call("GetInterfaces", &()).map_err(|_| unproven())?;
            drop(object);
            if role != FRAME
                || !has(flags, SHOWING)
                || !has(flags, VISIBLE)
                || !interfaces.iter().any(|v| v == "org.a11y.atspi.Component")
            {
                return Err(unproven());
            }
            let (x, y, w, h): (i32, i32, i32, i32) =
                proxy(connection, &node, "org.a11y.atspi.Component")?
                    .call("GetExtents", &(0u32,))
                    .map_err(|_| unproven())?;
            accessible.push(AccessibleWindow {
                title: name(connection, &node).map_err(|_| unproven())?,
                node,
                bounds: [x, y, w, h],
            });
        }
        // Bracket D-Bus reads with a second complete EWMH/XRes census. A
        // valid target stamp alone says nothing about a disappearing peer.
        let list = self.clients()?;
        let owned = inventory::owned_windows(list, target.app.pid, |id| {
            check(until)?;
            self.owner(id)
        })?;
        if owned.len() != clients.len() {
            return Err(unproven());
        }
        for initial in &clients {
            check(until)?;
            if !owned.contains(&initial.window.0)
                || self.paired_client(&target.app, initial.window.0)? != *initial
            {
                return Err(unproven());
            }
        }
        let proof = Binding::pair(
            application,
            (target.app.pid, target.app.generation),
            (
                u32::try_from(target.native_id).map_err(failed)?,
                target.generation,
            ),
            clients,
            accessible,
        )
        .ok_or_else(unproven)?;
        self.check_session()?;
        check(until)?;
        Ok(proof)
    }

    fn atspi_owned_windows(
        &mut self,
        target: &WindowTarget,
        until: Instant,
    ) -> Result<(u32, Vec<u32>), Error> {
        let window = self.validate(target)?;
        let clients = self.clients()?;
        let owned = inventory::owned_windows(clients, target.app.pid, |window| {
            check(until)?;
            self.owner(window)
        })?;
        // A lost peer must not downgrade a listed pair to an actionable
        // single-window observation, or vice versa. Require a new list first.
        if cfg!(feature = "next-native")
            && !self
                .atspi_inventory
                .get(&target.app.pid)
                .is_some_and(|listed| listed.same_members(&owned))
        {
            self.atspi_inventory.remove(&target.app.pid);
            return Err(unproven());
        }
        Ok((window, owned))
    }

    fn atspi_root(
        &mut self,
        connection: &Connection,
        target: &WindowTarget,
        until: Instant,
    ) -> Result<Binding<Node>, Error> {
        let (window, owned) = self.atspi_owned_windows(target, until)?;
        let pair = cfg!(feature = "next-native") && owned.len() == 2 && owned.contains(&window);
        if (!pair && owned != [window])
            || self
                .conn
                .get_window_attributes(window)
                .map_err(failed)?
                .reply()
                .map_err(failed)?
                .map_state
                != MapState::VIEWABLE
        {
            return Err(unproven());
        }
        let registry = (
            "org.a11y.atspi.Registry".into(),
            OwnedObjectPath::try_from(ROOT).map_err(failed)?,
        );
        let apps = children(connection, &registry).map_err(|_| unavailable())?;
        if apps.len() > MAX_NODES {
            return Err(unproven());
        }
        let dbus = Proxy::new(
            connection,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )
        .map_err(|_| unavailable())?;
        let mut matching = None;
        for app in apps {
            check(until)?;
            if !app.0.starts_with(':') {
                if pair {
                    return Err(unproven());
                }
                continue;
            }
            let pid: zbus::Result<u32> =
                dbus.call("GetConnectionUnixProcessID", &(app.0.as_str(),));
            if pid.map_err(|_| unproven())? == target.app.pid && matching.replace(app).is_some() {
                return Err(unproven());
            }
        }
        let app = matching.ok_or_else(|| {
            diagnostic(
                "atspi_app_not_found",
                "No matching application on this accessibility bus",
            )
        })?;
        let mut roots = children(connection, &app).map_err(|_| unproven())?;
        if pair {
            return self.paired_roots(connection, target, app, owned, roots, until);
        }
        if roots.len() != 1 || roots[0].0 != app.0 {
            return Err(unproven());
        }
        let root = roots.remove(0);
        let role: u32 = proxy(connection, &root, ACCESSIBLE)?
            .call("GetRole", &())
            .map_err(failed)?;
        let flags = state(connection, &root)?;
        if !matches!(role, FRAME | DIALOG | WINDOW) || !has(flags, SHOWING) || !has(flags, VISIBLE)
        {
            return Err(unproven());
        }
        let mut title = self.property(window, "_NET_WM_NAME")?;
        if title.value.is_empty() {
            title = self.property(window, "WM_NAME")?;
        }
        let title = std::str::from_utf8(&title.value).map_err(|_| unproven())?;
        if title.is_empty() || title != name(connection, &root).map_err(|_| unproven())? {
            return Err(unproven());
        }
        let interfaces: Vec<String> = proxy(connection, &root, ACCESSIBLE)?
            .call("GetInterfaces", &())
            .map_err(|_| missing_interface())?;
        if !interfaces.iter().any(|v| v == "org.a11y.atspi.Component") {
            return Err(missing_interface());
        }
        let extents: (i32, i32, i32, i32) = proxy(connection, &root, "org.a11y.atspi.Component")?
            .call("GetExtents", &(0u32,))
            .map_err(|_| unproven())?;
        let bounds_match = |bounds: Bounds| {
            extents
                == (
                    bounds.x.into(),
                    bounds.y.into(),
                    bounds.w.into(),
                    bounds.h.into(),
                )
        };
        if !bounds_match(self.bounds(window)?) && !bounds_match(self.bounds(self.frame(window)?)?) {
            return Err(unproven());
        }
        self.validate(target)?;
        check(until)?;
        Ok(Binding::Single(root))
    }

    pub(super) fn observe_atspi(
        &mut self,
        request: &Value,
        until: Instant,
    ) -> Result<Value, Error> {
        let target = parse_target(&request["target"])?;
        let query = &request["query"];
        if query["scope"]["kind"] != "window" {
            return Err(Error::UnsupportedCapability);
        }
        let limit = usize::try_from(number(query, "limit")?)
            .map_err(failed)?
            .clamp(1, 128);
        let needle = query["text"].as_str().map(str::to_lowercase);
        let role = query["role"].as_str();
        let connection = bus()?;
        let binding = self.atspi_root(&connection, &target, until)?;
        let root = binding.root();
        let paired = !binding.single_window();
        let descendants = children(&connection, root)?;
        if paired && descendants.len() > MAX_NODES {
            return Err(unproven());
        }
        let mut queue: VecDeque<_> = descendants
            .into_iter()
            .map(|node| (node, paired.then(|| root.clone())))
            .collect();
        let mut visited = HashSet::new();
        let mut elements = Vec::new();
        let mut rows = Vec::new();
        let mut gap = None;
        while let Some((node, expected_parent)) = queue.pop_front() {
            check(until)?;
            if visited.len() == MAX_NODES || queue.len() >= MAX_NODES {
                gap = Some("node_limit");
                break;
            }
            if node.0 != root.0 || !visited.insert(node.clone()) {
                if paired {
                    return Err(unproven());
                }
                gap = Some("unproven_descendant");
                continue;
            }
            if let Some(expected) = expected_parent {
                let actual = parent(&connection, &node).map_err(|_| unproven())?;
                if !binding.accepts_child(&node, &expected, &actual) {
                    return Err(unproven());
                }
            }
            let (data, children) = match metadata(&connection, &node)
                .and_then(|data| children(&connection, &node).map(|children| (data, children)))
            {
                Ok(result) => result,
                Err(_) => {
                    gap = Some("native_read_gap");
                    continue;
                }
            };
            if paired && children.len() > MAX_NODES.saturating_sub(queue.len()) {
                return Err(unproven());
            }
            queue.extend(
                children
                    .into_iter()
                    .map(|child| (child, paired.then(|| node.clone()))),
            );
            let Some(data) = data else { continue };
            let role_name = data.role_name();
            let label = if data.name.is_empty() {
                role_name.to_owned()
            } else {
                format!("{role_name} {}", data.name)
            };
            if role.is_some_and(|role| !role.eq_ignore_ascii_case(role_name))
                || needle.as_ref().is_some_and(|needle| {
                    !crate::backends::text_page::matches_fields(&label, &data.name, "", needle)
                })
            {
                continue;
            }
            if rows.len() == limit {
                gap = Some("element_limit");
                break;
            }
            let actions = if paired { vec![] } else { data.actions() };
            rows.push(
                json!({"id":elements.len() as u64 + 1,"label":label,"role":role_name,
                "name":data.name,"enabled":data.enabled,"focused":data.focused,"actions":actions}),
            );
            elements.push(Observed {
                node,
                metadata: data,
                revision: None,
            });
        }
        if paired {
            for item in &elements {
                is_descendant(&connection, &item.node, root, until)?;
            }
        }
        if self.atspi_root(&connection, &target, until)? != binding {
            return Err(Error::TargetChanged);
        }
        // A new semantic query replaces only this window's prior semantic binding.
        self.semantics.retain(|_, query| query.target != target);
        if self.semantics.len() >= 32 {
            return Err(failed("AT-SPI binding budget exhausted"));
        }
        let token = uuid::Uuid::new_v4().to_string();
        self.semantics.insert(
            token.clone(),
            Query {
                target: target.clone(),
                connection,
                root: binding,
                expires: Instant::now() + Duration::from_secs(15),
                elements,
            },
        );
        Ok(
            json!({"target":target_json(&target),"binding":token,"elements":rows,
            "discovery":{"has_more":false,"complete":gap.is_none(),"reason":gap,"visited":visited.len()}}),
        )
    }

    fn verify_query_root(&mut self, query: &Query, until: Instant) -> Result<(), Error> {
        match self.atspi_root(&query.connection, &query.target, until) {
            Ok(current) if current == query.root => Ok(()),
            Ok(_) => Err(Error::StaleObservation),
            // Unlike an initial look, a text page belongs to an already
            // proven pair. Losing either proof invalidates the old binding.
            Err(Error::NativeFailure { code, .. })
                if !query.root.single_window() && code == "atspi_window_unproven" =>
            {
                Err(Error::StaleObservation)
            }
            Err(error) => Err(error),
        }
    }

    fn verify_element(
        &mut self,
        target: &WindowTarget,
        query: &Query,
        element: usize,
        until: Instant,
    ) -> Result<Metadata, Error> {
        if *target != query.target || query.expires <= Instant::now() {
            return Err(Error::StaleObservation);
        }
        let observed = query.elements.get(element).ok_or(Error::ElementNotFound)?;
        self.verify_query_root(query, until)?;
        is_descendant(&query.connection, &observed.node, query.root.root(), until)
            .map_err(|_| Error::StaleObservation)?;
        let current = metadata(&query.connection, &observed.node)
            .map_err(|_| Error::StaleObservation)?
            .ok_or(Error::StaleObservation)?;
        if current.role != observed.metadata.role || current.name != observed.metadata.name {
            return Err(Error::StaleObservation);
        }
        Ok(current)
    }

    pub(super) fn read_atspi_text(
        &mut self,
        request: &Value,
        until: Instant,
    ) -> Result<Value, Error> {
        let target = parse_target(&request["target"])?;
        let token = string(request, "binding")?.to_owned();
        let element = element_index(request)?;
        let mut query = self
            .semantics
            .remove(&token)
            .ok_or(Error::StaleObservation)?;
        let result = (|| {
            let current = self.verify_element(&target, &query, element, until)?;
            // Password text is forbidden even if the toolkit exposes Text.
            if current.role == PASSWORD_TEXT {
                return Err(Error::UnsupportedCapability);
            }
            if !current.text {
                return Err(missing_interface());
            }
            let value = text(&query.connection, &query.elements[element].node)?;
            if !self.verify_element(&target, &query, element, until)?.text {
                return Err(Error::StaleObservation);
            }
            // The final descendant and metadata calls can themselves block
            // while either window changes. Reconfirm both before publishing
            // any text, including a continued page.
            if !query.root.single_window() {
                self.verify_query_root(&query, until)?;
            }
            let observed = &mut query.elements[element];
            let revision: [u8; 32] = Sha256::digest(value.as_bytes()).into();
            if observed
                .revision
                .is_some_and(|previous| previous != revision)
            {
                return Err(Error::StaleObservation);
            }
            observed.revision = Some(revision);
            let offset = u32::try_from(number(request, "offset")?).map_err(failed)?;
            let limit = u32::try_from(number(request, "limit")?).map_err(failed)?;
            let page = crate::backends::text_page::page(&value, offset, limit)?;
            Ok(
                json!({"target":target_json(&target),"text":page.text,"offset":page.offset,
                "next_offset":page.next_offset,"total_length":page.total_length,"unit":"utf16"}),
            )
        })();
        if result.is_ok()
            || matches!(&result, Err(Error::UnsupportedCapability))
            || matches!(&result, Err(Error::NativeFailure { code, .. }) if code == "invalid_text_range" || code=="atspi_interface_unavailable")
        {
            self.semantics.insert(token, query);
        }
        result
    }

    pub(super) fn action_atspi(&mut self, request: &Value, until: Instant) -> Value {
        let mut sent = false;
        let result = (|| {
            let target = parse_target(&request["target"])?;
            let element = element_index(request)?;
            let query = self
                .semantics
                .remove(string(request, "binding")?)
                .ok_or(Error::StaleObservation)?;
            if !query.root.single_window() {
                return Err(Error::UnsupportedCapability);
            }
            let operation = string(request, "operation")?;
            let _lease = Lease::acquire(until)?;
            let current = self.verify_element(&target, &query, element, until)?;
            let node = &query.elements[element].node;
            if !current.actions().contains(&operation)
                || !query.elements[element]
                    .metadata
                    .actions()
                    .contains(&operation)
            {
                return Err(missing_interface());
            }
            // Metadata crosses multiple D-Bus calls. Do not trust the
            // ancestry and window inventory from before those calls.
            is_descendant(&query.connection, node, query.root.root(), until)
                .map_err(|_| Error::StaleObservation)?;
            let (window, owned) = self.atspi_owned_windows(&target, until)?;
            if owned != [window] || query.expires <= Instant::now() {
                return Err(Error::StaleObservation);
            }
            self.check_session()?;
            let _mutation = worker::begin(until)?;
            let (accepted, requested_value) = if operation == "press" {
                let proxy = proxy(&query.connection, node, ACTION)?;
                sent = true;
                (
                    proxy
                        .call::<_, _, bool>("DoAction", &(0i32,))
                        .map_err(failed)?,
                    None,
                )
            } else {
                let value = string(request, "value")?;
                if !input_sequence::valid_text(value, true) {
                    return Err(Error::InvalidObservation);
                }
                let proxy = proxy(&query.connection, node, EDITABLE_TEXT)?;
                sent = true;
                (
                    proxy
                        .call::<_, _, bool>("SetTextContents", &(value,))
                        .map_err(failed)?,
                    Some(value),
                )
            };
            drop(_mutation);
            if !accepted {
                return Err(failed("AT-SPI did not acknowledge the requested action"));
            }
            let mut reply = json!({"dispatch":"dispatched","evidence":"unverified"});
            if let Some(value) = requested_value {
                let readback = self
                    .verify_element(&target, &query, element, until)
                    .and_then(|current| {
                        if current.text {
                            text(&query.connection, node)
                        } else {
                            Err(Error::UnsupportedCapability)
                        }
                    });
                let matches = readback.ok().and_then(|actual| {
                    self.verify_element(&target, &query, element, until).ok()?;
                    Some(actual == value)
                });
                match crate::backends::error_wire::value_postcondition(matches) {
                    Ok(Some(condition)) => reply["postcondition"] = json!(condition),
                    Ok(None) => (),
                    Err(error) => {
                        reply = error_reply(error, true);
                        reply["dispatch"] = json!("dispatched");
                        reply["evidence"] = json!("mismatch");
                    }
                }
            }
            Ok(reply)
        })();
        result.unwrap_or_else(|error| {
            let mut reply = error_reply(error, true);
            if sent {
                reply["dispatch"] = json!("unknown");
            }
            reply
        })
    }

    pub(super) fn retire_atspi(&mut self) {
        // A known change, even if subsequently reversed, ends an old pair.
        // Never resurrect its text continuation from a later matching list.
        self.semantics.retain(|_, query| {
            query.expires > Instant::now()
                && (!cfg!(feature = "next-native")
                    || query.root.still_listed(
                        self.atspi_inventory.get(&query.target.app.pid),
                        query.target.native_id,
                    ))
        });
    }
}

fn element_index(request: &Value) -> Result<usize, Error> {
    let id = number(request, "element")?
        .checked_sub(1)
        .ok_or(Error::ElementNotFound)?;
    usize::try_from(id).map_err(|_| Error::ElementNotFound)
}
