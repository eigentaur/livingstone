#!/usr/bin/env python3
"""Write the licenses of everything built into Livingstone, as one page.

    tools/licenses.py TARGET OUT.html     # TARGET as Cargo names it: aarch64-apple-darwin

tools/bundle.sh puts it in the app (Help > Open Source Licenses) and tools/web.sh in the
browser demo. Made from Cargo.lock at every build, so it is never checked in.
"""
import collections
import html
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LICENSE_FILE = re.compile(r"(licen[sc]e|copying|copyright|notice|unlicense|ofl)([-_.].*)?$", re.I)
# The usual files. Another one, such as LICENSE-LUCIDE, is about something inside.
USUAL = re.compile(r"(licen[sc]e|copying|unlicense)([-_.]?(mit|apache|apache-2\.0|apache2|zlib|bsl|boost|bsd|unlicense|md|txt))*$", re.I)

MIT = """MIT License

Copyright (c) {}

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""


def shipped(target):
    """The packages that end up in the app: no build scripts, macros or tests."""
    command = ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target]
    meta = json.loads(subprocess.check_output(command, cwd=ROOT))
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo, seen = [i for i, p in packages.items() if p["name"] == "livingstone"], set()
    while todo:
        i = todo.pop()
        if i in seen or any("proc-macro" in t["kind"] for t in packages[i]["targets"]):
            continue
        seen.add(i)
        todo += [d["pkg"] for d in nodes[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    # Without a source: Livingstone's own.
    return sorted((packages[i] for i in seen if packages[i]["source"]), key=lambda p: (p["name"], p["version"]))


def texts(package, apache):
    """The license texts that go with a package."""
    files = sorted(f for f in Path(package["manifest_path"]).parent.iterdir() if f.is_file() and LICENSE_FILE.match(f.name))
    read = lambda some: [f.read_text(errors="replace").strip() for f in some]
    terms = package["license"] or ""
    # With a choice of licenses, Apache: it asks for its text and the notices, no more.
    if "Apache-2.0" in terms and " AND " not in terms:
        return [apache] + read(f for f in files if not USUAL.match(f.name))
    if files:
        return read(files)
    if "MIT" in terms:
        authors = ", ".join(re.sub(r"\s*<.*?>", "", a) for a in package["authors"])
        return [MIT.format(authors or f"the {package['name']} authors")]
    sys.exit(f"{package['name']} {package['version']} ({terms}) has no license text: add it to tools/licenses.py")


def page(target):
    packages = shipped(target)
    # The copy most of them have, for all that are under it.
    copies = [f.read_text().strip() for p in packages for f in Path(p["manifest_path"]).parent.glob("LICENSE-APACHE*")]
    apache = collections.Counter(c for c in copies if c.startswith("Apache License")).most_common(1)[0][0]
    groups = collections.OrderedDict()

    def add(name, text):
        groups.setdefault(" ".join(text.split()), (text, []))[1].append(name)

    add("Rust standard library", apache)
    for p in packages:
        link = f"https://crates.io/crates/{p['name']}/{p['version']}"
        for text in texts(p, apache):
            add(f'<a href="{link}">{html.escape(p["name"])} {html.escape(p["version"])}</a>', text)
    if "wasm" in target:
        for f in sorted((ROOT / "crates/app/web/fonts").glob("*-OFL.txt")):
            add(html.escape(f.name.removesuffix("-OFL.txt")) + " (font)", f.read_text().strip())
    # The most used first.
    sections = "\n".join(
        f"<section><p>{', '.join(dict.fromkeys(names))}</p><pre>{html.escape(text)}</pre></section>"
        for text, names in sorted(groups.values(), key=lambda g: -len(g[1])))
    return f"""<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Livingstone · Open source licenses</title>
<style>
  :root {{ color-scheme: light dark; }}
  body {{ max-width: 760px; margin: 48px auto; padding: 0 20px; font: 15px/1.6 -apple-system, system-ui, sans-serif; }}
  h1 {{ font-size: 28px; }}
  a {{ color: inherit; }}
  section {{ margin-top: 32px; border-top: 1px solid #8884; padding-top: 16px; }}
  pre {{ font: 12px/1.5 ui-monospace, Menlo, monospace; white-space: pre-wrap; opacity: .75; max-height: 320px; overflow: auto; }}
</style>
<h1>Open source licenses</h1>
<p>Livingstone is under the GNU General Public License, version 3. Its source is at <a href="https://github.com/eigentaur/livingstone">github.com/eigentaur/livingstone</a>.</p>
<p>It is built on the work of others, listed here with their licenses. SQLite, which is in it too, is in the public domain.</p>
{sections}
</html>
"""


if len(sys.argv) != 3:
    sys.exit(__doc__)
Path(sys.argv[2]).write_text(page(sys.argv[1]))
