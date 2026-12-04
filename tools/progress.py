"""Measure xbox2xbox progress from the source tree and render the Pages site.

Four metrics, all counted from code, never from running games:

* HLE exports: the reference layer's declared `hle_export!(Name)` surface
  (tools/hle_surface.txt) against our crates/x2x-hle/src/modules; a reference
  export is implemented when our `fn Name` body is not a stub (a body that only
  returns E_NOTIMPL, calls `missing`, or is `unimplemented!`/`todo!`).
* GFX10 opcodes: the decoder tables in crates/x2x-shader/src/gfx10/opcodes.rs
  against the AMD RDNA 1 + RDNA 2 instruction list (tools/rdna_isa.txt).
* D3D12.X methods: the reference layer's vtable surface
  (tools/d3d12x_surface.txt) against the slots wired to real functions in
  crates/x2x-gpu/src; a slot left unwired logs and fails, so it counts as not
  implemented.
* Xbox console libraries: the console-only DLL export surface published by
  omonkeyz/xbox-emulator (tools/progress/data/console_exports.json) against
  the same HLE export names; a cell is lighter when an analysed title of that
  dataset imports the export. Proprietary code is not included: the datasets
  hold names only and are reproduced byte-for-byte.

The tree may be a skeleton with no crates yet: then every reference export and
D3D12.X method is not implemented and every reference opcode is not decoded, so
the whole planned surface is visible as todo. Outputs progress.json, badge SVGs,
a treemap (progress.svg) and progress.html; --compare prints a markdown PR delta
report.
"""

import argparse
import json
import math
import os
import re
import sys
from datetime import date
from fractions import Fraction
from html import escape
from pathlib import Path
from urllib.parse import quote

ROOT = Path(__file__).resolve().parent.parent
HLE = ROOT / "crates" / "x2x-hle" / "src" / "modules"
OPCODES = ROOT / "crates" / "x2x-shader" / "src" / "gfx10" / "opcodes.rs"
GPU = ROOT / "crates" / "x2x-gpu" / "src"
ISA = Path(__file__).resolve().parent / "rdna_isa.txt"
HLE_SURFACE = Path(__file__).resolve().parent / "hle_surface.txt"
GPU_SURFACE = Path(__file__).resolve().parent / "d3d12x_surface.txt"
CONSOLE_EXPORTS = Path(__file__).resolve().parent / "progress" / "data" / "console_exports.json"
TITLE_IMPORTS = Path(__file__).resolve().parent / "progress" / "data" / "title_imports.json"


def source_url(ref=None):
    ref = os.environ.get("X2X_PROGRESS_REF", "main") if ref is None else ref
    repository = os.environ.get("GITHUB_REPOSITORY", "torvaldsdev/xbox2xbox")
    return f'https://github.com/{repository}/blob/{quote(ref, safe="/")}'


SOURCE = source_url()
EXPORT = re.compile(r"\bhle_export!\s*\(\s*(\w+)\s*\)")
FN = re.compile(r"\bfn\s+(\w+)\s*(?:<[^{}]*>)?\s*\(")
TABLE = re.compile(r"const (\w+): &\[\(u16, &str\)\] = &\[(.*?)\];", re.S)
TABLE_ENTRY = re.compile(r'\(0x[0-9a-fA-F]+,\s*"([a-z0-9_]+)"\)')
FLAT_SEGMENTS = ("GLOBAL_", "SCRATCH_")
VTABLE = re.compile(r"missing_table::<\s*\{?\s*(?:object::)?(?:ObjectKind::)?([A-Za-z_]\w*)(?:\.index\(\))?\s*\}?\s*,\s*(\d+)\s*,?\s*>")
WIRE = re.compile(r"\b[A-Za-z_]\w*\[(\d+)\]\s*=\s*([A-Za-z_][\w:]*)\s+as\s+\*const\s*\(\s*\)")
METHOD_ARRAY = re.compile(r"const (\w+): \[\(usize, \*const \(\)\); \d+\] = \[(.*?)\];", re.S)
ARRAY_WIRE = re.compile(r"\(\s*([^,()]+?)\s*,\s*([A-Za-z_][\w:]*)\s+as\s+\*const\s*\(\s*\)\s*\)")
BASE_SLOTS = {1: "add_ref", 2: "release"}
OBJECT_SLOTS = {3: "get_private_data", 4: "set_private_data", 5: "set_private_data_interface",
                6: "set_name"}
DXGI_OBJECT_SLOTS = {3: "set_private_data", 4: "set_private_data_interface",
                     5: "get_private_data"}
KIND_PREFIXES = {
    "dxgidevice": "dxgi_device",
    "descriptorheap": "descriptor_heap",
    "rootsignature": "root_signature",
    "queryheap": "query_heap",
    "commandsignature": "command_signature",
}
STUB_BODY = (
    r"",
    r"(?:return\s+)?(?:\w+::)*missing\s*(?:::<[^()]*>)?\s*\([^()]*\)\s*;?",
    r"(?:return\s+)?(?:\w+::)*E_NOTIMPL\s*;?",
    r"(?:return\s+)?fail\s*\([^()]*\bE_NOTIMPL\b[^()]*\)\s*;?",
    r"(?:unimplemented|todo|panic)\s*!\s*(?:\([^()]*\)|\[[^\[\]]*\])\s*;?",
)
REPORT_ROWS = 100
PANEL_WIDTH, GAP, MAP_HEIGHT, HEADER = 495, 10, 280, 30
CONSOLE_HEIGHT = 320
MODULE_TIERS = ("Large modules", "Medium modules", "Small modules")
# One bar per title. A bar counts the title's checklist steps that carry a
# linked test in the measured branch, so it moves on evidence, never on code
# size. A step closes only with a test; the titles badge counts a title as
# running only once an accepted run is recorded (last field), so the checklist
# can fill without claiming that the title runs.
GAMES = (
    ("GTA VI", (
        ("Serve the package drive G: the title opens its files from",
         "x2x-hle/src/modules/files.rs", "rewrites_only_paths_on_mounted_drives"),
        ("Identify the retail build from its executable hash and CodeView GUID",),
        ("Read the startup archive header before the title starts",),
        ("Reach the accessibility, language, settings and legal screens",),
        ("Play the intro video with synchronized audio",),
        ("Show the start screen, profile and saves",),
        ("Load into the world without a device loss",),
        ("Draw and present the street scene",),
        ("Run the world on a 6-8 GB VRAM card at 1080p",),
        ("Record an accepted run on the target hardware",),
    ), False),
    ("Minecraft Preview", (
        ("Identify the preview build from its executable hash and CodeView GUID",),
        ("Read the startup archive header before the title starts",),
        ("Reach the title's first screens",),
        ("Show the start screen and profile",),
        ("Create or load a world",),
        ("Render the world without a device loss",),
        ("Stream terrain textures without late arrivals",),
        ("Play game audio through the title's path",),
        ("Run the world with a controller the title accepts",),
        ("Record an accepted run on the target hardware",),
    ), False),
)
GRID_COLUMNS, GRID_ROW = 12, 28
LEGEND_HEIGHT = 18
DONE_COLOR, PARTIAL_COLOR, TODO_COLOR, BORDER, TEXT = "#2ea043", "#dfb317", "#6e7681", "#0d1117", "#ffffff"
STATE_COLORS = {"done": DONE_COLOR, "partial": PARTIAL_COLOR, "todo": TODO_COLOR}
STATE_LABELS = {"done": "implemented", "partial": "stub", "todo": "not implemented"}

