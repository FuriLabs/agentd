#!/usr/bin/env python3
"""Interactive D-Bus client and interface reference for agentd.

Requires python3-dbus and python3-gi.
"""

import argparse
import fcntl
import getpass
import itertools
import os
import shlex
import shutil
import sys
import warnings
from typing import NamedTuple

import dbus
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib


# D-Bus contract

SERVICE = "io.furios.Agentd"

ROOT_PATH = "/io/furios/Agentd"
PROVIDER_PATH = "/io/furios/Agentd/Provider"
TOOL_PATH = "/io/furios/Agentd/Tool"

AGENT_IFACE = "io.furios.Agentd"
PROVIDER_IFACE = "io.furios.Agentd.Provider"
TOOL_IFACE = "io.furios.Agentd.Tool"
CHAT_IFACE = "io.furios.Agentd.Chat"
PROPS_IFACE = "org.freedesktop.DBus.Properties"

KEY_SEALS = fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW | fcntl.F_SEAL_SHRINK
MAX_KEY_BYTES = 4096
MAX_TRANSFER_BYTES = 8 * 1024 * 1024
CONTEXT_SCOPES = frozenset({"turn", "session", "persistent"})


class PendingApproval(NamedTuple):
    run_id: str
    call_id: int
    number: int


# Linux file-descriptor helpers

