#!/usr/bin/env python3
"""Write THIRD-PARTY-NOTICES.txt: the licences of everything in the Linux download.

Run it from the project's folder after a change to Cargo.lock. It stops if a crate has no licence
text: add the one from the crate's own repository as licenses/upstream/<crate>.txt.
(The notices of Rust's standard library, `$(rustc --print sysroot)/share/doc/rust/
COPYRIGHT-library.html`, go into the download beside this file.)
"""
import collections
import json
import pathlib
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
TARGET = "x86_64-unknown-linux-gnu"
NAMED = re.compile(r"^(un)?licen[cs]e|^copying|^notice|^copyright|^authors|^(ofl|ufl)\.txt|licen[cs]e\.txt$|^Hack-Regular\.txt$", re.I)
SKIP = {"tests", "test", "examples", "benches", "fuzz", "target", "node_modules", ".git"}
CODE = {".rs", ".py", ".toml", ".yml", ".yaml", ".json", ".sh", ".hbs", ".c", ".h"}
UPSTREAM = ROOT / "licenses" / "upstream"


def linked():
    """The crates that are linked in: not those that only run while building."""
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", TARGET]
    meta = json.loads(subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True, check=True).stdout)
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    root, seen = meta["resolve"]["root"], set()
    todo = [root]
    while todo:
        crate = todo.pop()
        if crate in seen:
            continue
        seen.add(crate)
        for dep in nodes[crate]["deps"]:
            macro = any("proc-macro" in t["kind"] for t in packages[dep["pkg"]]["targets"])
            if not macro and any(k["kind"] is None for k in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    seen.discard(root)
    return sorted((packages[i] for i in seen), key=lambda p: (p["name"], p["version"]))


def texts(package):
    """Its licence texts: its own, else its git repository's or those kept here."""
    folder = pathlib.Path(package["manifest_path"]).parent
    found = []
    for f in sorted(folder.rglob("*")):
        rel = f.relative_to(folder)
        inside = any(part.upper() == "LICENSES" for part in rel.parts[:-1])
        if f.is_file() and not SKIP & set(rel.parts) and f.suffix not in CODE and (NAMED.search(f.name) or inside):
            found.append(f)
    own = any(len(f.relative_to(folder).parts) == 1 for f in found)
    kept = UPSTREAM / (("accesskit" if package["name"].startswith("accesskit") else package["name"]) + ".txt")
    if kept.exists():
        found.append(kept)
    elif not own and (package["source"] or "").startswith("git+"):
        for parent in folder.parents:
            at_root = [f for f in sorted(parent.iterdir()) if f.is_file() and re.match(r"licen[cs]e|copying", f.name, re.I)]
            if at_root:
                found += at_root
                break
            if (parent / ".git").exists():
                break
    if not found and re.search(r"\bApache-2\.0\b", package["license"] or ""):
        found.append(ROOT / "LICENSE-APACHE")  # (the licence chosen for it; it has no notice of its own)
    return found


def clean(text):
    return "\n".join(line.rstrip() for line in text.replace("\r\n", "\n").replace("\f", "\n").strip().split("\n"))


def main():
    crates = linked()
    used = collections.OrderedDict()  # text -> crates
    missing, protocols = [], collections.OrderedDict()
    for p in crates:
        name = f'{p["name"]} {p["version"]}'
        found = texts(p)
        if not found:
            missing.append(f'{name} ({p["license"]})')
        for f in found:
            used.setdefault(clean(f.read_text(encoding="utf-8", errors="replace")), []).append(name)
        if p["name"].startswith("wayland-"):
            for xml in sorted(pathlib.Path(p["manifest_path"]).parent.rglob("*.xml")):
                for notice in re.findall(r"<copyright>(.*?)</copyright>", xml.read_text(encoding="utf-8"), re.S):
                    notice = clean(re.sub(r"<!\[CDATA\[|\]\]>", "", notice))
                    protocols.setdefault("\n".join(x.strip() for x in notice.split("\n")), []).append(xml.name)
    if missing:
        sys.exit("No licence text for:\n  " + "\n  ".join(missing))

    line = "=" * 80
    out = [
        "hdrview: third-party notices",
        "",
        "hdrview's own code is under the MIT License or the Apache License 2.0, at your option",
        "(LICENSE-MIT, LICENSE-APACHE), except for the file below that is from LibRaw.",
        "The Linux download also has the following in it, under their own licences. Where there is",
        "a choice of licences, hdrview uses the permissive one.",
        "Made by tools/third_party_notices.py. Rust's standard library has its own file:",
        "licenses/rust-standard-library.html in the download.",
        "",
        line,
        "LibRaw",
        line,
        "src/decode/adobe_coeff.rs is made from a table of LibRaw (https://www.libraw.org), which is",
        "under LGPL-2.1 or CDDL-1.0. hdrview uses it under CDDL-1.0 (licenses/CDDL-1.0.txt); that",
        "file's source is at https://github.com/JordyUSA/hdrview. LibRaw's notice:",
        "",
        clean((ROOT / "licenses" / "LibRaw-COPYRIGHT.txt").read_text()),
        "",
        line,
        "LightCraft",
        line,
        "Copyright (c) 2026 ArtCraft Team and the LightCraft contributors, MIT or Apache-2.0",
        "(https://github.com/JordyUSA/lightcraft). src/present.rs is adapted from its",
        "lightcraft-hdr-display, with changes. Its camera colour matrices (lightcraft-raw's",
        "spectral_table.rs) were fitted from rawtoaces-data 1.1.0 of the Academy Software Foundation",
        "(https://github.com/AcademySoftwareFoundation/rawtoaces-data, Apache-2.0) and the CIE 1931",
        "colour-matching functions in it (CIE, https://cie.co.at, CC BY 4.0:",
        "https://creativecommons.org/licenses/by/4.0/). The data was changed by that fitting.",
        "",
        line,
        "Independent JPEG Group",
        line,
        "This software is based in part on the work of the Independent JPEG Group (jpeg-encoder).",
        "",
        line,
        "Wayland protocols",
        line,
        "Code for these protocols is generated from their descriptions, which are in the wayland-*",
        "crates (https://crates.io, at the versions listed below). One in use, KDE's blur.xml, is",
        "under LGPL-2.1-or-later (its text is further below): its source is in",
        "wayland-protocols-plasma, and hdrview can be built again with a changed one from its own",
        "source (https://github.com/JordyUSA/hdrview). Not all of the others are in use.",
    ]
    for notice, files in protocols.items():
        out += ["", "--- " + ", ".join(sorted(set(files))), notice]
    out += ["", line, f"Crates ({len(crates)})", line]
    out += [f'{p["name"]} {p["version"]}: {p["license"]}' + (f' ({p["repository"]})' if p["repository"] else "") for p in crates]
    out += ["", line, "Licence texts and notices, with the crates they are for", line]
    for text, names in used.items():
        out += ["", "-" * 80, ", ".join(sorted(set(names))), "-" * 80, text]
    (ROOT / "THIRD-PARTY-NOTICES.txt").write_text("\n".join(out) + "\n", encoding="utf-8")
    print(f"{len(crates)} crates, {len(used)} texts, {len(protocols)} protocol notices")


main()
