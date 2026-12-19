#!/usr/bin/env python3
"""Real GTK 3 AT-SPI and MCP test in an owned X11 display and D-Bus session."""
import argparse
import faulthandler
import hashlib
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

import linux_x11_probe as x11


STARTUP_SECONDS = 8


def fixture(state_file, ready_fd):
    os.set_inheritable(ready_fd, False)
    faulthandler.enable()
    faulthandler.dump_traceback_later(STARTUP_SECONDS - 1)
    print("importing GTK", flush=True)
    import gi
    gi.require_version("Gtk", "3.0")
    from gi.repository import GLib, Gtk

    print("creating GTK window", flush=True)
    title = "DTW owned AT-SPI fixture"
    window = Gtk.Window(title=title, default_width=470, default_height=280)
    layout = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
    entry = Gtk.Entry()
    entry.set_text("A😀BC")
    entry.get_accessible().set_name("Fixture entry")
    password = Gtk.Entry(visibility=False)
    password.set_text("owned-test-password")
    password.get_accessible().set_name("Fixture password")
    increment = Gtk.Button(label="Increment fixture")
    other_window = Gtk.Button(label="Open another fixture window")
    state = {"clicks": 0, "multi_window": False}
    second = None

    def save(*_):
        temp = state_file.with_suffix(".tmp")
        temp.write_text(json.dumps({**state, "value": entry.get_text()}))
        temp.replace(state_file)

    def click(*_):
        state["clicks"] += 1
        save()

    def open_window(*_):
        nonlocal second
        second = Gtk.Window(title="DTW owned AT-SPI peer", default_width=180, default_height=100)
        second.move(20, 40)
        second.show_all()
        state["multi_window"] = True
        save()

    for widget in (entry, password, increment, other_window):
        layout.pack_start(widget, False, False, 0)
    window.add(layout)
    entry.connect("changed", save)
    increment.connect("clicked", click)
    other_window.connect("clicked", open_window)

    def ready():
        save()
        print("mapped and dispatching", flush=True)
        faulthandler.cancel_dump_traceback_later()
        os.write(ready_fd, b"R")
        os.close(ready_fd)
        return GLib.SOURCE_REMOVE

    def mapped(widget, _event):
        widget.disconnect(handler)
        GLib.idle_add(ready)

    handler = window.connect("map-event", mapped)
    print("showing GTK window", flush=True)
    window.show_all()
    print("entering main loop", flush=True)
    GLib.MainLoop().run()


def start_fixture(owned, command, env, log, timeout=STARTUP_SECONDS):
    # Only this launch can signal readiness. State snapshots may also be
    # published by changed handlers before the event loop is operational.
    reader, writer = os.pipe()
    with os.fdopen(reader, "rb") as receive:
        with os.fdopen(writer, "wb"):
            process = owned.start([*command, "--ready-fd", str(writer)], env,
                                  pass_fds=(writer,), stdout=log, stderr=subprocess.STDOUT)
        print(f"waiting for GTK fixture pid={process.pid}", file=log, flush=True)
        if select.select([receive], [], [], timeout)[0]:
            if receive.read(1) == b"R" and process.poll() is None:
                return process
            reason = "readiness channel closed or invalid"
        else:
            reason = "startup timeout"
        status = process.poll()
        detail = "alive" if status is None else f"exit={status}"
        message = f"GTK fixture pid={process.pid} {detail}: {reason} (see fixture.log)"
        print(message, file=log, flush=True)
        raise RuntimeError(message)


def poll(read, predicate, description):
    until = time.monotonic() + 8
    while time.monotonic() < until:
        value = read()
        if predicate(value):
            return value
        time.sleep(.1)
    raise RuntimeError(f"Timed out waiting for {description}")


def dbus(env, address, destination, path, method, *arguments):
    connection = ["--address", address] if address else ["--session"]
    return x11.command(["gdbus", "call", *connection, "-d", destination, "-o", path,
                        "-m", method, *arguments], env, timeout=5)


