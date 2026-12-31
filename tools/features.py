#!/usr/bin/env python3
"""Write Livingstone's feature lists from features.json.

    tools/features.py           # rewrite FEATURES.md and the lists below
    tools/features.py --check   # exit 1 if any of them is out of date (for CI)

FEATURES.md gets every feature. README.md gets the highlighted ones between its
`features:start` and `features:end` comments, and so does site/index.html if it has
them (the landing page has no list at the moment).
"""
import html
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def md_line(f):
    new = " **New.**" if f.get("new") else ""
    return f"- **{f['title']}.**{new} {f['text']}"


def html_text(text):
    # Only `code` is marked up.
    return re.sub(r"`([^`]+)`", r"<code>\1</code>", html.escape(text, quote=False))


def html_item(f):
    new = ' <span class="new">New</span>' if f.get("new") else ""
    return f"      <div><h3>{html.escape(f['title'])}{new}</h3><p>{html_text(f['text'])}</p></div>"


def features_md(features):
    lines = ["# Features", "", "<!-- Written by tools/features.py from features.json. Edit that, not this. -->", ""]
    lines += [md_line(f) for f in features]
    return "\n".join(lines) + "\n"


def splice(text, block, path):
    start, end = "<!-- features:start -->", "<!-- features:end -->"
    if start not in text or end not in text:
        sys.exit(f"{path}: no {start} … {end} markers")
    head, rest = text.split(start, 1)
    _, tail = rest.split(end, 1)
    return f"{head}{start}\n{block}\n{end}{tail}"


def main():
    check = "--check" in sys.argv[1:]
    features = json.loads((ROOT / "features.json").read_text())["features"]
    top = [f for f in features if f.get("highlight")]

    readme_block = "\n".join(md_line(f) for f in top) + "\n\nAll of them: [FEATURES.md](FEATURES.md)."
    site_block = '    <div class="features">\n' + "\n".join(html_item(f) for f in top) + "\n    </div>"

    outputs = {
        ROOT / "FEATURES.md": features_md(features),
        ROOT / "README.md": None,
        ROOT / "site/index.html": None,
    }
    outputs[ROOT / "README.md"] = splice((ROOT / "README.md").read_text(), readme_block, "README.md")
    site = (ROOT / "site/index.html").read_text()
    if "<!-- features:start -->" in site:
        outputs[ROOT / "site/index.html"] = splice(site, site_block, "site/index.html")
    else:
        del outputs[ROOT / "site/index.html"]

    stale = []
    for path, text in outputs.items():
        old = path.read_text() if path.exists() else None
        if old != text:
            stale.append(path.relative_to(ROOT))
            if not check:
                path.write_text(text)
    if check and stale:
        sys.exit("out of date (run tools/features.py): " + ", ".join(map(str, stale)))
    print(("would update: " if check else "updated: ") + (", ".join(map(str, stale)) or "nothing"))


if __name__ == "__main__":
    main()
