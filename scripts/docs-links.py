#!/usr/bin/env python3
"""Checks the links in the built docs (target/book): every relative link must
name a page that exists, and every #anchor an id on that page. mdBook warns
about neither. Links to other sites aren't fetched."""

import sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import unquote, urlsplit


class Page(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids = set()
        self.links = []

    def handle_starttag(self, tag, attrs):
        attrs = dict(attrs)
        if attrs.get("id"):
            self.ids.add(attrs["id"])
        if tag == "a" and attrs.get("href"):
            self.links.append(attrs["href"])


def main(root: Path) -> int:
    pages = {}
    for path in root.rglob("*.html"):
        page = Page()
        page.feed(path.read_text(encoding="utf-8"))
        pages[path.resolve()] = page
    broken = []
    for path, page in pages.items():
        for href in page.links:
            url = urlsplit(href)
            if url.scheme or url.netloc or href.startswith("mailto:"):
                continue
            target = (path.parent / unquote(url.path)).resolve() if url.path else path
            if target.is_dir():
                target = target / "index.html"
            if target.suffix == ".html" and target not in pages:
                broken.append(f"{path.relative_to(root.resolve())}: {href} names no page")
            elif not target.exists():
                broken.append(f"{path.relative_to(root.resolve())}: {href} names no file")
            elif url.fragment and url.fragment not in pages[target].ids:
                broken.append(f"{path.relative_to(root.resolve())}: {href} names no anchor")
    for line in sorted(set(broken)):
        print(line, file=sys.stderr)
    return 1 if broken else 0


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1] if len(sys.argv) > 1 else "target/book")))