def acceptance(binary, output, root):
    env = os.environ.copy()
    owned = x11.Children()
    logs = []

    def log(name):
        stream = (output / name).open("w")
        logs.append(stream)
        return stream

    try:
        env["DISPLAY"] = x11.start_xvfb(owned, env, log("xvfb.log"))
        # The private bus was started before Xvfb chose its display. D-Bus-activated
        # helpers need the same display as the private X11 session.
        activation = x11.command(["dbus-update-activation-environment", "DISPLAY"], env)
        if activation["status"] != 0:
            raise RuntimeError(f"Could not set the private bus display: {activation}")
        # Fedora can deny dbus-daemon's direct activation of the launcher
        # outside systemd. Own the helper on this private bus like registryd.
        helpers = "/usr/libexec:/usr/lib/at-spi2-core:/usr/libexec/at-spi2-core"
        launcher = shutil.which("at-spi-bus-launcher", path=helpers)
        if launcher:
            owned.start([launcher], env, stdout=log("bus-launcher.log"), stderr=subprocess.STDOUT)
            poll(lambda: dbus(env, None, "org.freedesktop.DBus", "/org/freedesktop/DBus",
                              "org.freedesktop.DBus.NameHasOwner", "org.a11y.Bus"),
                 lambda data: data["status"] == 0 and "true" in data["stdout"], "private AT-SPI bus")
        wm_name = x11.start_ewmh_wm(owned, env, log, need_dbus=False)
        x11.emit("display", display=env["DISPLAY"], wm=wm_name, toolkit="GTK 3")
        poll(lambda: x11.command(["xprop", "-root", "_NET_SUPPORTING_WM_CHECK"], env),
             lambda data: data["status"] == 0 and "window id #" in data["stdout"], "EWMH window manager")
        address_reply = dbus(env, None, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus.GetAddress")
        if address_reply["status"] != 0:
            raise RuntimeError(address_reply)
        address = address_reply["stdout"].split("'")[1]
        if not address.startswith(f"unix:path={env['XDG_RUNTIME_DIR']}/"):
            raise RuntimeError("accessibility bus is outside the owned runtime")
        env["AT_SPI_BUS_ADDRESS"] = address
        # Fedora's accessibility bus expects systemd activation for the registry.
        # Run the real registry on the already-created private bus instead.
        registry = shutil.which("at-spi2-registryd", path=helpers)
        if not registry:
            raise RuntimeError("installed at-spi2-registryd not found")
        owned.start([registry], env, stdout=log("registry.log"), stderr=subprocess.STDOUT)
        poll(lambda: dbus(env, address, "org.freedesktop.DBus", "/org/freedesktop/DBus",
                          "org.freedesktop.DBus.NameHasOwner", "org.a11y.atspi.Registry"),
             lambda data: data["status"] == 0 and "true" in data["stdout"], "native registry")
        # Probe the root object after ownership to avoid racing bus activation.
        def registry_children():
            return dbus(env, address, "org.a11y.atspi.Registry", "/org/a11y/atspi/accessible/root",
                        "org.a11y.atspi.Accessible.GetChildren")

        poll(registry_children, lambda data: data["status"] == 0, "registry root")
        executable = root / ("DtwGtkFixture" + uuid.uuid4().hex)
        shutil.copy2(sys.executable, executable)
        state = output / "fixture.json"
        command = [str(executable), str(Path(__file__).resolve()), "--fixture", str(state)]
        process = start_fixture(owned, command, env, log("fixture.log"))
        poll(lambda: x11.command(["xprop", "-root", "_NET_CLIENT_LIST"], env),
             lambda data: data["status"] == 0 and "0x" in data["stdout"], "managed GTK window")
        poll(registry_children,
             lambda data: data["status"] == 0 and "objectpath" in data["stdout"], "AT-SPI registration")
        x11.emit("fixture", pid=process.pid, binary=str(executable))
        client = x11.connect(binary, env, owned, log, output, "atspi")
        apps = client.tool("apps", {"query": executable.name, "state": "running"})["structuredContent"]["apps"]
        if [app["app"] for app in apps] != [str(executable)]:
            raise RuntimeError("owned executable not uniquely discovered")

        def execute(source, **kwargs):
            return client.tool("exec", {"app": str(executable), "source": source}, **kwargs)["structuredContent"]

        view = execute("await app.look({full:true});")["view"]
        if view["semantics"]["complete"] is not True:
            raise RuntimeError(f"AT-SPI window identity or discovery unproven: {view}")
        elements = {row.get("name"): row for row in view["elements"]}
        if elements["Fixture entry"]["role"] != "text_field" or "setValue" not in elements["Fixture entry"]["actions"]:
            raise RuntimeError(f"editable semantic receiver unproven: {elements}")
        if "press" not in elements["Increment fixture"]["actions"]:
            raise RuntimeError(f"native press receiver unproven: {elements}")

        entry = json.dumps(elements["Fixture entry"]["id"])
        protected = json.dumps(elements["Fixture password"]["id"])
        pages = execute(f"const a=await app.readText({{target:{entry},limit:2}});"
                        f"const b=await app.readText({{target:{entry},offset:a.next_offset,limit:2}});"
                        f"const c=await app.readText({{target:{entry},offset:b.next_offset,limit:2}});"
                        "return [a,b,c];")["result"]
        if [(p["text"], p["offset"], p["next_offset"], p["total_length"], p["unit"]) for p in pages] != [
            ("A", 0, 1, 5, "utf16"), ("😀", 1, 3, 5, "utf16"), ("BC", 3, None, 5, "utf16")]:
            raise RuntimeError(f"unexpected UTF-16 pages: {pages}")
        execute(f"await app.readText({{target:{entry},offset:2,limit:2}});", error_code="invalid_text_range")
        execute(f"await app.readText({{target:{protected}}});", error_code="unsupported_capability")
        # Verify caret insertion independently of the native setter.
        def keymap():
            return subprocess.check_output(["xmodmap", "-pke"], env=env)

        before = keymap()
        # Only on this probe's private Xvfb. Occupy all candidate rows to
        # prove that even the ASCII prefix is withheld when planning fails.
        empty = [line.split()[1].decode() for line in before.splitlines()
                 if len(line.split()) == 3 and int(line.split()[1]) > 8]
        if not empty:
            raise RuntimeError("fixture X server has no spare keycodes")

        def fill(symbol):
            subprocess.run(["xmodmap", "-"], env=env, check=True, text=True,
                           input="".join(f"keycode {code} = {symbol}\n" for code in empty))

        try:
            fill("U8888")
            rejected = execute('await app.typeText("abc中文");', error_code="keyboard_mapping_unsupported")
            if rejected["effects"]["dispatch"] != {"not_dispatched": 1}:
                raise RuntimeError(f"unexpected dispatch for exhausted keymap: {rejected}")
        finally:
            fill("")
        if keymap() != before or json.loads(state.read_text())["value"] != "A😀BC":
            raise RuntimeError("exhaustion changed the map or inserted a prefix")
        token = "中文中A" + "".join(chr(0x4e00 + i) for i in range(40))
        execute('await app.keypress("HOME");await app.keypress("RIGHT");')
        execute(f"await app.typeText({json.dumps(token)});")
        if keymap() != before:
            raise RuntimeError("temporary Unicode mapping leaked")
        poll(lambda: json.loads(state.read_text())["value"],
             lambda value: value == "A" + token + "😀BC", "Unicode insertion and batch order")
        setter = execute("await app.setValue({selector:{role:'text_field',text:'Fixture entry'},value:'Native SET 😀'});")
        if not any(ack["confirmed"] == "element_value_set" for ack in setter["effects"].get("acknowledgements", [])):
            raise RuntimeError(f"native setValue readback did not confirm: {setter}")
        readback = execute("const view=await app.look({role:'text_field',text:'Fixture entry'});"
                           "if (!view.semantics.complete || view.elements.length !== 1) return null;"
                           "return await app.readText({target:view.elements[0].id});").get("result")
        if readback is None or readback["text"] != "Native SET 😀" or readback["next_offset"] is not None:
            raise RuntimeError(f"post-edit readText did not confirm the replacement: {readback}")
        execute("await app.click({selector:{role:'button',text:'Increment fixture'}});")
        actual = poll(lambda: json.loads(state.read_text()),
                      lambda value: value == {"clicks": 1, "value": "Native SET 😀", "multi_window": False},
                      "independent press and text effects")
        x11.emit("verified_effects", **actual)
        execute("await app.click({selector:{role:'button',text:'Open another fixture window'}});")
        poll(lambda: json.loads(state.read_text()), lambda value: value["multi_window"], "second owned window")
        poll(lambda: x11.command(["xprop", "-root", "_NET_CLIENT_LIST"], env),
             lambda data: data["status"] == 0 and data["stdout"].count("0x") == 2,
             "second managed GTK window")
        view = execute("await app.look({full:true});")["view"]
        if len(view["windows"]) != 2 or view["elements"] or view["semantics"]["reason"] != "atspi_window_unproven":
            raise RuntimeError(f"multi-window semantics did not fail closed: {view}")
        x11.finish(client)
        x11.emit("pass", multi_window_semantics="atspi_window_unproven", password_text="unsupported_capability")
    finally:
        owned.close()
        for stream in logs:
            stream.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ready-fd", type=int, help=argparse.SUPPRESS)
    parser.add_argument("--fixture", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--private", type=Path, help=argparse.SUPPRESS)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.fixture:
        fixture(args.fixture, args.ready_fd)
        return 0
    if not args.binary or not args.output:
        parser.error("--binary and --output are required")
    binary, output = args.binary.resolve(strict=True), args.output.resolve()
    if args.private:
        if (os.environ.get("XDG_RUNTIME_DIR") != str(args.private / "runtime")
                or "DISPLAY" in os.environ or "WAYLAND_DISPLAY" in os.environ
                or not os.environ.get("DBUS_SESSION_BUS_ADDRESS")):
            parser.error("private mode requires the isolated launcher")
        acceptance(binary, output, args.private)
        return 0
    output.mkdir(mode=0o700, parents=True, exist_ok=False)
    with binary.open("rb") as stream:
        x11.emit("candidate", sha256=hashlib.file_digest(stream, "sha256").hexdigest(), path=str(binary))
    with tempfile.TemporaryDirectory(prefix="dtw-atspi-") as directory:
        root = Path(directory)
        (root / "runtime").mkdir(mode=0o700)
        env = os.environ.copy()
        for key in ("DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "AT_SPI_BUS_ADDRESS", "XAUTHORITY", "SESSION_MANAGER", "XDG_SESSION_ID"):
            env.pop(key, None)
        env.update(XDG_RUNTIME_DIR=str(root / "runtime"), XDG_CONFIG_HOME=str(root / "config"),
                   XDG_CACHE_HOME=str(root / "cache"), XDG_DATA_HOME=str(root / "data"),
                   XDG_SESSION_TYPE="x11", GDK_BACKEND="x11", GTK_USE_PORTAL="0", GTK_A11Y="atspi",
                   GSETTINGS_BACKEND="memory", GIO_USE_VFS="local", QT_QPA_PLATFORM="xcb", KWIN_COMPOSE="N")
        return subprocess.run(["dbus-run-session", "--", sys.executable, str(Path(__file__).resolve()),
                               "--private", directory, "--binary", str(binary), "--output", str(output)],
                              env=env, timeout=120).returncode


if __name__ == "__main__":
    raise SystemExit(main())