def make_sealed_memfd(name, data):
    fd = os.memfd_create(name, os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
    try:
        view = memoryview(data)
        written = 0
        while written < len(view):
            written += os.write(fd, view[written:])
        os.lseek(fd, 0, os.SEEK_SET)
        fcntl.fcntl(fd, fcntl.F_ADD_SEALS, KEY_SEALS)
        return fd
    except Exception:
        os.close(fd)
        raise


def prompt_sealed_api_key(prompt):
    with warnings.catch_warnings():
        warnings.simplefilter("error", getpass.GetPassWarning)
        key = getpass.getpass(prompt)

    raw = key.encode("utf-8")
    if not raw or len(raw) > MAX_KEY_BYTES or not key.isascii() or not key.isprintable() or " " in key:
        raise ValueError("Expected a non-empty ASCII API key without spaces (max 4096 bytes).")
    return make_sealed_memfd("agentd-api-key", raw)


def open_directory_fd(path):
    expanded = os.path.expanduser(path)
    return os.open(expanded, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)


def read_file_to_sealed_memfd(path):
    expanded = os.path.expanduser(path)
    with open(expanded, "rb") as handle:
        data = handle.read(MAX_TRANSFER_BYTES + 1)
    if len(data) > MAX_TRANSFER_BYTES:
        raise ValueError(f"File exceeds {MAX_TRANSFER_BYTES // (1024 * 1024)} MiB transfer limit.")
    return make_sealed_memfd("agentd-history-import", data)


def write_unix_fd_to_new_file(unix_fd, path):
    expanded = os.path.expanduser(path)
    src_fd = unix_fd.take()
    try:
        dst_fd = os.open(expanded, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC, 0o600)
        with os.fdopen(src_fd, "rb") as src, os.fdopen(dst_fd, "wb") as dst:
            src_fd = -1
            shutil.copyfileobj(src, dst)
    finally:
        if src_fd >= 0:
            os.close(src_fd)


# Parsing and terminal output helpers

def split_first_arg(text):
    """Extract the first argument (supporting quotes for paths with spaces) and the raw remainder."""
    stripped = text.lstrip()
    if not stripped:
        return "", ""
    if stripped[0] in ("'", '"'):
        quote = stripped[0]
        end = stripped.find(quote, 1)
        if end == -1:
            raise ValueError("Unclosed quote in argument.")
        return stripped[1:end], stripped[end + 1:].strip()
    first, _, rest = stripped.partition(" ")
    return first, rest.strip()


def parse_single_path(args, usage, required=True):
    path, extra = split_first_arg(args)
    if extra or (required and not path):
        raise ValueError(f"Usage: {usage}")
    return path or None


def require_chat(state):
    chat_id = state["current_chat_id"]
    if not chat_id or chat_id not in state["chats"]:
        raise ValueError("No active chat. Use /new or /open first.")
    return state["chats"][chat_id]


def pick_account(state, index_text):
    if not state["accounts"]:
        state["accounts"] = fetch_providers(state)
    try:
        index = int(index_text)
    except ValueError as err:
        raise ValueError("Expected a provider number from /providers.") from err
    if index < 1 or index > len(state["accounts"]):
        raise ValueError(f"Provider #{index} not found. Run /providers to refresh.")
    return state["accounts"][index - 1]


def show_prompt(state):
    if not sys.stdout.isatty():
        return
    chat_id = state["current_chat_id"]
    label = chat_id[:8] if chat_id else "no-chat"
    chat = state["chats"].get(chat_id) if chat_id else None
    busy = " *" if chat and chat["run_id"] else ""
    sys.stdout.write(f"\r[{label}{busy}]> ")
    sys.stdout.flush()


def emit_line(state, text):
    prefix = "\r\033[K" if sys.stdout.isatty() else ""
    sys.stdout.write(f"{prefix}{text}\n")
    sys.stdout.flush()
    show_prompt(state)


def trace_event(state, label, detail):
    if state["trace"]:
        emit_line(state, f"[trace] {label}: {detail}")


def format_dbus_error(err):
    name = err.get_dbus_name() if hasattr(err, "get_dbus_name") else ""
    if name == "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired":
        return "Use /share on to share this chat's history and retained context, or /new to start fresh."
    msg = err.get_dbus_message() if hasattr(err, "get_dbus_message") else str(err)
    return f"{name}: {msg}" if name else msg


# D-Bus proxy and signal wiring

def connect_daemon(bus):
    root_obj = bus.get_object(SERVICE, ROOT_PATH)
    provider_obj = bus.get_object(SERVICE, PROVIDER_PATH)
    tool_obj = bus.get_object(SERVICE, TOOL_PATH)
    return {
        "agent": dbus.Interface(root_obj, AGENT_IFACE),
        "agent_props": dbus.Interface(root_obj, PROPS_IFACE),
        "providers": dbus.Interface(provider_obj, PROVIDER_IFACE),
        "tools": dbus.Interface(tool_obj, TOOL_IFACE),
    }


def fetch_providers(state):
    rows = state["daemon"]["providers"].ListProviders()
    return [(str(endpoint), str(profile)) for endpoint, profile in rows]


def attach_chat(bus, path, state):
    obj = bus.get_object(SERVICE, path)
    api = dbus.Interface(obj, CHAT_IFACE)
    props = dbus.Interface(obj, PROPS_IFACE)
    chat_id = str(props.Get(CHAT_IFACE, "Id"))

    chat = {
        "id": chat_id,
        "path": str(path),
        "api": api,
        "props": props,
        "signals": [],
        "share_history": False,
        "steps": 5,
        "next_context": [],
        "run_id": None,
        "last_run_id": None,
        "pending_approval": None,
        "workspace": None,
        "streamed": False,
    }

    chat["signals"] = [
        api.connect_to_signal("MessageDelta", lambda rid, txt: on_message_delta(state, chat, str(rid), str(txt))),
        api.connect_to_signal("MessageReceived", lambda rid, msg: on_message_received(state, chat, str(rid), str(msg))),
        api.connect_to_signal("ToolRequested", lambda rid, cid, tool, args, timeout:
                              on_tool_requested(state, chat, str(rid), int(cid), str(tool), args, int(timeout))),
        api.connect_to_signal("ToolCompleted", lambda rid, cid, tool, ok, fields:
                              on_tool_completed(state, chat, str(rid), int(cid), str(tool), bool(ok), fields)),
        api.connect_to_signal("RunCompleted", lambda rid: on_run_completed(state, chat, str(rid))),
        api.connect_to_signal("RunFailed", lambda rid, err: on_run_failed(state, chat, str(rid), str(err))),
        api.connect_to_signal("RunCancelled", lambda rid: on_run_cancelled(state, chat, str(rid))),
        props.connect_to_signal("PropertiesChanged", lambda iface, changed, inv: on_properties_changed(state, chat, str(iface), changed, inv)),
    ]

    state["chats"][chat_id] = chat
    state["current_chat_id"] = chat_id
    return chat


def detach_chat(chat):
    for match in chat["signals"]:
        match.remove()
    chat["signals"].clear()


# Chat signal handlers (io.furios.Agentd.Chat)

def on_message_delta(state, chat, run_id, text):
    if chat["id"] != state["current_chat_id"]:
        return
    if not chat["streamed"]:
        if sys.stdout.isatty():
            sys.stdout.write("\r\033[K")
        chat["streamed"] = True
    sys.stdout.write(text)
    sys.stdout.flush()


def on_message_received(state, chat, run_id, message):
    trace_event(state, "MessageReceived", f"run={run_id} bytes={len(message)}")
    if chat["id"] == state["current_chat_id"] and not chat["streamed"] and message:
        emit_line(state, message)


def on_tool_requested(state, chat, run_id, call_id, tool, arguments, timeout):
    if chat["run_id"] != run_id:
        return
    if chat["streamed"]:
        sys.stdout.write("\n")
        chat["streamed"] = False

    trace_event(state, "ToolRequested", f"run={run_id} call={call_id}")
    label = chat["id"][:8]
    lines = [f"[{label} · {tool} #{call_id}]"]
    for key, value in arguments.items():
        if key == "programs":
            value = ", ".join(value)
        lines.append(f"  {key}: {str(value)!r}")

    if timeout:
        # Call IDs can repeat across chats. Never reuse a displayed decision number.
        number = next(state["approval_numbers"])
        chat["pending_approval"] = PendingApproval(run_id, call_id, number)
        select = f"/select {label} first, then " if chat["id"] != state["current_chat_id"] else ""
        lines.append(f"  workspace: {chat['workspace']!r}")
        lines.append(f"  -> {select}/approve {number} or /deny {number} within {timeout} seconds.")
    emit_line(state, "\n".join(lines))


def describe_result(tool, fields, success):
    if fields.get("uncertain"):
        return "outcome unknown; check the workspace before retrying"
    if tool == "which" and "requested" in fields:
        result = (f"{int(fields['count'])} of {int(fields['requested'])} programs found"
                  if success else "discovery failed")
        for inventory, error in fields.get("errors", {}).items():
            result += f" · {inventory}: {error}"
        return result
    if not success:
        return str(fields.get("error", "failed"))
    if "count" not in fields:
        return "ok"
    count = int(fields["count"])
    singular, plural = ("file", "files") if tool == "glob" else ("match", "matches")
    unit = singular if count == 1 else plural
    result = f"{count} {unit}"
    if not fields.get("complete"):
        reason = str(fields.get("reason", "unknown")).replace("_", " ")
        result += f" · partial ({reason})"
    return result


def on_tool_completed(state, chat, run_id, call_id, tool, success, fields):
    if chat["run_id"] != run_id:
        return
    pending = chat["pending_approval"]
    if pending and pending.run_id == run_id and pending.call_id == call_id:
        chat["pending_approval"] = None
    outcome = describe_result(tool, fields, success)
    emit_line(state, f"[{chat['id'][:8]} · {tool} #{call_id}] {outcome}")


def finish_run(state, chat, run_id, footer=None):
    if chat["streamed"]:
        sys.stdout.write("\n")
        chat["streamed"] = False
    chat["last_run_id"] = run_id
    if chat["run_id"] == run_id:
        chat["run_id"] = None
        chat["pending_approval"] = None
        chat["workspace"] = None
    if footer:
        emit_line(state, footer)
    else:
        show_prompt(state)


def on_run_completed(state, chat, run_id):
    trace_event(state, "RunCompleted", f"run={run_id}")
    finish_run(state, chat, run_id)


def on_run_failed(state, chat, run_id, error):
    finish_run(state, chat, run_id, f"[failed] {error}")


def on_run_cancelled(state, chat, run_id):
    finish_run(state, chat, run_id, "[cancelled]")


def on_properties_changed(state, chat, iface, changed, invalidated):
    if not state["trace"]:
        return
    pairs = ", ".join(f"{k}={v}" for k, v in changed.items())
    emit_line(state, f"[trace] PropertiesChanged({iface}): {pairs}")


# Commands: daemon and tools (io.furios.Agentd, io.furios.Agentd.Tool)

def cmd_info(state, args):
    props = state["daemon"]["agent_props"].GetAll(AGENT_IFACE)
    emit_line(
        state,
        f"agentd {props['Version']} | MaxChats={int(props['MaxChats'])} | MaxActiveRuns={int(props['MaxActiveRuns'])}",
    )


def cmd_tools(state, args):
    rows = state["daemon"]["tools"].ListTools()
    lines = [f"  {str(name):<8} {str(desc)}" for name, desc in rows]
    emit_line(state, "\n".join(lines) if lines else "No tools advertised.")


def cmd_trace(state, args):
    choice = args.strip().lower()
    if choice not in ("on", "off"):
        raise ValueError("Usage: /trace on|off")
    state["trace"] = choice == "on"
    emit_line(state, f"D-Bus signal/property trace is {choice}.")


def cmd_help(state, args):
    lines = ["Type any message to send Ask() to the current chat. Start with /providers and /use."]
    current_group = None
    for group, cmd, usage, desc, _, _ in COMMAND_TABLE:
        if group != current_group:
            lines.append(f"\n[{group}]")
            current_group = group
        lines.append(f"  {usage:<28} {desc}")
    emit_line(state, "\n".join(lines))


def cmd_quit(state, args):
    state["loop"].quit()


# Commands: providers and credentials (io.furios.Agentd.Provider)

def cmd_providers(state, args):
    state["accounts"] = fetch_providers(state)
    if not state["accounts"]:
        emit_line(state, "No saved provider credentials. Use /login URL PROFILE.")
        return
    lines = [f"  {i}. {endpoint} ({profile})" for i, (endpoint, profile) in enumerate(state["accounts"], 1)]
    emit_line(state, "\n".join(lines))


def cmd_has(state, args):
    parts = shlex.split(args)
    if len(parts) != 2:
        raise ValueError("Usage: /has URL PROFILE")
    exists = bool(state["daemon"]["providers"].HasCredential(parts[0], parts[1]))
    emit_line(state, f"HasCredential({parts[0]}, {parts[1]}) -> {exists}")


def cmd_login(state, args):
    parts = shlex.split(args)
    if len(parts) != 2:
        raise ValueError("Usage: /login URL PROFILE")
    endpoint, profile = parts
    fd = prompt_sealed_api_key(f"API key for {endpoint} ({profile}): ")
    try:
        ok = bool(state["daemon"]["providers"].StoreCredential(endpoint, profile, dbus.types.UnixFd(fd)))
    finally:
        os.close(fd)
    state["accounts"] = fetch_providers(state)
    emit_line(state, "Credential stored." if ok else "StoreCredential returned false.")


def cmd_update(state, args):
    endpoint, profile = pick_account(state, args.strip())
    cur_fd = prompt_sealed_api_key(f"Current key for {endpoint} ({profile}): ")
    new_fd = -1
    try:
        new_fd = prompt_sealed_api_key("Replacement key: ")
        ok = bool(
            state["daemon"]["providers"].UpdateCredential(
                endpoint, profile, dbus.types.UnixFd(cur_fd), dbus.types.UnixFd(new_fd)
            )
        )
    finally:
        os.close(cur_fd)
        if new_fd >= 0:
            os.close(new_fd)
    emit_line(state, "Credential updated." if ok else "UpdateCredential returned false.")


def cmd_remove(state, args):
    endpoint, profile = pick_account(state, args.strip())
    cur_fd = prompt_sealed_api_key(f"Current key for {endpoint} ({profile}): ")
    try:
        ok = bool(state["daemon"]["providers"].RemoveCredential(endpoint, profile, dbus.types.UnixFd(cur_fd)))
    finally:
        os.close(cur_fd)
    state["accounts"] = fetch_providers(state)
    emit_line(state, "Credential removed." if ok else "RemoveCredential returned false.")


def cmd_ping(state, args):
    endpoint, profile = pick_account(state, args.strip())
    res = state["daemon"]["providers"].PingProvider(endpoint, profile)
    emit_line(state, f"{endpoint} ({profile}): reachable={bool(res['reachable'])}, latency={int(res['latency_ms'])} ms")


def cmd_use(state, args):
    chat = require_chat(state)
    parts = shlex.split(args)
    if len(parts) != 2:
        raise ValueError("Usage: /use N MODEL")
    endpoint, profile = pick_account(state, parts[0])
    model = parts[1]
    if not bool(chat["api"].SwitchProvider(endpoint, profile)):
        raise ValueError("SwitchProvider returned false.")
    chat["props"].Set(CHAT_IFACE, "AgentModel", dbus.String(model))
    emit_line(state, f"Using {endpoint} ({profile}) with model '{model}'.")


def cmd_model(state, args):
    chat = require_chat(state)
    model = args.strip()
    if not model:
        raise ValueError("Usage: /model MODEL")
    chat["props"].Set(CHAT_IFACE, "AgentModel", dbus.String(model))
    emit_line(state, f"Model set to '{model}'.")


# Commands: chat lifecycle and history (io.furios.Agentd, io.furios.Agentd.Chat)

def create_or_open_chat(state, chat_id=None, directory=None):
    fd = open_directory_fd(directory) if directory else -1
    try:
        fd_list = dbus.Array([dbus.types.UnixFd(fd)] if fd >= 0 else [], signature="h")
        if chat_id is None:
            path = state["daemon"]["agent"].CreateChat(fd_list)
        else:
            path = state["daemon"]["agent"].OpenChat(chat_id, fd_list)
    finally:
        if fd >= 0:
            os.close(fd)
    return attach_chat(state["bus"], path, state)


def cmd_new(state, args):
    directory = parse_single_path(args, "/new [DIR]", required=False)
    chat = create_or_open_chat(state, chat_id=None, directory=directory)
    mode = f"persistent ({directory})" if directory else "ephemeral"
    emit_line(state, f"Created chat {chat['id']} at {chat['path']} [{mode}].")


def cmd_open(state, args):
    chat_id, directory = split_first_arg(args)
    if not chat_id:
        raise ValueError("Usage: /open ID [DIR]")
    if directory.startswith(("'", '"')):
        directory = parse_single_path(directory, "/open ID [DIR]")
    chat = create_or_open_chat(state, chat_id=chat_id, directory=directory or None)
    emit_line(state, f"Opened chat {chat['id']} at {chat['path']}.")


def cmd_chats(state, args):
    paths = [str(p) for p in state["daemon"]["agent"].ListChats()]
    by_path = {c["path"]: c for c in state["chats"].values()}
    if not paths:
        emit_line(state, "No open chats on this connection.")
        return
    lines = []
    for path in paths:
        chat = by_path.get(path)
        marker = "*" if chat and chat["id"] == state["current_chat_id"] else " "
        cid = chat["id"] if chat else "(unattached)"
        pending = chat and chat["pending_approval"]
        status = f" · awaiting approval {pending.number}" if pending else ""
        lines.append(f"  {marker} {cid}  {path}{status}")
    emit_line(state, "\n".join(lines))


def cmd_select(state, args):
    target = args.strip()
    if not target:
        raise ValueError("Usage: /select ID")
    matches = [cid for cid in state["chats"] if cid == target or cid.startswith(target)]
    if len(matches) != 1:
        raise ValueError(f"Expected 1 matching chat for '{target}', found {len(matches)}.")
    state["current_chat_id"] = matches[0]
    emit_line(state, f"Selected chat {matches[0]}.")


def cmd_close(state, args):
    chat = require_chat(state)
    ok = bool(state["daemon"]["agent"].CloseChat(dbus.ObjectPath(chat["path"])))
    if not ok:
        raise ValueError("CloseChat returned false.")
    detach_chat(chat)
    del state["chats"][chat["id"]]
    state["current_chat_id"] = next(iter(state["chats"]), None)
    emit_line(state, f"Closed chat {chat['id']}.")


def cmd_status(state, args):
    chat = require_chat(state)
    props = chat["props"].GetAll(CHAT_IFACE)
    usage = chat["api"].GetUsageInfo()
    lines = [
        f"  Id:            {props['Id']}",
        f"  Path:          {chat['path']}",
        f"  Persistent:    {bool(props['Persistent'])}",
        f"  Provider:      {props['Provider'] or '(unset)'} ({props['Profile'] or '-'})",
        f"  AgentModel:    {props['AgentModel'] or '(unset)'}",
        f"  AgentStatus:   {props['AgentStatus']} | RunStatus: {props['RunStatus']} | InUse: {bool(props['InUse'])}",
        f"  RunId:         {props['RunId'] or '(none)'}",
        f"  Context:       {int(usage['context_bytes'])} / {int(usage['context_limit'])} bytes",
        f"  ShareHistory:  {chat['share_history']} | QueuedContext: {len(chat['next_context'])}",
        f"  Workspace steps: {chat['steps']}",
    ]
    emit_line(state, "\n".join(lines))


def cmd_share(state, args):
    chat = require_chat(state)
    choice = args.strip().lower()
    if choice not in ("on", "off"):
        raise ValueError("Usage: /share on|off")
    chat["share_history"] = choice == "on"
    emit_line(state, f"History sharing for chat {chat['id'][:8]} is {choice}.")


def cmd_context(state, args):
    chat = require_chat(state)
    scope, rest = split_first_arg(args)
    label, text = split_first_arg(rest)
    if scope not in CONTEXT_SCOPES or not label or not text:
        raise ValueError("Usage: /context turn|session|persistent LABEL TEXT")
    chat["next_context"].append((scope, label, text))
    emit_line(state, f"Queued context ({scope}) '{label}' for the next chat or workspace turn.")


def cmd_compact(state, args):
    chat = require_chat(state)
    run_id = str(chat["api"].Compact(dbus.Boolean(chat["share_history"])))
    chat["run_id"] = run_id
    chat["streamed"] = False
    emit_line(state, f"Compaction started (run={run_id}).")


def cmd_export(state, args):
    chat = require_chat(state)
    path = parse_single_path(args, "/export FILE")
    unix_fd = chat["api"].Export()
    write_unix_fd_to_new_file(unix_fd, path)
    emit_line(state, f"Exported history to {path}.")


def cmd_import(state, args):
    chat = require_chat(state)
    path = parse_single_path(args, "/import FILE")
    fd = read_file_to_sealed_memfd(path)
    try:
        ok = bool(chat["api"].Import(dbus.types.UnixFd(fd)))
    finally:
        os.close(fd)
    emit_line(state, f"Imported history from {path}." if ok else "Import returned false.")


# Commands: workspace tools and active runs (io.furios.Agentd.Chat)

def cmd_steps(state, args):
    chat = require_chat(state)
    if not args.isascii() or not args.isdecimal() or not 1 <= int(args) <= 10:
        raise ValueError("Usage: /steps N (1–10)")
    chat["steps"] = int(args)
    emit_line(state, f"Workspace steps: {chat['steps']}")


class WorkspaceRequest(NamedTuple):
    directory: str | None
    prompt: str
    sandbox_enabled: bool
    workspace_roots: list[str]


def parse_workspace_request(args):
    sandbox = False
    roots = []
    while True:
        token, args = split_first_arg(args)
        if token == "--sandbox":
            sandbox = True
        elif token == "--workspace-bin":
            root, args = split_first_arg(args)
            if not root:
                raise ValueError("--workspace-bin requires a relative root")
            roots.append(root)
        else:
            if token == "--":
                token, args = split_first_arg(args)
            elif token.startswith("--"):
                raise ValueError(f"Unknown option {token!r}. Use -- before the directory.")
            return WorkspaceRequest(token, args, sandbox, roots)


def start_tool_ask(state, args, access=None):
    chat = require_chat(state)
    request = (parse_workspace_request(args) if access else
               WorkspaceRequest(None, args.strip(), True, []))
    if access and (not request.directory or not request.prompt):
        raise ValueError(f"Usage: /{access} [--sandbox] [--workspace-bin ROOT] [--] DIR PROMPT")
    if not request.prompt:
        raise ValueError("Usage: /discover PROMPT")
    fd = open_directory_fd(request.directory) if access else None
    try:
        options = dbus.Dictionary(signature="sv")
        if request.sandbox_enabled:
            options["sandbox"] = dbus.Boolean(True)
            emit_line(state, "Sandbox discovery: /usr/local/bin → /usr/bin")
        if request.workspace_roots:
            options["workspace_roots"] = dbus.Array(request.workspace_roots, signature="s")
            emit_line(state, "Workspace discovery: " + " → ".join(map(repr, request.workspace_roots)))
        if request.sandbox_enabled or request.workspace_roots:
            emit_line(state, "The provider receives matching paths for this turn. No programs are run.")
        context = dbus.Array(chat["next_context"], signature="(sss)")
        if fd is not None:
            options["access"] = access
            options["workspace"] = dbus.Array([dbus.types.UnixFd(fd)], signature="h")
        run_id = str(chat["api"].AskWithTools(
            request.prompt, dbus.Boolean(chat["share_history"]), context,
            dbus.UInt32(chat["steps"]), options))
    finally:
        if fd is not None:
            os.close(fd)
    chat["next_context"].clear()
    chat["workspace"] = request.directory
    chat["run_id"] = run_id
    chat["streamed"] = False
    trace_event(state, "AskWithTools", f"access={access} run={run_id}")
    show_prompt(state)


def cmd_discover(state, args):
    start_tool_ask(state, args)


def cmd_read(state, args):
    start_tool_ask(state, args, "read")


def cmd_write(state, args):
    start_tool_ask(state, args, "write")


def decide_tool(state, args, approve):
    chat = require_chat(state)
    run_id = chat["run_id"]
    if not args.isascii() or not args.isdecimal() or int(args) < 1:
        raise ValueError("Enter the displayed approval number.")
    pending = chat["pending_approval"]
    if not pending or pending.run_id != run_id or pending.number != int(args):
        raise ValueError("No matching approval in this chat. Check /chats.")
    accepted = bool(chat["api"].RespondToTool(run_id, dbus.UInt64(pending.call_id), dbus.Boolean(approve)))
    if chat["pending_approval"] == pending:
        chat["pending_approval"] = None
    verb = "Approved" if approve else "Denied"
    emit_line(state, f"{verb} tool request." if accepted else "This approval is no longer pending.")


def cmd_approve(state, args):
    decide_tool(state, args, approve=True)


def cmd_deny(state, args):
    decide_tool(state, args, approve=False)


def cmd_amend(state, args):
    chat = require_chat(state)
    prompt = args.strip()
    if not prompt:
        raise ValueError("Usage: /amend TEXT")
    ok = bool(chat["api"].AmendPrompt(prompt))
    emit_line(state, "Amendment queued." if ok else "AmendPrompt returned false.")


def cmd_cancel(state, args):
    chat = require_chat(state)
    ok = bool(chat["api"].Cancel())
    emit_line(state, "Cancellation requested." if ok else "No active run to cancel.")


def cmd_result(state, args):
    chat = require_chat(state)
    run_id = args.strip() or chat["last_run_id"] or str(chat["props"].Get(CHAT_IFACE, "RunId"))
    if not run_id:
        raise ValueError("No run ID available. Pass /result RUN_ID.")
    reply = str(chat["api"].GetResult(run_id))
    emit_line(state, reply)


def send_plain_ask(state, prompt):
    chat = require_chat(state)
    context = dbus.Array(chat["next_context"], signature="(sss)")
    run_id = str(chat["api"].Ask(prompt, dbus.Boolean(chat["share_history"]), context))
    chat["next_context"].clear()
    chat["run_id"] = run_id
    chat["streamed"] = False
    trace_event(state, "Ask", f"run={run_id} share_history={chat['share_history']}")
    show_prompt(state)


# Command table

# (group, command, usage, description, allowed_while_busy, handler)
COMMAND_TABLE = [
    ("Daemon & Tools", "/info", "/info", "Daemon version and limits", True, cmd_info),
    ("Daemon & Tools", "/tools", "/tools", "List available workspace tools and descriptions", True, cmd_tools),
    ("Daemon & Tools", "/trace", "/trace on|off", "Log live D-Bus signals and property changes", True, cmd_trace),
    ("Daemon & Tools", "/help", "/help", "Show this command reference", True, cmd_help),
    ("Daemon & Tools", "/quit", "/quit", "Cancel active runs, close chats, and exit", True, cmd_quit),

    ("Providers", "/providers", "/providers", "List saved provider accounts", True, cmd_providers),
    ("Providers", "/has", "/has URL PROFILE", "Check whether a credential exists", True, cmd_has),
    ("Providers", "/login", "/login URL PROFILE", "Store a new API key via sealed memfd", True, cmd_login),
    ("Providers", "/update", "/update N", "Replace a saved key using the current key", True, cmd_update),
    ("Providers", "/remove", "/remove N", "Delete a saved key using the current key", True, cmd_remove),
    ("Providers", "/ping", "/ping N", "Check endpoint reachability and latency", True, cmd_ping),
    ("Providers", "/use", "/use N MODEL", "Select provider account and model for chat", False, cmd_use),
    ("Providers", "/model", "/model MODEL", "Change AgentModel property on current chat", False, cmd_model),

    ("Chats & History", "/new", "/new [DIR]", "Create ephemeral or directory-backed chat", True, cmd_new),
    ("Chats & History", "/open", "/open ID [DIR]", "Reopen saved history or empty chat for /import", True, cmd_open),
    ("Chats & History", "/chats", "/chats", "List chats owned by this D-Bus connection", True, cmd_chats),
    ("Chats & History", "/select", "/select ID", "Switch active chat (prefix match allowed)", True, cmd_select),
    ("Chats & History", "/close", "/close", "Close the current idle chat", False, cmd_close),
    ("Chats & History", "/status", "/status", "Inspect chat properties and context usage", True, cmd_status),
    ("Chats & History", "/share", "/share on|off", "Toggle sending history (default off)", True, cmd_share),
    ("Chats & History", "/context", "/context SCOPE LABEL TEXT", "Queue turn/session/persistent context", False, cmd_context),
    ("Chats & History", "/compact", "/compact", "Summarize shared history (requires /share on)", False, cmd_compact),
    ("Chats & History", "/export", "/export FILE", "Export history via sealed memfd to new JSONL", False, cmd_export),
    ("Chats & History", "/import", "/import FILE", "Import JSONL into empty chat via sealed memfd", False, cmd_import),

    ("Workspace & Runs", "/discover", "/discover PROMPT", "Find sandbox executables for one turn", False, cmd_discover),
    ("Workspace & Runs", "/read", "/read [--sandbox] [--workspace-bin ROOT] [--] DIR PROMPT", "Allow reads, listings and recursive search for one turn", False, cmd_read),
    ("Workspace & Runs", "/steps", "/steps N", "Tool calls per turn (1–10, default 5)", False, cmd_steps),
    ("Workspace & Runs", "/write", "/write [--sandbox] [--workspace-bin ROOT] [--] DIR PROMPT", "Allow reads, listings and recursive search; approve each write or edit", False, cmd_write),
    ("Workspace & Runs", "/approve", "/approve ID", "Approve pending write/edit within 120s", True, cmd_approve),
    ("Workspace & Runs", "/deny", "/deny ID", "Deny pending write/edit", True, cmd_deny),
    ("Workspace & Runs", "/amend", "/amend TEXT", "Queue a prompt amendment for active run", True, cmd_amend),
    ("Workspace & Runs", "/cancel", "/cancel", "Cancel the current run", True, cmd_cancel),
    ("Workspace & Runs", "/result", "/result [RUN_ID]", "Fetch stored final reply for a run", True, cmd_result),
]

COMMANDS = {cmd: (allowed_while_busy, handler) for _, cmd, _, _, allowed_while_busy, handler in COMMAND_TABLE}


# Input dispatch and event loop

def handle_line(state, line):
    text = line.strip()
    if not text:
        show_prompt(state)
        return

    chat = state["chats"].get(state["current_chat_id"]) if state["current_chat_id"] else None
    busy = bool(chat and chat["run_id"])

    try:
        if text.startswith("/"):
            cmd, _, args = text.partition(" ")
            entry = COMMANDS.get(cmd)
            if entry is None:
                raise ValueError(f"Unknown command '{cmd}'. Type /help.")
            allowed_while_busy, handler = entry
            if busy and not allowed_while_busy:
                raise ValueError("Current chat has an active run. Use /approve, /deny, /amend, /cancel, or /status.")
            handler(state, args.lstrip())
        else:
            if busy:
                raise ValueError("Current chat has an active run. Use /amend TEXT or /cancel.")
            send_plain_ask(state, text)
    except dbus.DBusException as err:
        emit_line(state, f"[dbus error] {format_dbus_error(err)}")
    except (OSError, ValueError) as err:
        emit_line(state, f"[error] {err}")


def on_stdin_ready(state, source, condition):
    if condition & GLib.IO_IN:
        line = sys.stdin.readline()
        if not line:
            state["loop"].quit()
            return False
        handle_line(state, line)
        return True
    state["loop"].quit()
    return False


def cleanup(state):
    for chat in list(state["chats"].values()):
        try:
            if chat["run_id"]:
                chat["api"].Cancel()
            else:
                state["daemon"]["agent"].CloseChat(dbus.ObjectPath(chat["path"]))
        except dbus.DBusException:
            pass
        detach_chat(chat)
    state["chats"].clear()


def parse_args():
    parser = argparse.ArgumentParser(description="Interactive D-Bus client for agentd.")
    parser.add_argument("--dir", help="Create or open a persistent chat in an existing directory.")
    parser.add_argument("--open", dest="open_id", help="Reopen a saved chat ID on startup.")
    parser.add_argument("--trace", action="store_true", help="Log live D-Bus signals and PropertiesChanged events.")
    return parser.parse_args()


def main():
    args = parse_args()
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()

    state = {
        "bus": bus,
        "daemon": connect_daemon(bus),
        "accounts": [],
        "approval_numbers": itertools.count(1),
        "chats": {},
        "current_chat_id": None,
        "trace": args.trace,
        "loop": GLib.MainLoop(),
    }

    try:
        create_or_open_chat(state, chat_id=args.open_id, directory=args.dir)
        cmd_info(state, "")
        emit_line(state, "Type /help for commands, or /providers and /use N MODEL to begin.")
        GLib.io_add_watch(
            sys.stdin,
            GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR,
            lambda src, cond: on_stdin_ready(state, src, cond),
        )
        state["loop"].run()
    except KeyboardInterrupt:
        sys.stdout.write("\n")
    finally:
        cleanup(state)


if __name__ == "__main__":
    main()