# Each parity item covers the specific behavior named here. Evidence is a test
# in the measured branch, which Pages can link to without running it.
SUBSYSTEMS = (
    ("Input", (
        ("Read XInput buttons, sticks and triggers through GameInput", "x2x-hle/src/modules/gameinput.rs", "host_pads_convert_to_console_pads"),
        ("Report controller disconnection and restore readings after reconnect", "x2x-hle/src/modules/gameinput.rs", "pads_connect_report_and_disconnect"),
        ("Use the keyboard as a fallback gamepad", "x2x-hle/src/modules/gameinput.rs", "keys_feed_the_keyboard_and_the_stand_in_pad"),
        ("Drive the controller's standard vibration motors", "x2x-hle/src/modules/gameinput.rs", "devices_are_found_by_id_and_rumble_reaches_the_host"),
    ), ("Drive each trigger's vibration motor independently",)),
    ("Audio", (
        ("Decode a synthetic XMA2 frame into PCM", "x2x-formats/src/xma.rs", "noise_frames_decode_to_a_frame_of_samples"),
        ("Decode synthetic multichannel Opus packets", "x2x-formats/src/opus.rs", "multichannel_packets_match_the_direct_decoder"),
        ("Play decoded audio through the Windows output device", "x2x-hle/src/modules/audio/xaudio_test.rs", "windows_xaudio2_consumes_decoded_pcm"),
        ("Keep intro audio synchronized with video",),
    ), ("Play voice lines through the title's audio path", "Apply reverb to a voice and verify the output")),
    ("Files and streaming", (
        ("Round-trip zlib, gzip and raw DEFLATE", "x2x-formats/src/zlib.rs", "round_trips_every_wrapper_and_level"),
        ("Decode a synthetic BCPack BC7 mode 6 block", "x2x-formats/src/bcpack.rs", "bc7_mode6_block"),
        ("Read a requested byte range from a mounted archive", "x2x-hle/src/modules/dstorage/file.rs", "reads_requested_ranges_from_a_mounted_archive"),
        ("Complete an asynchronous DirectStorage request with the requested bytes", "x2x-hle/src/modules/dstorage/queue.rs", "asynchronous_requests_complete_with_the_requested_bytes"),
        ("Publish a streamed texture only after its GPU upload completes",),
    ), ("Verify that a canceled storage request leaves its destination intact",)),
    ("Profile and saves", (
        ("Expose one stable local profile while offline",),
        ("Reopen saves from a new provider", "x2x-hle/src/modules/xgamesave.rs", "saves_persist_across_providers"),
        ("Retain the old or the new save when interrupted at any commit step", "x2x-hle/src/modules/xgamesave.rs", "a_kill_at_any_step_leaves_old_or_new"),
    ), ()),
    ("Loader", (
        ("Resolve imports and exercise lifecycle callbacks with a synthetic probe", "x2x-loader/tests/probe.rs", "resolver_precedence_stubs_and_lifecycle_are_exercised_by_the_probe"),
        ("Run the entry point on the requested stack with the assigned TLS slot", "x2x-loader/tests/probe.rs", "exe_entry_runs_on_the_requested_stack_and_uses_its_assigned_tls_slot"),
        ("Report the faulting module and RVA and unwind the thread", "x2x-loader/tests/probe.rs", "crash_report_names_the_faulting_module_rva_and_unwinds_the_thread"),
    ), ()),
    ("Shaders", (
        ("Decode RDNA 2 instructions and follow their control flow", "x2x-shader/src/gfx10/mod.rs", "follows_branches_and_skips_data"),
        ("Translate vertex and pixel programs into DXIL that draws like PC", "x2x-shader/src/emit/diff_tests.rs", "translated_shaders_draw_as_pc_ones"),
        ("Translate compute programs into DXIL that matches PC results", "x2x-shader/src/emit/diff_tests.rs", "translated_compute_matches_pc"),
        ("Translate mesh programs into DXIL that draws like PC", "x2x-shader/src/emit/diff_tests.rs", "translated_mesh_shaders_draw_as_pc_ones"),
        ("Keep the console's float semantics in emitted DXIL", "x2x-shader/src/emit/diff_tests.rs", "float_semantics_are_the_consoles"),
        ("Pair a legacy ES+GS handover into one SSA graph", "x2x-shader/src/emit/geometry.rs", "carries_scalar_state_across_the_es_handover"),
        ("Emit the geometry pair's mesh reader as SM 6.6 DXIL", "x2x-shader/src/emit/geometry.rs", "emits_mesh_reader_with_direct_and_compact_outputs"),
    ), ("Run a legacy ES+GS pair as a compute producer with LDS strip assembly",
        "Pass NGG mesh programs through on a wave32 host")),
    ("Renderer", (
        ("Replay a synthetic command frame byte for byte", "x2x-title/tests/replay.rs", "synthetic_frame_replays_byte_for_byte"),
        ("Translate the GFX10 shaders exercised by the reference run to DXIL",),
        ("Read shader-written textures back into title memory",),
        ("Record and replay a live D3D12 frame",),
        ("Compare GPU BVH intersection results with the CPU reference",),
    ), ("Warm pipelines without first-use stalls", "Capture a frame without triggering the title watchdog")),
)


