"""Resolve the TrixDB frames of samply CPU profiles through the build's PDB.

samply 0.13 on Windows did not read the 680 MB PDB of the symbolized build: its
sidecar names every function of query_patterns.exe `fun_<rva>`. This resolves
those addresses with Windows' own dbghelp and writes the names to
`cpu/query_patterns.symbols.json`, so `analyze.py` and later readers need
neither the PDB nor Windows. Inlined callees are not expanded: a frame is named
after the function its code was compiled into.

    python -B bench/campaign3/symbolize_cpu.py <evidence dir> [<query_patterns.exe>]
"""

import ctypes
import ctypes.wintypes as wt
import gzip
import json
import os
import sys

ROOT = sys.argv[1]
EXE = os.path.abspath(sys.argv[2] if len(sys.argv) > 2 else os.path.join(
    os.path.dirname(__file__), "..", "target", "prof", "release", "query_patterns.exe"))
CPU = os.path.join(ROOT, "cpu")
MODULE = "query_patterns.exe"
BASE = 0x10000000


class SymbolInfo(ctypes.Structure):
    _fields_ = [("SizeOfStruct", wt.ULONG), ("TypeIndex", wt.ULONG), ("Reserved", ctypes.c_uint64 * 2),
                ("Index", wt.ULONG), ("Size", wt.ULONG), ("ModBase", ctypes.c_uint64), ("Flags", wt.ULONG),
                ("Value", ctypes.c_uint64), ("Address", ctypes.c_uint64), ("Register", wt.ULONG),
                ("Scope", wt.ULONG), ("Tag", wt.ULONG), ("NameLen", wt.ULONG), ("MaxNameLen", wt.ULONG),
                ("Name", ctypes.c_char * 2048)]


class Guid(ctypes.Structure):
    _fields_ = [("Data1", wt.DWORD), ("Data2", wt.WORD), ("Data3", wt.WORD), ("Data4", ctypes.c_ubyte * 8)]


class ModuleInfo(ctypes.Structure):
    _fields_ = [("SizeOfStruct", wt.DWORD), ("BaseOfImage", ctypes.c_uint64), ("ImageSize", wt.DWORD),
                ("TimeDateStamp", wt.DWORD), ("CheckSum", wt.DWORD), ("NumSyms", wt.DWORD),
                ("SymType", wt.DWORD), ("ModuleName", ctypes.c_char * 32), ("ImageName", ctypes.c_char * 256),
                ("LoadedImageName", ctypes.c_char * 256), ("LoadedPdbName", ctypes.c_char * 256),
                ("CVSig", wt.DWORD), ("CVData", ctypes.c_char * 780), ("PdbSig", wt.DWORD),
                ("PdbSig70", Guid), ("PdbAge", wt.DWORD), ("PdbUnmatched", wt.BOOL),
                ("DbgUnmatched", wt.BOOL), ("LineNumbers", wt.BOOL), ("GlobalSymbols", wt.BOOL),
                ("TypeInfo", wt.BOOL), ("SourceIndexed", wt.BOOL), ("Publics", wt.BOOL),
                ("MachineType", wt.DWORD), ("Reserved", wt.DWORD)]


def breakpad_id(info):
    g = info.PdbSig70
    return (f"{g.Data1:08X}{g.Data2:04X}{g.Data3:04X}" + "".join(f"{b:02X}" for b in g.Data4)
            + f"{info.PdbAge:X}")


def profile_addresses():
    """Every distinct query_patterns.exe frame address across the profiles, and its breakpad id."""
    addresses, ids = set(), set()
    for name in sorted(os.listdir(CPU)):
        if not name.endswith(".json.gz"):
            continue
        with gzip.open(os.path.join(CPU, name), "rt", encoding="utf-8") as f:
            profile = json.load(f)
        libs = profile["libs"]
        targets = {i for i, lib in enumerate(libs) if lib.get("name") == MODULE}
        ids.update(libs[i].get("breakpadId") for i in targets)
        for thread in profile["threads"]:
            frames, funcs, resources = thread["frameTable"], thread["funcTable"], thread["resourceTable"]
            for frame in range(frames["length"]):
                resource = funcs["resource"][frames["func"][frame]]
                if resource is not None and resource >= 0 and resources["lib"][resource] in targets:
                    addresses.add(frames["address"][frame])
    return addresses, ids


def main():
    addresses, ids = profile_addresses()
    dbghelp = ctypes.WinDLL("dbghelp.dll")
    dbghelp.SymLoadModuleEx.restype = ctypes.c_uint64
    dbghelp.SymLoadModuleEx.argtypes = [wt.HANDLE, wt.HANDLE, ctypes.c_char_p, ctypes.c_char_p,
                                        ctypes.c_uint64, wt.DWORD, ctypes.c_void_p, wt.DWORD]
    dbghelp.SymFromAddr.argtypes = [wt.HANDLE, ctypes.c_uint64, ctypes.POINTER(ctypes.c_uint64),
                                    ctypes.POINTER(SymbolInfo)]
    dbghelp.SymGetModuleInfo64.argtypes = [wt.HANDLE, ctypes.c_uint64, ctypes.POINTER(ModuleInfo)]
    process = wt.HANDLE(0x7E57)  # any unique value: no live process is inspected
    dbghelp.SymSetOptions(0x2 | 0x10)  # undecorate, line numbers; load the PDB now
    if not dbghelp.SymInitialize(process, os.path.dirname(EXE).encode(), False):
        raise SystemExit("SymInitialize failed")
    base = dbghelp.SymLoadModuleEx(process, None, EXE.encode(), None, BASE, 0, None, 0)
    if not base:
        raise SystemExit(f"could not load {EXE}")
    info = ModuleInfo()
    info.SizeOfStruct = ctypes.sizeof(ModuleInfo)
    if not dbghelp.SymGetModuleInfo64(process, base, ctypes.byref(info)):
        raise SystemExit(f"SymGetModuleInfo64 failed: {ctypes.GetLastError()}")
    built = breakpad_id(info)
    if ids != {built}:
        raise SystemExit(f"binary {built} does not match the profiled build {sorted(ids)}")
    names, unresolved = {}, 0
    symbol = SymbolInfo()
    for address in sorted(addresses):
        symbol.SizeOfStruct = 88  # sizeof(SYMBOL_INFO) with its one-character name
        symbol.MaxNameLen = 2047
        displacement = ctypes.c_uint64()
        if dbghelp.SymFromAddr(process, base + address, ctypes.byref(displacement), ctypes.byref(symbol)):
            names[f"{address:x}"] = symbol.Name.decode("utf-8", "replace")
        else:
            unresolved += 1
    dbghelp.SymCleanup(process)
    out = os.path.join(CPU, "query_patterns.symbols.json")
    with open(out, "w", encoding="utf-8") as f:
        json.dump({"module": MODULE, "breakpad_id": built, "pdb": info.LoadedPdbName.decode(),
                   "note": "frame address (hex RVA) -> function; inlined callees not expanded",
                   "names": names}, f, indent=0, sort_keys=True)
    print(f"{len(names)} addresses resolved, {unresolved} unresolved -> {out}")


main()