def unique_json_keys(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def mask(src):
    """Blank out comments and string/char literals, keeping offsets and newlines."""
    out = list(src)
    i, n = 0, len(src)

    def blank(a, b):
        for k in range(a, b):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        c = src[i]
        if src.startswith("//", i):
            j = src.find("\n", i + 2)
            blank(i, n if j < 0 else j)
            i = n if j < 0 else j
        elif src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth += 1
                    j += 2
                elif src.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            blank(i, j)
            i = j
        elif raw := re.match(r'(?:br|r)(#*)"', src[i:]):
            close = '"' + raw.group(1)
            j = src.find(close, i + raw.end())
            j = n if j < 0 else j + len(close)
            blank(i, j)
            i = j
        elif c == '"' or (c == "b" and src[i + 1:i + 2] == '"'):
            j = i + (2 if c == "b" else 1)
            while j < n:
                if src[j] == "\\":
                    j += 2
                elif src[j] == '"':
                    j += 1
                    break
                else:
                    j += 1
            blank(i, j)
            i = j
        elif c == "'":
            j = i + 1
            if j < n and src[j] == "\\":
                j += 1
                if src[j:j + 2] == "u{":
                    k = src.find("}", j)
                    j = n if k < 0 else k + 1
                elif src[j:j + 1] == "x":
                    j += 3
                else:
                    j += 1
                if src[j:j + 1] == "'":
                    j += 1
                blank(i, j)
                i = j
            elif src[j + 1:j + 2] == "'":
                blank(i, j + 2)
                i = j + 2
            else:
                i += 1
        else:
            i += 1
    return "".join(out)


def fn_bodies(masked):
    bodies = {}
    for match in FN.finditer(masked):
        depth, j = 1, match.end()
        while j < len(masked) and depth:
            if masked[j] == "(":
                depth += 1
            elif masked[j] == ")":
                depth -= 1
            j += 1
        k = masked.find("{", j)
        if k < 0 or ";" in masked[j:k]:
            continue
        depth, end = 1, k + 1
        while end < len(masked) and depth:
            if masked[end] == "{":
                depth += 1
            elif masked[end] == "}":
                depth -= 1
            end += 1
        bodies[match.group(1)] = masked[k + 1:end - 1]
    return bodies


def is_stub(body):
    text = " ".join(body.split())
    return any(re.fullmatch(pattern, text) for pattern in STUB_BODY)


def module_files(root):
    groups = {}
    for path in sorted(root.iterdir()):
        if path.is_file() and path.suffix == ".rs" and path.stem != "mod":
            groups.setdefault(path.stem, []).append(path)
        elif path.is_dir():
            files = sorted(path.rglob("*.rs"))
            if files:
                groups.setdefault(path.name, []).extend(files)
    return groups


def collect_exports():
    if not HLE.is_dir():
        return summarize([])
    crate = {}
    for path in sorted((HLE.parent).rglob("*.rs")):
        crate.update(fn_bodies(mask(path.read_text(encoding="utf-8", errors="ignore"))))
    groups = []
    for name, files in sorted(module_files(HLE).items()):
        local, declared = {}, []
        for path in files:
            masked = mask(path.read_text(encoding="utf-8", errors="ignore"))
            local.update(fn_bodies(masked))
            for export in EXPORT.finditer(masked):
                if export.group(1) not in declared:
                    declared.append(export.group(1))
        group = {"name": name, "label": name, "done": 0, "partial": 0, "todo": 0,
                 "done_names": [], "partial_names": [], "todo_names": []}
        for export in declared:
            body = local.get(export, crate.get(export))
            state = "todo" if body is None else "partial" if is_stub(body) else "done"
            group[state] += 1
            group[f"{state}_names"].append(export)
        groups.append(group)
    return summarize(groups)


def export_state_names(data):
    return ({name for group in data["groups"] for name in group["done_names"]},
            {name for group in data["groups"] for name in group["partial_names"]})


CONSOLE_HOST_PRIORITY = ("kernelbase.dll", "ucrtbase.dll", "ntdll.dll", "combase.dll",
                         "msvcp_win.dll", "rpcrt4.dll", "sechost.dll", "minuserx.dll",
                         "oleaut32.dll")


def console_hosts(console):
    """Console library that provides a name an API-set import names without a host."""
    host, order = {}, sorted(console, key=lambda lib: (
        CONSOLE_HOST_PRIORITY.index(lib.lower()) if lib.lower() in CONSOLE_HOST_PRIORITY else 99,
        lib.lower()))
    for lib in order:
        for row in console[lib]["exports"]:
            if row[1] == 0 and row[0] not in host:
                host[row[0]] = lib.lower()
    return host


def collect_console(done, partial, source=CONSOLE_EXPORTS):
    """Console-only exports per library, implemented when our HLE has the same export name."""
    console = json.loads(source.read_text(encoding="utf-8"))
    groups = []
    for lib in sorted(console, key=str.casefold):
        group = {"name": lib.lower(), "label": lib, "done": 0, "partial": 0, "todo": 0,
                 "done_names": [], "partial_names": [], "todo_names": []}
        seen = set()
        for row in console[lib]["exports"]:
            name = row[0]
            if row[1] != 0 or name in seen:
                continue
            seen.add(name)
            state = "done" if name in done else "partial" if name in partial else "todo"
            group[state] += 1
            group[f"{state}_names"].append(name)
        if group["done"] + group["partial"] + group["todo"]:
            groups.append(group)
    return summarize(groups)


def console_title_usage(console=None, titles=TITLE_IMPORTS):
    """(library, export) pairs an analysed title imports, plus those title names."""
    console = console if console is not None else json.loads(CONSOLE_EXPORTS.read_text(encoding="utf-8"))
    data = json.loads(titles.read_text(encoding="utf-8"))
    direct, by_name = set(), set()
    for entry in data.values():
        for modules in entry.get("binaries", {}).values():
            for module in modules:
                low = module["module"].lower()
                functions = module["functions"]
                hosts = module.get("hosts") or [None] * len(functions)
                aliases = module.get("names") or [None] * len(functions)
                for function, host, alias in zip(functions, hosts, aliases):
                    lib = (host or low).lower()
                    if lib.startswith(("api-ms-", "ext-ms-")):
                        by_name.add(function)
                        continue
                    direct.add((lib, function))
                    if alias:
                        direct.add((lib, alias))
        for libraries in entry.get("dynamic", {}).values():
            for lib, functions in libraries.items():
                direct.update((lib.lower(), function) for function in functions)
    host = console_hosts(console)
    direct.update((host[name], name) for name in by_name if name in host)
    return direct, sorted(data)


def select_exports(exports, modules):
    if not modules:
        return exports
    known = {group["name"] for group in exports["groups"]}
    missing = [name for name in modules if name not in known]
    if missing:
        label = "module" if len(missing) == 1 else "modules"
        raise ValueError(f"unknown {label}: {', '.join(missing)}")
    chosen = set(modules)
    return summarize([group for group in exports["groups"] if group["name"] in chosen])


def load_isa():
    isa = {}
    for line in ISA.read_text(encoding="utf-8", errors="ignore").splitlines():
        if line and not line.startswith("#"):
            parts = line.split()
            if len(parts) != 2:
                raise ValueError(f"tools/rdna_isa.txt: expected 'name encoding' per line, got: {line}")
            isa[parts[0]] = parts[1]
    return isa


def collect_shaders():
    isa = load_isa()
    supported = set()
    if OPCODES.is_file():
        source = OPCODES.read_text(encoding="utf-8", errors="ignore")
        tables = TABLE.findall(source)
        if not tables:
            raise ValueError(f"{OPCODES} has no opcode tables")
        for _, body in tables:
            supported.update(name.upper() for name in TABLE_ENTRY.findall(body))
        flat = [name for name in supported if name.startswith("FLAT_")]
        supported.update(segment + name.removeprefix("FLAT_") for name in flat for segment in FLAT_SEGMENTS)
    groups = {}
    for name, encoding in isa.items():
        group = groups.setdefault(encoding, {"name": encoding, "label": encoding, "done": 0, "todo": 0,
                                             "done_names": [], "todo_names": []})
        state = "done" if name in supported else "todo"
        group[state] += 1
        group[f"{state}_names"].append(name)
    result = summarize(sorted(groups.values(), key=lambda g: g["name"]))
    result["extra"] = sorted(supported - isa.keys())
    return result


def summarize(groups):
    for group in groups:
        group.setdefault("partial", 0)
        group.setdefault("partial_names", [])
    done = sum(g["done"] for g in groups)
    partial = sum(g["partial"] for g in groups)
    total = done + partial + sum(g["todo"] for g in groups)
    return {"done": done, "partial": partial, "total": total,
            "percent": round(100 * done / total, 2) if total else 0, "groups": groups}


def load_surface(path):
    surface = {}
    for line in path.read_text(encoding="utf-8", errors="ignore").splitlines():
        if line and not line.startswith("#"):
            parts = line.split()
            if len(parts) != 2:
                raise ValueError(f"{path.name}: expected 'module name' per line, got: {line}")
            surface.setdefault(parts[0], []).append(parts[1])
    return surface


def against_surface(measured, surface):
    """Coverage of the parity surface: done when our code implements an entry, stub when only a body-less or stub body exists."""
    def slot_key(name):
        return f"{name.split('.', 1)[0]}#{name.rsplit('#', 1)[1]}"

    def keys(names):
        # GPU surface names carry a vtable slot; compare by kind#slot, not the method label.
        return {slot_key(name) if "#" in name else name for name in names}

    done, stubbed = {}, {}
    for group in measured["groups"]:
        done[group["name"]] = keys(group["done_names"])
        stubbed[group["name"]] = keys(group.get("partial_names", []))
    groups = []
    for module, names in sorted(surface.items()):
        implemented, partial = done.get(module, set()), stubbed.get(module, set())
        keyed = [(name, slot_key(name) if "#" in name else name) for name in names]
        done_names = [name for name, key in keyed if key in implemented]
        partial_names = [name for name, key in keyed if key not in implemented and key in partial]
        todo_names = [name for name, key in keyed if key not in implemented and key not in partial]
        groups.append({"name": module, "label": module, "done": len(done_names), "partial": len(partial_names),
                       "todo": len(todo_names), "done_names": done_names,
                       "partial_names": partial_names, "todo_names": todo_names})
    return summarize(groups)


def strip_tests(masked):
    """Blank out #[cfg(test)] modules so their vtables are not counted."""
    out = list(masked)
    for match in re.finditer(r"#\[cfg\(test\)\]", masked):
        head = re.match(r"\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{", masked[match.end():])
        if not head:
            continue
        depth, k = 1, match.end() + head.end()
        while k < len(masked) and depth:
            if masked[k] == "{":
                depth += 1
            elif masked[k] == "}":
                depth -= 1
            k += 1
        for t in range(match.start(), k):
            if out[t] != "\n":
                out[t] = " "
    return "".join(out)


def enclosing_block(masked, pos):
    """Body of the brace block that contains pos (a vtable builder's block)."""
    depth, start, i = 0, 0, pos
    while i > 0:
        i -= 1
        if masked[i] == "}":
            depth += 1
        elif masked[i] == "{":
            if depth == 0:
                start = i
                break
            depth -= 1
    depth, k = 0, start
    while k < len(masked):
        if masked[k] == "{":
            depth += 1
        elif masked[k] == "}":
            depth -= 1
            if depth == 0:
                return masked[start + 1:k]
        k += 1
    return masked[start + 1:]


def declaration_block(masked, pos):
    """Body of the nearest function/static declaration containing pos."""
    declarations = list(re.finditer(r"\b(?:static|fn)\b", masked[:pos]))
    start = declarations[-1].start() if declarations else pos
    initializer = masked.rfind("=", start, pos)
    parens = brackets = 0
    i = initializer if initializer >= 0 else start
    while i < pos:
        if masked[i] == "(":
            parens += 1
        elif masked[i] == ")":
            parens -= 1
        elif masked[i] == "[":
            brackets += 1
        elif masked[i] == "]":
            brackets -= 1
        elif masked[i] == "{" and parens == 0 and brackets == 0:
            return enclosing_block(masked, i + 1)
        i += 1
    return enclosing_block(masked, pos)


def collect_gpu():
    if not GPU.is_dir():
        return summarize([])
    groups = module_files(GPU)
    index = {}
    for name, files in groups.items():
        local = {}
        for path in files:
            local.update(fn_bodies(strip_tests(mask(path.read_text(encoding="utf-8", errors="ignore")))))
        index[name] = local

    def implemented(target, current):
        parts = target.split("::")
        fn = parts[-1]
        module = current
        if len(parts) > 1:
            head = parts[0]
            if head in ("crate", "super") and len(parts) > 2:
                head = parts[1]
            if head in index:
                module = head
        body = index.get(module, {}).get(fn)
        if body is None and module != current:
            body = index.get(current, {}).get(fn)
        return body is None or not is_stub(body)

    out = []
    for name, files in sorted(groups.items()):
        done = total = 0
        done_names, partial_names, todo_names = [], [], []
        for path in files:
            masked = strip_tests(mask(path.read_text(encoding="utf-8", errors="ignore")))
            arrays = {}
            for array in METHOD_ARRAY.finditer(masked):
                entries = []
                for entry in ARRAY_WIRE.finditer(array.group(2)):
                    try:
                        slot = int(entry.group(1).strip(), 0)
                    except ValueError:
                        continue
                    entries.append((slot, entry.group(2)))
                arrays[array.group(1)] = entries
            for builder in VTABLE.finditer(masked):
                raw_kind, capacity = builder.group(1).lower(), int(builder.group(2))
                kind = KIND_PREFIXES.get(raw_kind, raw_kind)
                block = declaration_block(masked, builder.start())
                base = dict(BASE_SLOTS)
                if "dxgi_object(" in block:
                    base.update(DXGI_OBJECT_SLOTS)
                elif "d3d12_object(" in block:
                    base.update(OBJECT_SLOTS)
                slots = {slot: (True, label) for slot, label in base.items() if slot < capacity}

                def wire(slot, target):
                    if slot < capacity:
                        slots[slot] = (implemented(target, name), target.split("::")[-1])

                for assignment in WIRE.finditer(block):
                    wire(int(assignment.group(1)), assignment.group(2))
                for array_name, entries in arrays.items():
                    if re.search(rf"\b{re.escape(array_name)}\b", block):
                        for slot, target in entries:
                            wire(slot, target)
                for slot in range(capacity):
                    state, label = slots.get(slot, (False, "slot"))
                    method = f"{kind}.{label}#{slot}"
                    total += 1
                    if state:
                        done += 1
                        done_names.append(method)
                    elif label != "slot":
                        # Explicitly wired to a stub forwarding to missing()/E_NOTIMPL.
                        partial_names.append(method)
                    else:
                        todo_names.append(method)
        out.append({"name": name.removeprefix("console_"), "label": name,
                    "done": done, "partial": len(partial_names), "todo": total - done - len(partial_names),
                    "done_names": done_names, "partial_names": partial_names, "todo_names": todo_names})
    merged = {}
    for group in out:
        target = merged.setdefault(group["name"], {"name": group["name"], "label": group["name"],
                                                   "done": 0, "partial": 0, "todo": 0,
                                                   "done_names": [], "partial_names": [], "todo_names": []})
        for key in ("done", "partial", "todo"):
            target[key] += group[key]
        for key in ("done_names", "partial_names", "todo_names"):
            target[key].extend(group[key])
    return summarize(list(merged.values()))


def worst_ratio(row, side):
    area = sum(row)
    return max(max(side * side * r / area ** 2, area ** 2 / (side * side * r)) for r in row)


def place(row, x, y, w, h, rects):
    thickness = sum(row) / min(w, h)
    offset = 0
    for area in row:
        length = area / thickness
        if w >= h:
            rects.append((x, y + offset, thickness, length))
        else:
            rects.append((x + offset, y, length, thickness))
        offset += length
    return (x + thickness, y, w - thickness, h) if w >= h else (x, y + thickness, w, h - thickness)


def squarify(values, x, y, w, h):
    total = sum(values)
    areas = [v * w * h / total for v in values]
    rects, row = [], []
    while areas:
        side = min(w, h)
        if not row or worst_ratio(row + [areas[0]], side) <= worst_ratio(row, side):
            row.append(areas.pop(0))
            continue
        x, y, w, h = place(row, x, y, w, h, rects)
        row = []
    if row:
        place(row, x, y, w, h, rects)
    return rects


def cells(count, x, y, w, h):
    if not count or w <= 0 or h <= 0:
        return []
    rows = max(1, min(count, round((count * h / w) ** 0.5)))
    result = []
    for r in range(rows):
        in_row = count // rows + (r < count % rows)
        cw = w / in_row
        result += [(x + c * cw, y + r * h / rows, cw, h / rows) for c in range(in_row)]
    return result


def rect(x, y, w, h, color, stroke=0.5):
    return (f'<rect x="{x:.2f}" y="{y:.2f}" width="{w:.2f}" height="{h:.2f}" '
            f'fill="{color}" stroke="{BORDER}" stroke-width="{stroke}"/>')


def text(x, y, value, size):
    return (f'<text x="{x:.2f}" y="{y:.2f}" font-family="sans-serif" font-size="{size}" fill="{TEXT}" '
            f'stroke="{BORDER}" stroke-width="3" paint-order="stroke">{escape(value)}</text>')


def plain_text(x, y, value, size=12, anchor="start"):
    return (f'<text x="{x:.2f}" y="{y:.2f}" font-family="sans-serif" font-size="{size}" fill="{TEXT}" '
            f'text-anchor="{anchor}">{escape(value)}</text>')


def tile_label(group, w, h):
    label_length = int((w - 10) / 7)
    label = group["label"][:label_length] if label_length > 0 else ""
    return label if (label == group["label"] or len(label) >= 3) and h > 22 else ""


def group_total(group):
    return group["done"] + group.get("partial", 0) + group["todo"]


def map_groups(data):
    return sorted((g for g in data["groups"] if group_total(g)), key=lambda g: -group_total(g))


def labelled_tier(groups):
    shown = list(groups)
    while len(shown) > 1:
        rects = squarify([group_total(g) for g in shown], 0, HEADER, PANEL_WIDTH, MAP_HEIGHT)
        if all(tile_label(g, w, h) for g, (x, y, w, h) in zip(shown, rects)):
            break
        shown.pop()
    return shown


def module_tiers(exports):
    rest, tiers = map_groups(exports), []
    empty = [g for g in exports["groups"] if not group_total(g)]
    while rest and len(tiers) < len(MODULE_TIERS) - 1:
        tier = labelled_tier(rest)
        tiers.append(summarize(tier + empty))
        rest = rest[len(tier):]
    if rest:
        tiers.append(summarize(rest + empty))
    return tiers


def heading(title, data, x, y):
    return text(x + 4, y + 21, f'{title}: {data["percent"]}% ({data["done"]}/{data["total"]})', 16)


def legend(data, x, y, extra=()):
    """Colour key for the states present in a section, right of its heading."""
    present = [state for state in ("done", "partial", "todo") if any(g.get(state) for g in data["groups"])]
    parts, offset = [], x
    for state in present:
        label = STATE_LABELS[state]
        parts.append(rect(offset, y - 9, 10, 10, STATE_COLORS[state]))
        parts.append(plain_text(offset + 14, y, label, 11))
        offset += 14 + 6 * len(label) + 14
    for color, label in extra:
        parts.append(rect(offset, y - 9, 10, 10, color))
        parts.append(plain_text(offset + 14, y, label, 11))
        offset += 14 + 6 * len(label) + 14
    return parts


def tile(group, x, y, w, h):
    total = group_total(group)
    partial = group.get("partial", 0)
    detail = f'{group["done"]}/{total} ({100 * group["done"] / total:.0f}%)'
    if partial:
        detail += f', {partial} stub'
    parts = [f'<g><title>{escape(group["name"])}: {detail}</title>']
    states = ["done"] * group["done"] + ["partial"] * partial + ["todo"] * group["todo"]
    for cell, state in zip(cells(total, x + 1, y + 1, w - 2, h - 2), states):
        parts.append(rect(*cell, STATE_COLORS[state]))
    parts.append(f'<rect x="{x:.2f}" y="{y:.2f}" width="{w:.2f}" height="{h:.2f}" fill="none" stroke="{BORDER}" stroke-width="2"/>')
    label = tile_label(group, w, h)
    if label:
        parts.append(text(x + 5, y + 16, label, 12))
    parts.append("</g>")
    return parts


def treemap(title, data, left, top=0):
    groups = map_groups(data)
    parts = [heading(title, data, left, top), *legend(data, left + 4, top + HEADER + 11)]
    for group, (x, y, w, h) in zip(groups, squarify([group_total(g) for g in groups], left, top + HEADER + LEGEND_HEIGHT, PANEL_WIDTH, MAP_HEIGHT)):
        parts += tile(group, x, y, w, h)
    return parts, HEADER + LEGEND_HEIGHT + MAP_HEIGHT


def lighten(color, amount=0.5):
    red, green, blue = (int(color[index:index + 2], 16) for index in (1, 3, 5))
    return "#%02x%02x%02x" % tuple(int(channel + (255 - channel) * amount)
                                   for channel in (red, green, blue))


def console_tile(group, used, x, y, w, h):
    total = group_total(group)
    names = group["done_names"] + group["partial_names"] + group["todo_names"]
    detail = f'{group["done"]}/{total} ({100 * group["done"] / total:.0f}%)'
    if group["partial"]:
        detail += f', {group["partial"]} stub'
    imported = sum((group["name"], name) in used for name in names)
    if imported:
        detail += f', {imported} imported by an analysed title'
    parts = [f'<g><title>{escape(group["label"])}: {detail}</title>']
    states = ["done"] * group["done"] + ["partial"] * group["partial"] + ["todo"] * group["todo"]
    for cell, state, name in zip(cells(total, x + 1, y + 1, w - 2, h - 2), states, names):
        color = lighten(STATE_COLORS[state]) if (group["name"], name) in used else STATE_COLORS[state]
        parts.append(rect(*cell, color))
    parts.append(f'<rect x="{x:.2f}" y="{y:.2f}" width="{w:.2f}" height="{h:.2f}" fill="none" stroke="{BORDER}" stroke-width="2"/>')
    label = tile_label(group, w, h)
    if label:
        parts.append(text(x + 5, y + 16, label, 12))
    parts.append("</g>")
    return parts


def console_map(title, data, used, top):
    groups = map_groups(data)
    parts = [heading(title, data, 0, top),
             *legend(data, 4, top + HEADER + 11,
                     [(lighten(TODO_COLOR), "lighter = imported by an analysed title")])]
    rects = squarify([group_total(g) for g in groups], 0, top + HEADER + LEGEND_HEIGHT,
                     2 * PANEL_WIDTH + GAP, CONSOLE_HEIGHT) if groups else []
    for group, (x, y, w, h) in zip(groups, rects):
        parts += console_tile(group, used, x, y, w, h)
    return parts, HEADER + LEGEND_HEIGHT + CONSOLE_HEIGHT


def tile_grid(title, data, top):
    groups = sorted(map_groups(data), key=lambda g: (g["label"].lower(), g["name"]))
    width = (2 * PANEL_WIDTH + GAP) / GRID_COLUMNS
    parts = [heading(title, data, 0, top), *legend(data, 4, top + HEADER + 11)]
    for index, group in enumerate(groups):
        parts += tile(group, index % GRID_COLUMNS * width, top + HEADER + LEGEND_HEIGHT + index // GRID_COLUMNS * GRID_ROW, width, GRID_ROW)
    return parts, HEADER + LEGEND_HEIGHT + -(-len(groups) // GRID_COLUMNS) * GRID_ROW


def title_bars(games):
    """(name, done, total, accepted) for every title's checklist."""
    bars = []
    for name, tasks, accepted in games:
        done = sum(evidence is not None for _, evidence in tasks)
        bars.append((name, done, len(tasks), accepted))
    return bars


def game_progress(width, top, x=0, bars=None):
    """One labelled bar per title, under Medium modules and above GFX10."""
    if bars is None:
        bars = [(name, 0, len(items), accepted) for name, items, accepted in GAMES]
    row = 24
    percentages = [100 * done / total if total else 0 for _, done, total, _ in bars]
    parts = [f'<desc>{escape(", ".join(f"{name} {percent:g}%" for (name, *_), percent in zip(bars, percentages)))}</desc>',
             plain_text(x + 4, top + 20, "Game progress", 18)]
    for index, ((name, _, _, _), percent) in enumerate(zip(bars, percentages)):
        y = top + HEADER + index * row
        left, right = x + 170, x + width - 60
        parts.extend([plain_text(x + 16, y + 12, name, 14),
                      rect(left, y + 4, right - left, 10, TODO_COLOR, 0)])
        if percent:
            parts.append(rect(left, y + 4, (right - left) * percent / 100, 10, DONE_COLOR, 0))
        parts.append(plain_text(x + width - 16, y + 13, f"{percent:g}%", 14, "end"))
    return parts, HEADER + row * len(bars) + 4


def render(exports, shaders, gpu, console, subsystems, performance, games=None):
    width, row = 2 * PANEL_WIDTH + GAP, HEADER + LEGEND_HEIGHT + MAP_HEIGHT
    tiers = module_tiers(exports)
    bars, top = subsystem_bars(subsystems, width)
    body = [*bars]
    chart, height = performance_chart(performance, width, top)
    body.extend(chart)
    top += height
    body.append(heading("HLE exports*", exports, 0, top))
    top += HEADER
    if not any(map_groups(exports)):
        body.append(plain_text(4, top + 24, "No HLE exports declared yet; the map appears when crates/x2x-hle lands.", 13))
        top += 44
    for index, (title, data) in enumerate(zip(MODULE_TIERS[:2], tiers[:2])):
        parts, _ = treemap(title, data, index * (PANEL_WIDTH + GAP), top)
        body += parts
    top += row if tiers[:2] else 0
    if len(tiers) > 2:
        grid, height = tile_grid(MODULE_TIERS[2], tiers[2], top + 10)
        body += grid
        top += height + 10
    parts, _ = treemap("GFX10 opcodes decoded", shaders, 0, top)
    body += parts
    games, height = game_progress(PANEL_WIDTH, top, PANEL_WIDTH + GAP,
                                  title_bars(games) if games is not None else None)
    body += games
    top += max(row, height)
    parts, _ = treemap("D3D12.X methods", gpu, 0, top)
    body += parts
    if not any(map_groups(gpu)):
        body.append(plain_text(4, top + HEADER + LEGEND_HEIGHT + 24, "No D3D12.X vtables yet; the map appears when crates/x2x-gpu lands.", 13))
    top += row
    used, _ = console_title_usage()
    parts, height = console_map("Xbox console libraries", console, used, top + 10)
    body += parts
    top += height + 10
    height = top
    return "\n".join([f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" width="{width}" height="{height}">',
                      rect(0, 0, width, height, BORDER, 0), *body, "</svg>"])


def badge(label, data, value=None, color=None):
    percent = data["percent"]
    color = color or ("#4c1" if percent >= 90 else "#97ca00" if percent >= 60 else "#dfb317" if percent >= 30 else "#fe7d37")
    value = value or f"{percent}%"
    left, right = 10 + 7 * len(label), 10 + 7 * len(value)
    width = left + right
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="20" role="img" aria-label="{label}: {value}">'
            f'<rect width="{left}" height="20" fill="#555"/><rect x="{left}" width="{right}" height="20" fill="{color}"/>'
            f'<g fill="#fff" font-family="Verdana,DejaVu Sans,sans-serif" font-size="11" text-anchor="middle">'
            f'<text x="{left / 2}" y="14">{label}</text><text x="{left + right / 2}" y="14">{value}</text></g></svg>')


def table(title, column, data):
    rows = [f"<h2>{title}</h2>", "<table>",
            f"<tr><th>{column}</th><th>Implemented</th><th>Stubs</th><th>Total</th><th>%</th></tr>"]
    for group in sorted(data["groups"], key=lambda g: g["name"].lower()):
        total = group_total(group)
        if not total:
            rows.append(f'<tr><td>{escape(group["name"])}</td><td colspan="4">None</td></tr>')
            continue
        percent = f'{100 * group["done"] / total:.0f}%'
        rows.append(f'<tr><td>{escape(group["name"])}</td><td>{group["done"]}</td>'
                    f'<td>{group.get("partial", 0)}</td><td>{total}</td><td>{percent}</td></tr>')
    rows.append(f'<tr><th>Total</th><th>{data["done"]}</th><th>{data["partial"]}</th>'
                f'<th>{data["total"]}</th><th>{data["percent"]}%</th></tr>')
    rows.append("</table>")
    return "\n".join(rows)


def names_list(title, names):
    if not names:
        return ""
    return (f"<details><summary>{escape(title)} ({len(names)})</summary>"
            f"<p><code>{escape(', '.join(names))}</code></p></details>")


def test_evidence(root, test):
    """The source link of a named test, or None when the branch lacks it."""
    path = Path("crates") / test[0]
    source = root / path
    if not source.is_file():
        return None
    pattern = rf"^\s*#\[test\]\s+fn {re.escape(test[1])}\s*\("
    content = source.read_text(encoding="utf-8")
    match = re.search(pattern, content, re.M)
    if not match:
        return None
    line = content.count("\n", 0, match.end()) + 1
    return f"{SOURCE}/{path.as_posix()}#L{line}"


def subsystem_tasks(root):
    for label, parity, goals in SUBSYSTEMS:
        tasks = [(title, test_evidence(root, test) if test else None) for title, *test in parity]
        yield label, tasks, goals


def title_tasks(root):
    for name, checklist, accepted in GAMES:
        tasks = [(title, test_evidence(root, test) if test else None) for title, *test in checklist]
        yield name, tasks, accepted


def subsystem_bars(subsystems, width):
    column_width, padding = width / 2, 16
    height = 40 + 38 * ((len(subsystems) + 1) // 2)
    bar_width = column_width - 2 * padding
    body = [plain_text(padding, 24, "Subsystem parity checklist", 18)]
    counts = []
    for index, (label, tasks, _) in enumerate(subsystems):
        x, y = padding + (index % 2) * column_width, 48 + (index // 2) * 38
        done = sum(evidence is not None for _, evidence in tasks)
        total = len(tasks)
        counts.append(f"{label} {done}/{total}")
        body.extend([plain_text(x, y, label, 15),
                     plain_text(x + bar_width, y, f"{done}/{total}", 15, "end"),
                     rect(x, y + 6, bar_width, 8, TODO_COLOR, 0)])
        if done:
            body.append(rect(x, y + 6, bar_width * done / total, 8, DONE_COLOR, 0))
    return [f'<desc>{escape(", ".join(counts))}</desc>', *body], height


def subsystem_details(subsystems):
    sections = ['<section id="subsystems"><h2>Subsystem progress</h2>',
                '<p>Each bar counts parity checklist items with a linked test in this branch. '
                'Pages checks for the test in source. Test results are reported by CI.</p>']
    for label, tasks, goals in subsystems:
        done = sum(evidence is not None for _, evidence in tasks)
        sections.append(f"<details><summary>{escape(label)} ({done}/{len(tasks)})</summary><ul>")
        for title, evidence in tasks:
            status = f'<a href="{escape(evidence)}">Test coverage</a>' if evidence else "Awaiting evidence"
            sections.append(f"<li>{escape(title)} — {status}</li>")
        sections.append("</ul>")
        if goals:
            sections.append("<p>Beyond parity</p><ul>")
            sections.extend(f"<li>{escape(goal)}</li>" for goal in goals)
            sections.append("</ul>")
        sections.append("</details>")
    return "\n".join([*sections, "</section>"])


PERFORMANCE_METRICS = (
    ("fps", "Average FPS", "#58a6ff"),
    ("vram_gib", "Peak VRAM (GiB)", "#d2a8ff"),
    ("ram_gib", "Peak RAM (GiB)", "#56d364"),
)


def load_performance(root):
    path = root / "tools" / "performance_history.json"
    if not path.is_file():
        return {"samples": []}
    history = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_json_keys)
    if not isinstance(history, dict) or not isinstance(history.get("samples"), list):
        raise ValueError(f"{path}: expected a samples list")
    if history["samples"] and any(not isinstance(history.get(key), str) or not history[key].strip()
                                  for key in ("scenario", "configuration")):
        raise ValueError(f"{path}: samples require a scenario and configuration")
    previous_day = ""
    for sample in history["samples"]:
        if not isinstance(sample, dict):
            raise ValueError(f"{path}: expected a sample object")
        day = sample.get("date", "")
        commit = sample.get("commit", "")
        values = [sample.get(key) for key, _, _ in PERFORMANCE_METRICS]
        if not isinstance(day, str) or not re.fullmatch(r"\d{4}-\d{2}-\d{2}", day) or day <= previous_day:
            raise ValueError(f"{path}: sample dates must be unique and ascending (YYYY-MM-DD)")
        date.fromisoformat(day)
        if not isinstance(commit, str) or not re.fullmatch(r"[0-9a-f]{40}", commit):
            raise ValueError(f"{path}: expected a full commit SHA for {day}")
        if any(type(value) not in (int, float) or not math.isfinite(value) or value <= 0 for value in values):
            raise ValueError(f"{path}: expected positive FPS, VRAM and RAM values for {day}")
        previous_day = day
    return history


def performance_chart(history, width, top):
    samples = history["samples"]
    body = [plain_text(16, top + 20, "Performance history", 18)]
    if not samples:
        for index, (_, label, _) in enumerate(PERFORMANCE_METRICS):
            x = 16 + index * width / 3
            body.extend([plain_text(x, top + 47, label, 15),
                         plain_text(x, top + 67, "Awaiting xbox2xbox measurements", 13)])
        return body, 84

    days = [date.fromisoformat(sample["date"]).toordinal() for sample in samples]
    body.append(plain_text(16, top + 35, history["scenario"], 12))
    panel_width = width / 3
    for index, (key, label, color) in enumerate(PERFORMANCE_METRICS):
        left, right = 46 + index * panel_width, (index + 1) * panel_width - 24
        upper, lower = top + 67, top + 155
        peak = max(sample[key] for sample in samples)
        body.append(plain_text(left - 30, top + 48, label, 15))
        for y, tick in ((upper, f"{peak:g}"), (lower, "0")):
            body.extend([rect(left, y, right - left, 1, TODO_COLOR, 0),
                         plain_text(left - 4, y + 4, tick, 11, "end")])
        points = []
        for day, sample in zip(days, samples):
            x = left + (right - left) * (day - days[0]) / (days[-1] - days[0]) if len(days) > 1 else (left + right) / 2
            y = lower - (lower - upper) * sample[key] / peak
            points.append((x, y))
        coordinates = " ".join(f"{x:.2f},{y:.2f}" for x, y in points)
        if len(points) > 1:
            body.append(f'<polyline points="{coordinates}" fill="none" stroke="{color}" stroke-width="2"/>')
        for (x, y), sample in zip(points, samples):
            body.append(f'<circle cx="{x:.2f}" cy="{y:.2f}" r="4" fill="{color}">'
                        f'<title>{sample["date"]} · {label} · {sample[key]:g}</title></circle>')
        body.append(plain_text(points[0][0], lower + 20, samples[0]["date"], 11,
                               "start" if len(points) > 1 else "middle"))
        if len(points) > 1:
            body.append(plain_text(right, lower + 20, samples[-1]["date"], 11, "end"))
    return body, 192


def performance_details(history):
    parts = ['<section id="performance"><h2>Performance history</h2>',
             '<p>Each point represents one xbox2xbox run of the same scene on the same hardware and settings. '
             'FPS is presented frames divided by elapsed time. VRAM is peak process-local GPU memory usage. '
             'RAM is peak private committed memory for the process. Memory peaks show the measured usage '
             'for the run. Establishing minimum hardware requirements takes controlled runs under memory limits.</p>']
    if history["samples"]:
        parts.append(f'<p>{escape(history["scenario"])} · {escape(history["configuration"])}</p>')
        parts.append('<table><tr><th>Date and commit</th><th>FPS</th><th>VRAM (GiB)</th><th>RAM (GiB)</th></tr>')
        repository = escape(SOURCE.split("/blob/", 1)[0])
        for sample in history["samples"]:
            commit = sample["commit"]
            values = "".join(f"<td>{sample[key]:g}</td>" for key, _, _ in PERFORMANCE_METRICS)
            parts.append(f'<tr><td><a href="{repository}/commit/{commit}">{sample["date"]} '
                         f'({commit[:7]})</a></td>{values}</tr>')
        parts.append("</table>")
    else:
        parts.append("<p>Awaiting the first measured xbox2xbox run.</p>")
    return "\n".join([*parts, "</section>"])


def title_details(games):
    sections = ['<section id="titles"><h2>Game progress</h2>',
                '<p>Each bar counts a title\'s checklist steps that carry a linked test in this branch. '
                'A step closes only with a test; the titles badge counts a title as running only when an '
                'accepted run is recorded, so a filled checklist never claims that the title runs.</p>']
    for name, tasks, accepted in games:
        done = sum(evidence is not None for _, evidence in tasks)
        sections.append(f"<details><summary>{escape(name)} ({done}/{len(tasks)})</summary><ul>")
        for title, evidence in tasks:
            status = f'<a href="{escape(evidence)}">Test coverage</a>' if evidence else "Awaiting evidence"
            sections.append(f"<li>{escape(title)} — {status}</li>")
        state = "accepted run recorded" if accepted else "no accepted run yet"
        sections.append(f"</ul><p>{state}</p></details>")
    return "\n".join([*sections, "</section>"])


def page(exports, shaders, gpu, console, subsystems, performance, games=None):
    if games is None:
        games = list(title_tasks(ROOT))
    missing = sorted(name for group in shaders["groups"] for name in group["todo_names"])
    ref = escape(os.environ.get("X2X_PROGRESS_REF", "main"))
    analysed = ", ".join(console_title_usage()[1])
    return "\n".join([
        '<!DOCTYPE html>',
        '<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">',
        '<meta name="color-scheme" content="light dark"><title>xbox2xbox progress</title>',
        '<style>:root{color-scheme:light dark}body{font-family:sans-serif;max-width:1000px;margin:auto;padding:16px}'
        'img{max-width:100%}table{border-collapse:collapse}th,td{border:1px solid #888;padding:2px 8px}'
        'td+td,th+th{text-align:right}code{word-break:break-word}</style>',
        '</head><body>',
        '<h1>xbox2xbox progress</h1>',
        '<img src="progress.svg" alt="progress map">',
        '<p>Each treemap square is one item: green when implemented, amber when it exists only as a stub, '
        'grey when not present. A colour key under each heading lists the states in that section.</p>',
        f'<p>Generated by <a href="{SOURCE}/tools/progress.py">tools/progress.py</a> for <code>{ref}</code> '
        'after relevant pushes, daily, and when the Pages workflow is run manually. '
        'Raw numbers: <a href="progress.json">progress.json</a>. <a href="history.html">Progress history</a> (one point per day).</p>',
        subsystem_details(subsystems),
        title_details(games),
        performance_details(performance),
        table("HLE exports", "Module", exports),
        '<p>The total is the reference layer\'s declared console API surface '
        f'(<a href="{SOURCE}/tools/hle_surface.txt">tools/hle_surface.txt</a>), so the map shows the whole planned '
        'surface. An export is implemented when our <code>hle_export!</code> registration in '
        f'<a href="{SOURCE}/crates/x2x-hle/src/modules">crates/x2x-hle/src/modules</a> has a body that '
        'is not a stub. A stub only returns <code>E_NOTIMPL</code> (directly or through <code>fail</code>), calls '
        '<code>missing</code>, or is <code>unimplemented!</code>/<code>todo!</code>. '
        'These numbers are counted from the code, not from playing games, so they say nothing about whether a game runs.</p>',
        table("GFX10 opcodes decoded", "Encoding", shaders),
        f'<p>The total is the AMD RDNA 1 + RDNA 2 instruction list (<a href="{SOURCE}/tools/rdna_isa.txt">tools/rdna_isa.txt</a>). '
        f'An opcode is decoded when the <a href="{SOURCE}/crates/x2x-shader/src/gfx10">decoder</a> tables recognize it; '
        'decoded does not mean the translation to DXIL is implemented or correct. '
        'Decoder names not present in AMD\'s public list are not counted.</p>',
        names_list("Reference opcodes not decoded yet", missing),
        names_list("Decoder names outside the reference list", shaders["extra"]),
        table("D3D12.X methods", "Module", gpu),
        f'<p>The total is the reference layer\'s exposed D3D12.X vtable surface '
        f'(<a href="{SOURCE}/tools/d3d12x_surface.txt">tools/d3d12x_surface.txt</a>), so the map shows the whole '
        'planned surface. A method is implemented when its vtable slot in '
        f'<a href="{SOURCE}/crates/x2x-gpu/src">crates/x2x-gpu/src</a> is wired to a real function '
        '(<code>f[slot] = ...</code>); the base object methods count too. A slot left unwired logs and fails, so it '
        'counts as not implemented. Wired does not mean the method is correct or complete.</p>',
        table("Xbox console libraries", "Library", console),
        f'<p>The total is the console-only export-name surface of the console OS DLLs analysed by '
        f'<a href="https://github.com/omonkeyz/xbox-emulator/blob/a618736df799d21d9a565d08893355fc3c96fdf5/tools/progress/data/console_exports.json">'
        f'omonkeyz/xbox-emulator</a> (GPL-3.0): every export a same-named PC System32 DLL lacks, across '
        f'{len(console["groups"])} libraries. The dataset holds names only and is reproduced byte-for-byte in '
        f'<a href="{SOURCE}/tools/progress/data">tools/progress/data</a>, with the owner-approved policy exception. '
        f'An export counts as implemented when our HLE implements an export of that exact name; a stub body is amber. '
        f'A cell is lighter when one of the analysed titles ({escape(analysed)}) imports it, so the light cells show '
        'where the platform is actually exercised; the shading never changes the count.</p>',
        '</body></html>',
    ]) + "\n"


SITE_REPORTS = ("progress.json", "badge-exports.svg", "badge-shaders.svg", "badge-gpu.svg",
                "badge-console.svg", "badge-parity.svg", "badge-titles.svg",
                "progress.svg", "progress.html", "index.html")


def require_distinct_reports(output):
    paths = [output / name for name in SITE_REPORTS]
    for index, path in enumerate(paths):
        if not path.exists():
            continue
        if not path.is_file():
            raise ValueError(f"{path}: report destination must be a regular file")
        for other in paths[index + 1:]:
            if other.exists() and path.samefile(other):
                raise ValueError(f"{path.name} and {other.name} in {output} are the same file")
    targets = [os.path.normcase(os.path.realpath(path)) for path in paths]
    for index, target in enumerate(targets):
        if target in targets[index + 1:]:
            raise ValueError(f"generated reports in {output} alias each other")


def site_data(exports, shaders, gpu, console):
    return {"exports": exports, "shaders": shaders, "gpu": gpu, "console": console}


def parity_metric(subsystems):
    done = sum(evidence is not None for _, tasks, _ in subsystems for _, evidence in tasks)
    total = sum(len(tasks) for _, tasks, _ in subsystems)
    return {"done": done, "total": total, "percent": round(100 * done / total, 2) if total else 0}


def titles_metric(games):
    running = sum(accepted for _, _, accepted in games)
    return {"done": running, "total": len(games), "percent": round(100 * running / len(games), 2) if games else 0}


def write_site(output, exports, shaders, gpu, console, root):
    performance = load_performance(root)
    games = list(title_tasks(root))
    output.mkdir(parents=True, exist_ok=True)
    require_distinct_reports(output)
    (output / "progress.json").write_text(json.dumps(site_data(exports, shaders, gpu, console), indent=2), encoding="utf-8")
    (output / "badge-exports.svg").write_text(badge("HLE exports*", exports), encoding="utf-8")
    (output / "badge-shaders.svg").write_text(badge("GFX10 decoded", shaders), encoding="utf-8")
    (output / "badge-gpu.svg").write_text(badge("D3D12.X methods", gpu), encoding="utf-8")
    (output / "badge-console.svg").write_text(badge("console exports", console), encoding="utf-8")
    subsystems = list(subsystem_tasks(root))
    parity = parity_metric(subsystems)
    (output / "badge-parity.svg").write_text(
        badge("parity items", parity, f'{parity["done"]}/{parity["total"]}'), encoding="utf-8")
    titles = titles_metric(games)
    (output / "badge-titles.svg").write_text(
        badge("titles running", titles, f'{titles["done"]}/{titles["total"]}'), encoding="utf-8")
    (output / "progress.svg").write_text(render(exports, shaders, gpu, console, subsystems, performance, games) + "\n", encoding="utf-8")
    (output / "progress.html").write_text(page(exports, shaders, gpu, console, subsystems, performance, games), encoding="utf-8")
    (output / "index.html").write_text(
        '<!DOCTYPE html><html lang="en"><head><meta charset="utf-8">'
        '<meta http-equiv="refresh" content="0; url=progress.html"><title>xbox2xbox</title></head>'
        '<body><p><a href="progress.html">xbox2xbox progress</a></p></body></html>\n', encoding="utf-8")


def names(data, state):
    return {(g["name"], n) for g in data["groups"] for n in g.get(f"{state}_names", [])}


def details(icon, title, column, items):
    if not items:
        return []
    rows = [f"<details>\n<summary>{icon} {len(items)} {title}</summary>\n", f"| {column} | Name |", "| - | - |"]
    rows += [f"| {group} | `{name}` |" for group, name in sorted(items)[:REPORT_ROWS]]
    if len(items) > REPORT_ROWS:
        rows.append(f"| ... | {len(items) - REPORT_ROWS} more |")
    return rows + ["\n</details>"]


def exact_delta(base, head):
    try:
        return Fraction(100 * head["done"], head["total"]) - Fraction(100 * base["done"], base["total"])
    except (KeyError, TypeError, ZeroDivisionError):
        return None


def small_delta(delta):
    text = f"{float(delta):+.4f}"
    if float(text) == 0:
        return f'{"+" if delta > 0 else "-"}<0.0001'
    return text.rstrip("0")


def compare(title, column, unit, base, head):
    base_done, head_done = names(base, "done"), names(head, "done")
    base_all = base_done | names(base, "partial") | names(base, "todo")
    head_all = head_done | names(head, "partial") | names(head, "todo")
    implemented, declared = head_done - base_done, head_all - base_all - head_done
    regressed, removed = base_done & (head_all - head_done), base_all - head_all
    if not (implemented or declared or regressed or removed):
        return []
    delta = round(head["percent"] - base["percent"], 2)
    exact = exact_delta(base, head) if delta == 0 else None
    shown = small_delta(exact) if exact else f"{delta:+}"
    icon = "📈" if (exact or delta) > 0 else "📉" if (exact or delta) < 0 else "➖"
    counts = [f"{n:+} {label}" for n, label in ((len(implemented), "implemented"), (len(declared), "declared"),
                                                (-len(regressed), "reverted"), (-len(removed), "removed")) if n]
    unit = unit[:-1] if len(implemented) + len(declared) + len(regressed) + len(removed) == 1 else unit
    changes = f', {", ".join(counts)} {unit}' if counts else ""
    lines = [f'{icon} **{title}**: {head["percent"]}% ({shown}%{changes})', ""]
    lines += details("✅", "implemented", column, implemented)
    lines += details("🆕", "declared as stubs", column, declared)
    lines += details("⚠️", "went back to stubs", column, regressed)
    lines += details("🗑️", "removed", column, removed)
    return lines + [""]


def module_progress(group):
    if group is None:
        return "Not present", None
    total = group_total(group)
    if not total:
        return "No exports", None
    percent = 100 * group["done"] / total
    return f'{group["done"]}/{total} ({percent:.2f}%)', percent


def percent_change(old_percent, new_percent):
    if old_percent is None or new_percent is None:
        return "n/a"
    return f'{round(new_percent - old_percent, 2) or 0:+.2f}%'


def module_report(base, head):
    before, after = ({group["name"]: group for group in data["groups"]} for data in (base, head))
    fields = ("done", "partial", "todo", "done_names", "partial_names", "todo_names")
    rows = []
    for name in sorted(before.keys() | after.keys(), key=str.casefold):
        old, new = before.get(name), after.get(name)
        if old is not None and new is not None and all(old.get(field) == new.get(field) for field in fields):
            continue
        old_text, old_percent = module_progress(old)
        new_text, new_percent = module_progress(new)
        delta = percent_change(old_percent, new_percent)
        if delta == "+0.00%":
            exact = exact_delta({"done": old["done"], "total": group_total(old)},
                                {"done": new["done"], "total": group_total(new)})
            if exact:
                delta = f"{small_delta(exact)}%"
        rows.append(f"| {name} | {old_text} | {new_text} | {delta} |")
    if not rows:
        return []
    lines = ["#### Changed modules (implemented exports)", "",
             "| Module | Before | After | Change |", "| - | - | - | - |"] + rows[:REPORT_ROWS]
    if len(rows) > REPORT_ROWS:
        lines.append(f"| ... | {len(rows) - REPORT_ROWS} more modules | | |")
    return lines + [""]


def report(base, head):
    lines = compare("HLE exports", "Module", "exports", base["exports"], head["exports"])
    lines += module_report(base["exports"], head["exports"])
    lines += compare("GFX10 opcodes decoded", "Encoding", "opcodes", base["shaders"], head["shaders"])
    lines += compare("D3D12.X methods", "Module", "methods", base["gpu"], head["gpu"])
    if "console" in base and "console" in head:
        lines += compare("Xbox console libraries", "Library", "exports", base["console"], head["console"])
    return "\n".join(lines)


def validate_metric(data, label, with_extra=False):
    if not isinstance(data, dict):
        raise ValueError(f"{label} must be an object")
    required = {"done", "partial", "total", "percent", "groups"}
    allowed = required | {"extra"} if with_extra else required
    if not required <= data.keys() <= allowed:
        raise ValueError(f"{label} has unexpected fields")
    done, partial, total, percent = data["done"], data["partial"], data["total"], data["percent"]
    if any(type(value) is not int for value in (done, partial, total)) or not 0 <= done + partial <= total:
        raise ValueError(f"{label} has invalid counts")
    if type(percent) not in (int, float) or percent != (round(100 * done / total, 2) if total else 0):
        raise ValueError(f"{label} percent does not match its counts")
    if not isinstance(data["groups"], list):
        raise ValueError(f"{label} groups must be a list")
    seen, group_done, group_partial, group_total = set(), 0, 0, 0
    for group in data["groups"]:
        if not isinstance(group, dict) or group.keys() != {"name", "label", "done", "partial", "todo",
                                                          "done_names", "partial_names", "todo_names"}:
            raise ValueError(f"{label} has a malformed group")
        name = group["name"]
        if not isinstance(name, str) or not name or name in seen:
            raise ValueError(f"{label} has a duplicate or empty group name")
        seen.add(name)
        if not isinstance(group["label"], str):
            raise ValueError(f"{label} group {name} has a non-string label")
        gdone, gpartial, gtodo = group["done"], group["partial"], group["todo"]
        if any(type(value) is not int or value < 0 for value in (gdone, gpartial, gtodo)):
            raise ValueError(f"{label} group {name} has invalid counts")
        for state, count in (("done", gdone), ("partial", gpartial), ("todo", gtodo)):
            value = group[f"{state}_names"]
            if not isinstance(value, list) or len(value) != count or any(not isinstance(n, str) for n in value):
                raise ValueError(f"{label} group {name} {state}_names does not match its count")
        group_done += gdone
        group_partial += gpartial
        group_total += gdone + gpartial + gtodo
    if (group_done, group_partial, group_total) != (done, partial, total):
        raise ValueError(f"{label} groups do not sum to its totals")
    if with_extra and (not isinstance(data["extra"], list) or any(not isinstance(n, str) for n in data["extra"])):
        raise ValueError(f"{label} extra must be a list of names")


def validate_snapshot(snapshot):
    if (not isinstance(snapshot, dict)
            or not {"exports", "shaders", "gpu"} <= snapshot.keys() <= {"exports", "shaders", "gpu", "console"}):
        raise ValueError("snapshot must hold exports, shaders and gpu (console optional)")
    validate_metric(snapshot["exports"], "exports")
    validate_metric(snapshot["shaders"], "shaders", with_extra=True)
    validate_metric(snapshot["gpu"], "gpu")
    if "console" in snapshot:
        validate_metric(snapshot["console"], "console")


def main(argv=None):
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="backslashreplace")
    if hasattr(sys.stderr, "reconfigure"):
        sys.stderr.reconfigure(encoding="utf-8", errors="backslashreplace")
    global HLE, OPCODES, GPU
    previous = HLE, OPCODES, GPU
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("output", type=Path, nargs="?")
    parser.add_argument("--root", type=Path, help="source tree to measure instead of the one containing this script")
    parser.add_argument("--compare", type=Path, nargs=2, metavar=("BASE", "HEAD"),
                        help="print a markdown report of the changes between two progress.json files")
    parser.add_argument("--module", action="append", metavar="NAME",
                        help="limit export counts to these x2x-hle modules; repeat to include several. Shader and D3D12.X counts stay complete")
    parser.add_argument("--json", action="store_true",
                        help="print the progress.json object to stdout instead of the summary lines")
    try:
        args = parser.parse_args(argv)
        if args.compare:
            if args.module or args.json:
                parser.error("--compare does not combine with --module or --json")
            snapshots = []
            for path in args.compare:
                try:
                    snapshots.append(json.loads(path.read_text(encoding="utf-8-sig"), object_pairs_hook=unique_json_keys))
                except (OSError, ValueError, RecursionError) as error:
                    parser.error(f"{path}: {error}")
            for path, snapshot in zip(args.compare, snapshots):
                try:
                    validate_snapshot(snapshot)
                except ValueError as error:
                    parser.error(f"{path}: {error}")
            base, head = snapshots
            print(report(base, head), end="")
            return 0
        if not args.output and not (args.module or args.json):
            parser.error("the output directory is required")
        if args.root:
            HLE = args.root / "crates" / "x2x-hle" / "src" / "modules"
            OPCODES = args.root / "crates" / "x2x-shader" / "src" / "gfx10" / "opcodes.rs"
            GPU = args.root / "crates" / "x2x-gpu" / "src"
        try:
            exports = against_surface(collect_exports(), load_surface(HLE_SURFACE))
            shaders = collect_shaders()
            gpu = against_surface(collect_gpu(), load_surface(GPU_SURFACE))
            console = collect_console(*export_state_names(exports))
        except OSError as error:
            parser.error(f"{args.root or ROOT} is not a source tree: {error.filename}: {error.strerror}")
        except ValueError as error:
            parser.error(f"{args.root or ROOT} is not a source tree: {error}")
        try:
            exports = select_exports(exports, args.module or [])
        except ValueError as error:
            parser.error(str(error))
        if args.output:
            try:
                write_site(args.output, exports, shaders, gpu, console, args.root or ROOT)
            except ValueError as error:
                parser.error(str(error))
            except OSError as error:
                parser.error(f"{args.output}: {error.strerror or error}")
        if args.json:
            print(json.dumps(site_data(exports, shaders, gpu, console), indent=2))
        else:
            print(f'exports {exports["done"]}/{exports["total"]} ({exports["percent"]}%)')
            print(f'GFX10 opcodes decoded {shaders["done"]}/{shaders["total"]} ({shaders["percent"]}%)')
            print(f'D3D12.X methods {gpu["done"]}/{gpu["total"]} ({gpu["percent"]}%)')
            print(f'Xbox console libraries {console["done"]}/{console["total"]} ({console["percent"]}%)')
        return 0
    finally:
        HLE, OPCODES, GPU = previous


if __name__ == "__main__":
    raise SystemExit(main())
